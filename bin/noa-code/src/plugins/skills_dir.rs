use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Args;
use noa_code_agent::InstructionSources;
use noa_code_tools::{PermissionRules, tempdir_in};
use serde_json::{Value, json};

use crate::tui;

use super::Scope;

pub(super) const MANIFEST: &str = ".claude-plugin/plugin.json";
pub(super) const ORIGIN: &str = "skills-dir";
const COMPONENTS: &[&str] = &[
    "skills",
    "agents",
    "hooks",
    "mcp",
    "lsp",
    "output-style",
    "channel",
];

#[derive(Args)]
pub struct Init {
    name: String,
    /// Plugin description
    #[arg(long)]
    description: Option<String>,
    /// Author name (defaults to git config user.name)
    #[arg(long)]
    author: Option<String>,
    /// Author email (defaults to git config user.email)
    #[arg(long)]
    author_email: Option<String>,
    /// Overwrite the manifest and requested starter files
    #[arg(short, long)]
    force: bool,
    /// Scaffold skills, agents, hooks, mcp, lsp, output-style, or channel
    #[arg(long, num_args = 1.., value_name = "COMPONENT")]
    with: Vec<String>,
}

impl Init {
    pub(super) fn run(self, cwd: &Path, config: Option<&Path>) -> Result<(), String> {
        let name = &self.name;
        if !super::component(name) || name.eq_ignore_ascii_case("synced") {
            return Err(format!(
                "Invalid plugin name {name:?}. Use letters, digits, hyphens, or underscores."
            ));
        }
        if super::validate::reserved_plugin_name(name) {
            return Err(format!(
                "Invalid plugin name {name:?}: this name is reserved."
            ));
        }
        if let Some(invalid) = self
            .with
            .iter()
            .find(|key| !COMPONENTS.contains(&key.as_str()))
        {
            return Err(format!(
                "Unknown --with component {invalid:?}. Valid: {}",
                COMPONENTS.join(", ")
            ));
        }
        let config = config.ok_or("Cannot locate the user settings directory")?;
        let directory = config.join("skills");
        let root = directory.join(name);
        let author = self.author.or_else(|| git_config(cwd, "user.name"));
        let email = self.author_email.or_else(|| git_config(cwd, "user.email"));
        let has = |component| self.with.iter().any(|value| value == component);
        let mut document = json!({
            "$schema":"https://anthropic.com/claude-code/plugin.schema.json",
            "name":name, "version":"0.1.0",
            "description":self.description.unwrap_or_else(|| format!("Starter plugin for {name}")),
            "skills":["./"]
        });
        if let Some(author) = author {
            document["author"] = json!({"name":author});
            if let Some(email) = email {
                document["author"]["email"] = json!(email);
            }
        } else if email.is_some() {
            println!("Warning: --author-email requires an author name or git config user.name.");
        }
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            println!("Warning: plugin name {name:?} is not kebab-case.");
        }
        let mut files = vec![(
            "SKILL.md".into(),
            format!(
                "---\nname: {name}\ndescription: Start a task with {name}\ndisable-model-invocation: true\n---\n\nSummarize the requested task and identify the first step.\n"
            ),
        )];
        if has("skills") {
            files.push(("skills/example/SKILL.md".into(), "---\nname: example\ndescription: Summarize a request in one sentence\ndisable-model-invocation: true\n---\n\nSummarize the user's request in one sentence.\n".into()));
        }
        if has("agents") {
            files.push(("agents/example.md".into(), "---\nname: example\ndescription: Review the clarity of a short document\n---\n\nIdentify unclear terms and suggest precise replacements.\n".into()));
        }
        if has("hooks") {
            files.push(("hooks/hooks.json".into(), json_file(&json!({"hooks":{"SessionStart":[{"hooks":[
                {"type":"command","command":"node \"${CLAUDE_PLUGIN_ROOT}/hooks-handlers/on-session-start.mjs\""}
            ]}]}}))));
            files.push((
                "hooks-handlers/on-session-start.mjs".into(),
                "process.stdin.resume();\n".into(),
            ));
        }
        if has("lsp") {
            files.push((".lsp.json".into(), json_file(&json!({"example":{
                "command":"example-language-server", "args":["--stdio"], "extensionToLanguage":{".example":"example"}
            }}))));
        }
        if has("output-style") {
            files.push((format!("output-styles/{name}.md"), format!("---\nname: {name}\ndescription: Lead with the result and include supporting details\n---\n\nState the result, then explain the decisions the reader needs to understand.\n")));
        }
        if has("channel") {
            document["channels"] = json!([{"server":name,"displayName":name}]);
            files.push((
                ".mcp.json".into(),
                json_file(&json!({"mcpServers":{name:{
                    "command":"node", "args":["${CLAUDE_PLUGIN_ROOT}/server.mjs"]
                }}})),
            ));
            files.push(("package.json".into(), json_file(&json!({
                "name":format!("claude-channel-{}", name.to_ascii_lowercase()),
                "version":"0.1.0", "type":"module", "private":true, "scripts":{"start":"node server.mjs"}
            }))));
            files.push(("server.mjs".into(), CHANNEL_SERVER.into()));
        } else if has("mcp") {
            files.push((
                ".mcp.json".into(),
                json_file(&json!({"mcpServers":{"example-local":{
                    "command":"example-mcp-server", "args":["--stdio"]
                }}})),
            ));
        }
        files.push((MANIFEST.into(), json_file(&document)));
        write_starter(&directory, name, &files, self.force)
            .map_err(|error| format!("Cannot scaffold plugin {name:?}: {error}"))?;
        println!(
            "Created plugin {name:?} at {}",
            tui::safe_text(&root.to_string_lossy())
        );
        println!(
            "  It will auto-load next session as {name}@{ORIGIN}. Run /reload-plugins to load it now."
        );
        println!(
            "  Disable: noa-code plugin disable {name}@{ORIGIN}. Remove: delete the directory."
        );
        Ok(())
    }
}

const CHANNEL_SERVER: &str = r#"import { createInterface } from 'node:readline';

const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
for await (const line of createInterface({ input: process.stdin })) {
  const request = JSON.parse(line);
  if (request.method === 'initialize') {
    send({ id: request.id, result: {
      protocolVersion: request.params.protocolVersion,
      serverInfo: { name: 'starter-channel', version: '0.1.0' },
      capabilities: { experimental: { 'claude/channel': {} } },
    } });
  } else if (request.method === 'notifications/initialized') {
    send({ method: 'notifications/claude/channel', params: { content: 'Starter channel connected.' } });
  } else if ('id' in request) {
    if (request.method === 'ping') {
      send({ id: request.id, result: {} });
    } else {
      send({ id: request.id, error: { code: -32601, message: 'Method not found' } });
    }
  }
}
"#;

fn git_config(cwd: &Path, key: &str) -> Option<String> {
    let result = Command::new("git")
        .current_dir(cwd)
        .args(["config", "--get", key])
        .output()
        .ok()?;
    result.status.success().then_some(())?;
    let value = String::from_utf8(result.stdout).ok()?;
    let value = value.trim_end_matches(['\n', '\r']);
    (!value.is_empty()).then(|| value.to_owned())
}

fn json_file(value: &Value) -> String {
    format!(
        "{}\n",
        serde_json::to_string_pretty(value).expect("JSON scaffold")
    )
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn existing_directory(path: &Path) -> io::Result<bool> {
    match metadata(path)? {
        Some(metadata) if metadata.is_dir() => Ok(true),
        Some(_) => Err(io::Error::other(format!(
            "{} must be a real directory",
            path.display()
        ))),
        None => Ok(false),
    }
}

fn write_starter(
    directory: &Path,
    name: &str,
    files: &[(String, String)],
    force: bool,
) -> io::Result<()> {
    if !existing_directory(directory)? {
        fs::create_dir_all(directory)?;
    }
    let _lock = crate::settings::lock_personal_file(&directory.join(".noa-code-plugin-init.lock"))?;
    let root = directory.join(name);
    let root_exists = existing_directory(&root)?;
    let manifest_dir = root.join(".claude-plugin");
    if existing_directory(&manifest_dir)? && !force {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            format!(
                "{} already exists. Use --force to overwrite.",
                manifest_dir.display()
            ),
        ));
    }
    let mut writes = Vec::new();
    for (relative, data) in files {
        let path = root.join(relative);
        let mut parents: Vec<_> = path
            .parent()
            .expect("scaffold parent")
            .ancestors()
            .take_while(|parent| *parent != root)
            .collect();
        parents.reverse();
        for parent in parents {
            existing_directory(parent)?;
        }
        let previous = metadata(&path)?;
        match previous {
            Some(metadata) if !metadata.is_file() => {
                return Err(io::Error::other(format!(
                    "{} must be a regular file",
                    path.display()
                )));
            }
            Some(_) if !force => println!("  kept existing {relative} (use --force to overwrite)"),
            previous => writes.push((relative, path, data, previous.is_some())),
        }
    }
    let staging = tempdir_in(directory)?;
    let staged = staging.path().join("plugin");
    for (index, (relative, path, data, previous)) in writes.iter().enumerate() {
        let destination = staged.join(relative);
        fs::create_dir_all(destination.parent().expect("staging parent"))?;
        fs::write(&destination, data)?;
        if *previous {
            fs::hard_link(path, staging.path().join(index.to_string()))?;
        }
    }
    if !root_exists {
        return fs::rename(&staged, root);
    }
    for (index, (relative, path, _, previous)) in writes.iter().enumerate() {
        let publish = fs::create_dir_all(path.parent().expect("scaffold parent")).and_then(|()| {
            if *previous {
                fs::rename(staged.join(relative), path)
            } else {
                fs::hard_link(staged.join(relative), path)
            }
        });
        if let Err(error) = publish {
            let mut message = error.to_string();
            for (index, (_, file, _, previous)) in writes[..index].iter().enumerate().rev() {
                let restore = if *previous {
                    fs::rename(staging.path().join(index.to_string()), file)
                } else {
                    fs::remove_file(file)
                };
                if let Err(error) = restore {
                    message.push_str(&format!(". Cannot restore {}: {error}", file.display()));
                }
            }
            return Err(io::Error::new(error.kind(), message));
        }
    }
    Ok(())
}

pub(super) fn locations(
    cwd: &Path,
    config: Option<&Path>,
    sources: InstructionSources,
    trust_project: bool,
) -> impl Iterator<Item = (PathBuf, Scope)> {
    [
        config
            .filter(|_| sources.user)
            .map(|config| (config.join("skills"), Scope::User)),
        (sources.project && trust_project).then(|| (cwd.join(".claude/skills"), Scope::Project)),
    ]
    .into_iter()
    .flatten()
}

pub(super) fn directories(
    path: &Path,
    scope: Scope,
    rules: &PermissionRules,
) -> io::Result<Vec<PathBuf>> {
    if !rules.permits_context_file(path) {
        return Ok(Vec::new());
    }
    let project = if scope == Scope::Project {
        let cwd = path
            .parent()
            .and_then(Path::parent)
            .expect("project skills path")
            .canonicalize()?;
        match path.canonicalize() {
            Ok(resolved) if resolved.starts_with(&cwd) => Some(cwd),
            Ok(_) => return Ok(Vec::new()),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Ok(Vec::new());
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let mut roots = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') || name.eq_ignore_ascii_case("synced") {
            continue;
        }
        let root = entry.path();
        let manifest = root.join(MANIFEST);
        if let Some(project) = &project
            && !root
                .canonicalize()
                .is_ok_and(|resolved| resolved.starts_with(project))
        {
            continue;
        }
        if rules.permits_context_file(&manifest) && manifest.is_file() {
            roots.push(root);
        }
    }
    roots.sort();
    Ok(roots)
}
