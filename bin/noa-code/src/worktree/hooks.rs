use std::io::{self, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};

use futures_util::future::join_all;
use noa_code_agent::SessionWorktree;
use noa_code_tools::PermissionRules;
use serde_json::{Value, json};

use crate::settings::DirectorySettings;
use crate::tui::safe_text;

use super::{
    Repository, directory_identity, git, neutralize_checkout_filters, revision, same_directory,
    success, worktree_name,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Event {
    Create,
    Remove,
}

impl Event {
    pub(crate) const ALL: [Self; 2] = [Self::Create, Self::Remove];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Create => "WorktreeCreate",
            Self::Remove => "WorktreeRemove",
        }
    }
}

pub(crate) struct Launch {
    pub(crate) worktree: SessionWorktree,
    directories: DirectorySettings,
}

impl Launch {
    pub(crate) async fn create(
        origin: &Path,
        name: Option<&str>,
        directories: DirectorySettings,
        rules: &PermissionRules,
    ) -> Result<Self, String> {
        let named = name.is_some();
        let name = name
            .map(worktree_name)
            .unwrap_or_else(|| {
                crate::managed_sessions::random_session_id().map(|id| format!("session-{id}"))
            })
            .map_err(|error| error.to_string())?;
        let root = create_path(origin, &name, &directories, rules).await?;
        let root_identity = directory_identity(&root)
            .map_err(|error| format!("Cannot verify WorktreeCreate path: {error}"))?;
        Ok(Self {
            worktree: SessionWorktree {
                origin: origin.to_owned(),
                origin_identity: directory_identity(origin)
                    .map_err(|error| format!("Cannot verify WorktreeCreate origin: {error}"))?,
                root_identity,
                name: named.then_some(name),
                initial_head: revision(&root, "HEAD").ok().flatten(),
                root,
            },
            directories,
        })
    }

    pub(crate) fn restore(worktree: SessionWorktree, directories: DirectorySettings) -> Self {
        Self {
            worktree,
            directories,
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.worktree.root
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        verify_binding(&self.worktree)
    }

    pub(crate) async fn finish(self) -> io::Result<()> {
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Ok(());
        }
        self.verify()?;
        let prompt = self.worktree.name.is_some() || !self.clean();
        if prompt {
            eprint!(
                "Worktree {}. Remove it [y/N]? ",
                safe_text(&self.root().display().to_string())
            );
            io::stderr().flush()?;
            let mut choice = String::new();
            crate::tui::read_terminal_line(&io::stdin(), &mut choice)?;
            if !matches!(choice.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                return Ok(());
            }
        }
        self.remove(prompt).await
    }

    fn clean(&self) -> bool {
        let Some(initial_head) = &self.worktree.initial_head else {
            return true;
        };
        let mut status = git(self.root());
        revision(self.root(), "HEAD").is_ok_and(|head| head.as_ref() == Some(initial_head))
            && neutralize_checkout_filters(self.root(), &mut status).is_ok()
            && status
                .args(["status", "--porcelain", "--untracked-files=all", "--", "."])
                .output()
                .is_ok_and(|result| result.status.success() && result.stdout.is_empty())
    }

    pub(super) async fn remove(&self, confirmed: bool) -> io::Result<()> {
        self.verify()?;
        let origin = &self.worktree.origin;
        let mut input = self.directories.start_input(origin);
        input["hook_event_name"] = json!(Event::Remove.name());
        input["worktree_path"] = json!(self.root());
        let outputs = events(&self.directories, Event::Remove, origin, &input).await;
        if outputs.is_empty() {
            if let Ok(repo) = Repository::open(self.root())
                && repo.checkout == self.root()
                && repo.main != self.root()
            {
                let mut command = git(&repo.main);
                neutralize_checkout_filters(self.root(), &mut command)?;
                command.args(["worktree", "remove"]);
                if confirmed {
                    command.arg("--force");
                }
                success(command.arg("--").arg(self.root()).output()?)?;
            }
        } else if !matches!(self.root().symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            for result in outputs {
                result?;
            }
        }
        Ok(())
    }
}

pub(crate) fn verify_binding(worktree: &SessionWorktree) -> io::Result<()> {
    if !same_directory(&worktree.origin, &worktree.origin_identity) {
        return Err(io::Error::other(
            "the original worktree launcher directory is missing or has been replaced",
        ));
    }
    if !same_directory(&worktree.root, &worktree.root_identity) {
        return Err(io::Error::other(
            "the hook-created worktree has been replaced or removed",
        ));
    }
    Ok(())
}

pub(crate) async fn create_path(
    origin: &Path,
    name: &str,
    directories: &DirectorySettings,
    rules: &PermissionRules,
) -> Result<PathBuf, String> {
    let mut input = directories.start_input(origin);
    input["hook_event_name"] = json!(Event::Create.name());
    input["name"] = json!(name);
    let outputs = events(directories, Event::Create, origin, &input).await;
    let mut first_error = None;
    for output in outputs {
        match output {
            Ok(text) => {
                if let Some(path) = crate::tui::strip_terminal_escapes(&text)
                    .lines()
                    .map(str::trim)
                    .rfind(|line| !line.is_empty())
                {
                    let root = hook_path(origin, path)
                        .map_err(|error| format!("Cannot use the WorktreeCreate path: {error}"))?;
                    if origin.starts_with(&root) || !rules.permits_context_file(&root) {
                        return Err(format!(
                            "WorktreeCreate returned a directory that cannot isolate the session: {}",
                            safe_text(path)
                        ));
                    }
                    return Ok(root);
                }
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    Err(format!(
        "WorktreeCreate failed: {}",
        first_error.map_or_else(
            || "hook succeeded but returned no worktree path".into(),
            |error| error.to_string(),
        )
    ))
}

async fn events(
    directories: &DirectorySettings,
    event: Event,
    cwd: &Path,
    input: &Value,
) -> Vec<io::Result<String>> {
    let bytes = input.to_string().into_bytes();
    let mut futures = Vec::new();
    for hook in directories.worktree_hooks(event) {
        let bytes = &bytes;
        futures.push(async move { hook.worktree_event(cwd, bytes).await });
    }
    join_all(futures).await
}

fn hook_path(origin: &Path, output: &str) -> io::Result<PathBuf> {
    let path = Path::new(output);
    if path.is_absolute() && output.split('/').any(|part| matches!(part, "." | "..")) {
        return Err(io::Error::other(format!(
            "absolute path contains dot segments: {}",
            safe_text(output),
        )));
    }
    let mut resolved = if path.is_absolute() {
        PathBuf::new()
    } else {
        origin.to_owned()
    };
    for component in path.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            _ => resolved.push(component),
        }
    }
    if resolved.canonicalize()? != resolved {
        return Err(io::Error::other(format!(
            "worktree path traverses a symlink: {}",
            safe_text(output),
        )));
    }
    if !resolved.is_dir() {
        return Err(io::Error::other(format!(
            "worktree path is not a directory: {}",
            safe_text(output),
        )));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[tokio::test]
    async fn worktree_remove_uses_the_creator_context_and_accepts_a_removed_directory() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let origin = workspace.path().canonicalize().unwrap();
        let mut settings = DirectorySettings::default();
        let layer = json!({"hooks":{
            "WorktreeCreate":[{"hooks":[{"type":"command","command":"mkdir -p ./custom; echo ./custom"}]}],
            "WorktreeRemove":[{"matcher":"ignored","hooks":[{"type":"command",
                "command":"cat > removal.json; rmdir ./custom; exit 3"}]}]
        }});
        settings.configure_hooks(layer.as_object().unwrap(), true, &origin);
        settings
            .start_session(None, Some("fixture"), false, true)
            .unwrap();
        let launch = Launch::create(&origin, Some("demo"), settings, &PermissionRules::default())
            .await
            .unwrap();
        launch.remove(true).await.unwrap();
        assert!(!launch.root().exists());
        let input: Value =
            serde_json::from_slice(&fs::read(origin.join("removal.json")).unwrap()).unwrap();
        assert_eq!(input["hook_event_name"], "WorktreeRemove");
        assert_eq!(input["session_id"], "fixture");
        assert_eq!(input["cwd"], json!(origin));
        assert_eq!(input["worktree_path"], json!(origin.join("custom")));
    }

    #[tokio::test]
    async fn worktree_remove_refuses_a_replacement_before_invoking_the_hook() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let origin = workspace.path().canonicalize().unwrap();
        let mut settings = DirectorySettings::default();
        let layer = json!({"hooks":{
            "WorktreeCreate":[{"hooks":[{"type":"command","command":"mkdir -p ./custom; echo ./custom"}]}],
            "WorktreeRemove":[{"hooks":[{"type":"command","command":"touch removed"}]}]
        }});
        settings.configure_hooks(layer.as_object().unwrap(), true, &origin);
        let launch = Launch::create(&origin, Some("demo"), settings, &PermissionRules::default())
            .await
            .unwrap();
        fs::rename(launch.root(), origin.join("original")).unwrap();
        fs::create_dir(launch.root()).unwrap();
        let error = launch.remove(true).await.unwrap_err();
        assert!(error.to_string().contains("worktree has been replaced"));
        assert!(!origin.join("removed").exists());
        assert!(launch.root().is_dir());
    }
}
