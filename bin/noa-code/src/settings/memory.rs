use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use noa_code_core::read_path::open_canonical_regular_file;
use noa_code_tools::memory::{INDEX_BYTES, INDEX_FILE, INDEX_LINES, MemoryDirectory};
use serde_json::Value;

use super::{Settings, enabled_switch, local::update_settings_file};

const ENABLED: &str = "autoMemoryEnabled";
const DIRECTORY: &str = "autoMemoryDirectory";
const DISABLE_ENV: &str = "CLAUDE_CODE_DISABLE_AUTO_MEMORY";
#[derive(Clone)]
pub(super) struct AutoMemory {
    directory: Option<MemoryDirectory>,
    user_settings: Option<PathBuf>,
    enabled: Arc<AtomicBool>,
    forced_enabled: Option<bool>,
    nested: bool,
}

impl AutoMemory {
    pub(super) fn new(
        project_root: &Path,
        settings: &Settings,
        personal: Option<&Path>,
        user_source: bool,
    ) -> Self {
        let directory = mode_allows_memory(settings)
            .then(|| memory_directory(project_root, settings, personal))
            .flatten()
            .filter(|(directory, _)| settings.permissions.permits_context_file(directory))
            .and_then(|(directory, repository_supplied)| {
                writable_directory(&directory, repository_supplied).ok()
            });
        let managed = settings
            .managed_plugins
            .configuration()
            .1
            .iter()
            .any(|layer| layer.get(ENABLED).is_some_and(Value::is_boolean));
        let user_settings = personal.filter(|_| user_source && !managed);
        Self {
            directory,
            user_settings: user_settings.map(Path::to_owned),
            enabled: Arc::new(AtomicBool::new(preferred_memory_state(settings))),
            forced_enabled: forced_memory_state(settings),
            nested: std::env::var("CLAUDECODE").is_ok_and(|value| enabled_switch(&value)),
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.forced_enabled
            .unwrap_or_else(|| self.enabled.load(Ordering::Relaxed))
    }

    pub(super) fn directory(&self) -> Option<&MemoryDirectory> {
        self.directory.as_ref()
    }

    pub(super) fn can_toggle(&self, currently_enabled: bool) -> bool {
        self.user_settings.is_some() && (currently_enabled || !self.nested)
    }

    pub(super) fn set_enabled(&self, enabled: bool) -> io::Result<()> {
        let directory = self
            .user_settings
            .as_deref()
            .filter(|_| self.can_toggle(!enabled))
            .ok_or_else(|| io::Error::other("Auto memory is controlled by settings."))?;
        update_settings_file(directory, "settings.json", |object| {
            object.insert(ENABLED.into(), Value::Bool(enabled));
            Ok(())
        })?;
        self.enabled.store(enabled, Ordering::Relaxed);
        Ok(())
    }
}

pub(crate) fn writable_directory(
    path: &Path,
    repository_supplied: bool,
) -> io::Result<MemoryDirectory> {
    MemoryDirectory::new(path, repository_supplied).map(|directory| {
        directory.with_modified_timestamp(|| {
            crate::wall_clock::utc_timestamp(std::time::SystemTime::now())
        })
    })
}

fn mode_allows_memory(settings: &Settings) -> bool {
    let mode = settings.mode;
    !mode.bare && !mode.safe && !mode.restricted
}

fn forced_memory_state(settings: &Settings) -> Option<bool> {
    if !mode_allows_memory(settings) {
        return Some(false);
    }
    let inherited = std::env::var(DISABLE_ENV).ok();
    let value = settings
        .configured_environment(DISABLE_ENV)
        .or(inherited.as_deref())?
        .trim();
    if enabled_switch(value) {
        Some(false)
    } else {
        ["0", "false", "no", "off"]
            .iter()
            .any(|disabled| value.eq_ignore_ascii_case(disabled))
            .then_some(true)
    }
}

pub(crate) fn configured_enabled(settings: &Settings) -> bool {
    forced_memory_state(settings).unwrap_or_else(|| preferred_memory_state(settings))
}

fn preferred_memory_state(settings: &Settings) -> bool {
    settings
        .layers
        .iter()
        .rev()
        .find_map(|layer| layer.get(ENABLED)?.as_bool())
        .unwrap_or(true)
}

pub(super) fn read_index(
    directory: &MemoryDirectory,
    permits: impl Fn(&Path) -> bool,
) -> Option<(PathBuf, String)> {
    let path = directory.path().join(INDEX_FILE);
    if !permits(&path) {
        return None;
    }
    let actual = directory.index_target()?;
    if !permits(&actual) {
        return None;
    }
    let mut bytes = Vec::new();
    open_canonical_regular_file(&actual)
        .ok()?
        .take(INDEX_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let end = text
        .match_indices('\n')
        .nth(INDEX_LINES - 1)
        .map_or(text.len(), |(position, _)| position);
    let text = text[..end].trim();
    (!text.is_empty()).then(|| (path, text.to_owned()))
}

pub(crate) fn prompt(directory: &MemoryDirectory, permits: impl Fn(&Path) -> bool) -> String {
    let mut prompt = format!(
        concat!(
            "\n\n## Auto memory\n\n",
            "Your persistent notes live in {:?}. Use the file tools to consult and update them when available. ",
            "Save durable user preferences, corrections, project decisions, and useful external references, especially when asked to remember them. ",
            "Skip secrets, conversation transcripts, temporary progress, and facts recoverable from the repository. ",
            "Give each topic a Markdown file with a name, description, and type in YAML frontmatter. ",
            "Use one of user, feedback, project, or reference for type. ",
            "Keep MEMORY.md as an index with one short Markdown link per topic, within 200 lines and 25 KB. ",
            "Read topic files when relevant, update stale notes, and merge duplicates."
        ),
        directory.path()
    );
    if let Some((_, memory)) = read_index(directory, permits) {
        prompt.push_str("\n\nMEMORY.md\n\n");
        prompt.push_str(&memory);
    }
    prompt
}

fn memory_directory(
    project_root: &Path,
    settings: &Settings,
    personal: Option<&Path>,
) -> Option<(PathBuf, bool)> {
    let blocked_repository_directory = settings.permissions.blocks_reads_outside_workspace();
    let override_directory = settings
        .layers
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, layer)| {
            let repository_supplied = settings.workspace_model_layers.contains(&index);
            if repository_supplied
                && (!settings.trusted_workspace_hooks || blocked_repository_directory)
            {
                return None;
            }
            let value = layer.get(DIRECTORY)?.as_str()?;
            let path = Path::new(value);
            let absolute = if value.starts_with("~/")
                && let Ok(relative) = path.strip_prefix("~")
            {
                std::env::home_dir().map(|home| home.join(relative))
            } else {
                path.is_absolute().then(|| path.to_owned())
            }?;
            Some((absolute, repository_supplied))
        });
    override_directory.or_else(|| {
        let config_override = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty());
        let project = config_override
            .and_then(|_| std::env::var("CLAUDE_CODE_PROJECT_DIR_NAME").ok())
            .filter(|name| {
                let mut parts = Path::new(name).components();
                matches!(parts.next(), Some(Component::Normal(part)) if part == name.as_str())
                    && parts.next().is_none()
            })
            .unwrap_or_else(|| {
                project_root
                    .to_string_lossy()
                    .chars()
                    .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
                    .collect()
            });
        Some((
            personal?.join("projects").join(project).join("memory"),
            false,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn auto_memory_reads_only_the_index_and_caps_it_by_lines_and_bytes() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let memory = MemoryDirectory::new(fixture.path(), false).unwrap();
        let index = fixture.path().join("MEMORY.md");
        std::fs::write(fixture.path().join("topic.md"), "Read this on demand.").unwrap();
        assert_eq!(read_index(&memory, |_| true), None);

        std::fs::write(&index, "One line\n".repeat(201)).unwrap();
        let (path, text) = read_index(&memory, |_| true).unwrap();
        assert_eq!(path, index);
        assert_eq!(text.lines().count(), INDEX_LINES);

        std::fs::write(&index, "x".repeat(INDEX_BYTES + 1)).unwrap();
        assert_eq!(read_index(&memory, |_| true).unwrap().1.len(), INDEX_BYTES);
        assert_eq!(read_index(&memory, |_| false), None);
    }

    #[test]
    fn repository_memory_directory_requires_workspace_trust_and_unrestricted_reads() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let root = fixture.path();
        let personal = root.join("personal-memory");
        let project = root.join("project-memory");
        for (trusted, blocked, expected) in [
            (false, false, &personal),
            (true, false, &project),
            (true, true, &personal),
        ] {
            let project_settings = json!({"autoMemoryDirectory":project,"permissions":{
                "blockReadsOutsideWorkingDirectories":blocked
            }});
            let mut permissions = noa_code_tools::PermissionRules::default();
            permissions
                .add_settings(root, root, true, project_settings.as_object().unwrap())
                .unwrap();
            let settings = Settings {
                layers: [json!({"autoMemoryDirectory":personal}), project_settings]
                    .into_iter()
                    .map(|value| value.as_object().unwrap().clone())
                    .collect(),
                workspace_model_layers: 1..2,
                trusted_workspace_hooks: trusted,
                permissions: Arc::new(permissions),
                ..Settings::default()
            };
            assert_eq!(
                memory_directory(root, &settings, None),
                Some((expected.clone(), expected == &project))
            );
        }
    }
}
