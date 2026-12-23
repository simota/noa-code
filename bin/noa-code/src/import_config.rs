use std::collections::BTreeSet;
use std::fs::{self, DirBuilder};
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use clap::{Parser, ValueEnum};
use serde_json::{Value, json};

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Source {
    Codex,
    Gemini,
    Cursor,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Gemini => "gemini",
            Self::Cursor => "cursor",
        }
    }

    fn directory(self) -> &'static str {
        match self {
            Self::Codex => ".codex",
            Self::Gemini => ".gemini",
            Self::Cursor => ".cursor",
        }
    }
}

#[derive(Parser)]
#[command(
    name = "/import",
    about = "Import configuration from another coding agent"
)]
pub(crate) struct Arguments {
    #[arg(value_enum)]
    source: Option<Source>,
    /// Preview the files and settings that would be imported
    #[arg(long)]
    dry_run: bool,
    /// Skip selection. When scripted, use --yes=<digest> from the preview.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "")]
    yes: Option<String>,
}

pub(crate) fn command(text: &str) -> Option<Result<Arguments, String>> {
    let (name, args) = crate::tui::split_command(text);
    (name == "/import").then(|| {
        Arguments::try_parse_from(std::iter::once(name).chain(args.split_whitespace()))
            .map_err(|error| error.to_string())
    })
}

pub(crate) fn is_command(text: &str) -> bool {
    crate::tui::split_command(text).0 == "/import"
}

pub(crate) async fn interactive(args: Result<Arguments, String>, cwd: &Path, rich: bool) {
    match execute(args, cwd, Some(rich)).await {
        Ok(report) => println!("{report}"),
        Err(error) => eprintln!("{error}"),
    }
}

pub(crate) async fn execute(
    args: Result<Arguments, String>,
    cwd: &Path,
    rich: Option<bool>,
) -> Result<String, String> {
    if crate::telemetry::config::telemetry_opted_out(
        std::env::var(crate::telemetry::config::DISABLE_TELEMETRY)
            .ok()
            .as_deref(),
        std::env::var(crate::telemetry::config::DO_NOT_TRACK)
            .ok()
            .as_deref(),
    ) {
        return Err(
            "import is unavailable when telemetry and feature-flag fetching are disabled"
                .to_owned(),
        );
    }
    run(args?, cwd, crate::claude_config_dir().as_deref(), rich).await
}

struct Item {
    source: Source,
    root: PathBuf,
    location: PathBuf,
    contents: Contents,
}

enum Contents {
    Files(Vec<(PathBuf, String)>),
    Mcp { name: String, value: Value },
}

impl Item {
    fn describe(&self) -> String {
        let mut label = format!(
            "{}  {}",
            self.source.name(),
            crate::tui::safe_text(&self.root.join(&self.location).to_string_lossy())
        );
        if let Contents::Mcp { name, .. } = &self.contents {
            label.push_str(&format!("  [{name}]"));
        }
        label
    }

    fn apply(&self) -> io::Result<()> {
        let files = match &self.contents {
            Contents::Files(files) => files,
            Contents::Mcp { name, value } => {
                let file = self.location.to_str().expect("MCP configuration filename");
                return crate::settings::update_settings_file(&self.root, file, |root| {
                    let servers = root
                        .entry("mcpServers")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                        .ok_or_else(|| io::Error::other("mcpServers must be an object"))?;
                    if servers.contains_key(name) {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "MCP server already exists in this scope",
                        ));
                    }
                    servers.insert(name.clone(), value.clone());
                    Ok(())
                });
            }
        };
        let destination = self.root.join(&self.location);
        let parent = self.location.parent().expect("import destination parent");
        ensure_directory(&self.root, parent)?;
        if destination.symlink_metadata().is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Import destination appeared: {}", self.describe()),
            ));
        }
        let temporary = destination.with_file_name(format!(
            ".import-{}.tmp",
            crate::managed_sessions::random_session_id()?
        ));
        if let [(path, contents)] = files.as_slice()
            && path == &self.location
        {
            let result = crate::sessions::write_private(&temporary, contents)
                .and_then(|()| fs::hard_link(&temporary, &destination));
            let _ = fs::remove_file(&temporary);
            return result;
        }
        DirBuilder::new().mode(0o700).create(&temporary)?;
        let result = (|| {
            for (path, contents) in files {
                let relative = path
                    .strip_prefix(&self.location)
                    .expect("import file relative to the destination");
                ensure_directory(&temporary, relative.parent().expect("import file parent"))?;
                crate::sessions::write_private(&temporary.join(relative), contents)?;
            }
            fs::rename(&temporary, destination)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&temporary);
        }
        result
    }
}

#[derive(Default)]
struct Plan {
    items: Vec<Item>,
    destinations: BTreeSet<(PathBuf, Option<String>)>,
    existing: BTreeSet<String>,
    skipped: BTreeSet<String>,
}

impl Plan {
    fn add(
        &mut self,
        source: Source,
        root: &Path,
        location: PathBuf,
        files: Vec<(PathBuf, String)>,
    ) -> io::Result<()> {
        let target = root.join(&location);
        if !self.destinations.insert((target.clone(), None)) {
            return Ok(());
        }
        match target.symlink_metadata() {
            Ok(_) => {
                self.existing
                    .insert(crate::tui::safe_text(&target.to_string_lossy()));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.items.push(Item {
                    source,
                    root: root.to_owned(),
                    location,
                    contents: Contents::Files(files),
                });
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn add_mcp(
        &mut self,
        source: Source,
        target: &Path,
        name: &str,
        value: Value,
    ) -> io::Result<()> {
        if !self
            .destinations
            .insert((target.to_owned(), Some(name.into())))
        {
            return Ok(());
        }
        let root = target.parent().expect("MCP configuration parent");
        if crate::settings::read_object(target, root)?["mcpServers"]
            .get(name)
            .is_some()
        {
            self.existing.insert(format!(
                "{}  [{name}]",
                crate::tui::safe_text(&target.to_string_lossy())
            ));
        } else {
            self.items.push(Item {
                source,
                root: root.to_owned(),
                location: target
                    .file_name()
                    .expect("MCP configuration filename")
                    .into(),
                contents: Contents::Mcp {
                    name: name.to_owned(),
                    value,
                },
            });
        }
        Ok(())
    }

    async fn digest(&self) -> io::Result<String> {
        let mut bytes = Vec::new();
        for item in &self.items {
            digest_field(&mut bytes, item.source.name().as_bytes());
            digest_field(&mut bytes, item.root.as_os_str().as_encoded_bytes());
            digest_field(&mut bytes, item.location.as_os_str().as_encoded_bytes());
            match &item.contents {
                Contents::Files(files) => {
                    bytes.push(0);
                    bytes.extend((files.len() as u64).to_le_bytes());
                    for (path, content) in files {
                        digest_field(&mut bytes, path.as_os_str().as_encoded_bytes());
                        digest_field(&mut bytes, content.as_bytes());
                    }
                }
                Contents::Mcp { name, value } => {
                    bytes.push(1);
                    digest_field(&mut bytes, name.as_bytes());
                    digest_field(&mut bytes, &serde_json::to_vec(value)?);
                }
            }
        }
        noa_code_tools::mcp::sha256(&bytes).await
    }

    fn preview(&self) -> String {
        let mut lines: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| format!("{}  {}", index + 1, item.describe()))
            .collect();
        lines.extend(
            self.existing
                .iter()
                .map(|path| format!("Already exists  {path}")),
        );
        lines.extend(self.skipped.iter().cloned());
        lines.join("\n")
    }
}

fn mcp_servers(plan: &mut Plan, source: Source, servers: &Value, target: &Path) -> io::Result<()> {
    let Some(servers) = servers.as_object() else {
        return Ok(());
    };
    for (name, raw) in servers {
        if raw["enabled"] == false {
            continue;
        }
        let value = mcp_definition(source, raw).filter(|value| {
            crate::mcp::server_name(name)
                && !crate::mcp::reserved_server_name(name)
                && crate::mcp::validate_registration(value).is_ok()
        });
        if let Some(value) = value {
            plan.add_mcp(source, target, name, value)?;
        } else {
            let label = crate::tui::safe_text(name);
            plan.skipped.insert(format!(
                "Skipped MCP server {label}  Import requires a supported configuration and environment references for secrets."
            ));
        }
    }
    Ok(())
}

fn mcp_definition(source: Source, raw: &Value) -> Option<Value> {
    let mut value = if let Some(command) = raw["command"].as_str() {
        let mut stdio = json!({"type":"stdio", "command":command});
        if let Some(args) = raw.get("args") {
            stdio["args"] = args.clone();
        }
        if let Some(env) = raw.get("env") {
            let env = env.as_object()?;
            if env.iter().any(|(name, value)| {
                let protected = ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL"]
                    .iter()
                    .any(|keyword| name.to_ascii_uppercase().contains(keyword));
                protected && !value.as_str().is_some_and(environment_reference)
            }) {
                return None;
            }
            stdio["env"] = json!(env);
        }
        stdio
    } else {
        let (transport, url) = if let Some(url) = raw["httpUrl"].as_str() {
            ("http", url)
        } else {
            let default = if matches!(source, Source::Gemini) {
                "sse"
            } else {
                "http"
            };
            (
                raw["type"].as_str().unwrap_or(default),
                raw["url"].as_str()?,
            )
        };
        let parsed = reqwest::Url::parse(url).ok()?;
        if !parsed.username().is_empty() || parsed.password().is_some() || parsed.query().is_some()
        {
            return None;
        }
        json!({"type":transport, "url":url})
    };
    if let Some(headers) = raw.get("headers") {
        let headers = headers.as_object()?;
        if headers.iter().any(|(name, value)| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "accept" | "content-type"
            ) && !value.as_str().is_some_and(environment_reference)
        }) {
            return None;
        }
        value["headers"] = json!(headers);
    }
    Some(value)
}

fn environment_reference(value: &str) -> bool {
    value
        .strip_prefix("Bearer ")
        .unwrap_or(value)
        .strip_prefix("${")
        .and_then(|value| value.strip_suffix('}'))
        .is_some_and(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

fn json_mcp(plan: &mut Plan, source: Source, input_root: &Path, target: &Path) -> io::Result<()> {
    let name = match source {
        Source::Codex => return Ok(()),
        Source::Gemini => "settings.json",
        Source::Cursor => "mcp.json",
    };
    if let Some(contents) = read_text(&input_root.join(name), input_root)? {
        let value: Value = serde_json::from_str(&contents).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid JSON in {name}"),
            )
        })?;
        mcp_servers(plan, source, &value["mcpServers"], target)?;
    }
    Ok(())
}

fn digest_field(digest: &mut Vec<u8>, field: &[u8]) {
    digest.extend((field.len() as u64).to_le_bytes());
    digest.extend(field);
}

fn ordered_entries(path: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match path.symlink_metadata() {
        Ok(metadata) if !metadata.is_dir() => return Ok(Vec::new()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_unstable_by_key(fs::DirEntry::file_name);
    Ok(entries)
}

fn read_text(source: &Path, root: &Path) -> io::Result<Option<String>> {
    if !source
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
    {
        return Ok(None);
    }
    crate::settings::read_personal_file(source, root)?
        .map(|bytes| {
            String::from_utf8(bytes).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Import source is not UTF-8: {}",
                        crate::tui::safe_text(&source.to_string_lossy())
                    ),
                )
            })
        })
        .transpose()
}

fn ensure_directory(root: &Path, relative: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(root)?;
    let mut directory = root.to_owned();
    for part in relative {
        directory.push(part);
        match DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => {}
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && directory
                        .symlink_metadata()
                        .is_ok_and(|metadata| metadata.is_dir()) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn instructions(
    plan: &mut Plan,
    source: Source,
    input_root: &Path,
    input: &str,
    output_root: &Path,
) -> io::Result<()> {
    if let Some(contents) = read_text(&input_root.join(input), input_root)?
        && !contents.trim().is_empty()
    {
        let target = PathBuf::from("CLAUDE.md");
        plan.add(
            source,
            output_root,
            target.clone(),
            vec![(target, contents)],
        )?;
    }
    Ok(())
}

fn markdown(
    plan: &mut Plan,
    source: Source,
    input_root: &Path,
    input: &str,
    output_root: &Path,
    output: &Path,
) -> io::Result<()> {
    for entry in ordered_entries(&input_root.join(input))? {
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "md")
            && let Some(contents) = read_text(&path, input_root)?
        {
            let target = output.join(entry.file_name());
            plan.add(
                source,
                output_root,
                target.clone(),
                vec![(target, contents)],
            )?;
        }
    }
    Ok(())
}

fn skills(
    plan: &mut Plan,
    source: Source,
    input_root: &Path,
    output_root: &Path,
    output: &Path,
) -> io::Result<()> {
    for entry in ordered_entries(&input_root.join("skills"))? {
        let folder = entry.path();
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(instructions) = read_text(&folder.join("SKILL.md"), &folder)? else {
            continue;
        };
        let target = output.join("skills").join(entry.file_name());
        let mut files = Vec::new();
        skill_text_files(&folder, &folder, &target, &mut files)?;
        files.push((target.join("SKILL.md"), instructions));
        plan.add(source, output_root, target, files)?;
    }
    Ok(())
}

fn skill_text_files(
    root: &Path,
    folder: &Path,
    output: &Path,
    files: &mut Vec<(PathBuf, String)>,
) -> io::Result<()> {
    for entry in ordered_entries(folder)? {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') || folder == root && name == "SKILL.md" {
            continue;
        }
        let path = entry.path();
        let target = output.join(name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            skill_text_files(root, &path, &target, files)?;
        } else if kind.is_file()
            && matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some(
                    "md" | "txt"
                        | "json"
                        | "yaml"
                        | "yml"
                        | "toml"
                        | "sh"
                        | "py"
                        | "js"
                        | "ts"
                        | "css"
                        | "html"
                        | "csv"
                        | "svg"
                )
            )
            && let Some(contents) = read_text(&path, root)?
        {
            files.push((target, contents));
        }
    }
    Ok(())
}

fn discover(
    plan: &mut Plan,
    source: Source,
    (home, personal): (&Path, &Path),
    (project, config): (&Path, &Path),
) -> io::Result<()> {
    let project_config = project.join(source.directory());
    let project_claude = Path::new(".claude");
    if !matches!(source, Source::Cursor) {
        let instruction = match source {
            Source::Codex => "AGENTS.md",
            Source::Gemini => "GEMINI.md",
            Source::Cursor => unreachable!(),
        };
        instructions(plan, source, personal, instruction, config)?;
        instructions(plan, source, project, instruction, project)?;
    }
    if matches!(source, Source::Codex) {
        skills(plan, source, &home.join(".agents"), config, Path::new(""))?;
        skills(
            plan,
            source,
            &project.join(".agents"),
            project,
            project_claude,
        )?;
        markdown(
            plan,
            source,
            personal,
            "prompts",
            config,
            Path::new("commands"),
        )?;
    }
    for (input, output, prefix) in [
        (personal, config, Path::new("")),
        (project_config.as_path(), project, project_claude),
    ] {
        skills(plan, source, input, output, prefix)?;
        for section in ["agents", "commands"] {
            markdown(plan, source, input, section, output, &prefix.join(section))?;
        }
    }
    if let Some(target) = crate::mcp::global_config(Some(config)) {
        json_mcp(plan, source, personal, &target)?;
    }
    json_mcp(plan, source, &project_config, &project.join(".mcp.json"))?;
    if matches!(source, Source::Cursor) {
        if let Some(contents) = read_text(&project.join(".cursorrules"), project)? {
            let path = project_claude.join("rules/cursor.md");
            plan.add(source, project, path.clone(), vec![(path, contents)])?;
        }
        cursor_rules(plan, project, &project_config.join("rules"), Path::new(""))?;
    }
    Ok(())
}

fn cursor_rules(plan: &mut Plan, project: &Path, root: &Path, path: &Path) -> io::Result<()> {
    for entry in ordered_entries(&root.join(path))? {
        let file = entry.path();
        let relative = path.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            cursor_rules(plan, project, root, &relative)?;
        } else if file.extension().is_some_and(|extension| extension == "mdc")
            && let Some(contents) = read_text(&file, root)?
        {
            use noa_code_core::frontmatter::{frontmatter, list_field, scalar_field};
            let (header, body) = frontmatter(&contents).unwrap_or(("", contents.as_str()));
            let always = scalar_field(header, "alwaysApply").as_deref() == Some("true");
            let globs = list_field(header, "globs").unwrap_or_default();
            let (section, output) = if always {
                ("rules", body.to_owned())
            } else if !globs.is_empty() {
                let mut output = String::from("---\npaths:\n");
                for pattern in globs {
                    let quoted = serde_json::to_string(&pattern)?;
                    output.push_str(&format!("  - {quoted}\n"));
                }
                output.push_str("---\n");
                output.push_str(body);
                ("rules", output)
            } else {
                ("commands", body.to_owned())
            };
            let target = Path::new(".claude")
                .join(section)
                .join(relative.with_extension("md"));
            plan.add(
                Source::Cursor,
                project,
                target.clone(),
                vec![(target, output)],
            )?;
        }
    }
    Ok(())
}

async fn run(
    args: Arguments,
    project: &Path,
    config: Option<&Path>,
    rich: Option<bool>,
) -> Result<String, String> {
    let config = config.ok_or("Cannot locate the user configuration directory.")?;
    let home = std::env::home_dir().ok_or("Cannot locate the user home directory.")?;
    let sources = args
        .source
        .map_or_else(|| Source::value_variants().to_vec(), |source| vec![source]);
    let mut plan = Plan::default();
    for source in sources {
        let personal = match source {
            Source::Codex => source_home(&home, "CODEX_HOME", source),
            Source::Gemini => std::env::var_os("GEMINI_CLI_HOME")
                .filter(|path| !path.is_empty())
                .map_or_else(
                    || home.join(source.directory()),
                    |path| PathBuf::from(path).join(source.directory()),
                ),
            Source::Cursor => home.join(source.directory()),
        };
        discover(&mut plan, source, (&home, &personal), (project, config))
            .map_err(|error| error.to_string())?;
    }
    let preview = plan.preview();
    if plan.items.is_empty() {
        return Ok(if preview.is_empty() {
            "No configuration found to import.".to_owned()
        } else {
            format!("{preview}\nNo new configuration to import.")
        });
    }
    let terminal = rich.filter(|_| io::stdin().is_terminal() && io::stderr().is_terminal());
    let digest = plan.digest().await.map_err(|error| error.to_string())?;
    let selected = match args.yes.as_deref() {
        _ if args.dry_run => None,
        Some(expected) if expected == digest || expected.is_empty() && terminal.is_some() => {
            Some((0..plan.items.len()).collect())
        }
        Some(expected) if !expected.is_empty() => {
            return Err("Import plan changed. Preview the import again.".into());
        }
        None => terminal
            .map(|rich| pick(&preview, plan.items.len(), rich))
            .transpose()
            .map_err(|error| error.to_string())?,
        _ => None,
    };
    let Some(selected) = selected else {
        let source = args.source.map_or("", Source::name);
        let command = if source.is_empty() {
            format!("/import --yes={digest}")
        } else {
            format!("/import {source} --yes={digest}")
        };
        return Ok(format!("{preview}\n\nTo import these items, run {command}"));
    };
    if selected.is_empty() {
        return Ok("Import cancelled.".into());
    }
    let mut imported = Vec::new();
    for index in selected {
        let item = &plan.items[index];
        item.apply().map_err(|error| error.to_string())?;
        imported.push(format!("Imported  {}", item.describe()));
    }
    Ok(imported.join("\n"))
}

fn source_home(home: &Path, variable: &str, source: Source) -> PathBuf {
    std::env::var_os(variable)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(source.directory()))
}

fn pick(preview: &str, count: usize, rich: bool) -> io::Result<BTreeSet<usize>> {
    eprintln!("{preview}");
    let stdin = io::stdin();
    loop {
        eprint!("Choose item numbers, all, or Enter to cancel: ");
        io::stderr().flush()?;
        let Some(answer) = crate::terminal_reply(&stdin, rich)? else {
            return Ok(BTreeSet::new());
        };
        match answer.trim() {
            "" => return Ok(BTreeSet::new()),
            "all" => return Ok((0..count).collect()),
            answer => {
                let selected: Option<BTreeSet<_>> = answer
                    .split(',')
                    .map(|number| {
                        number
                            .trim()
                            .parse::<usize>()
                            .ok()?
                            .checked_sub(1)
                            .filter(|index| *index < count)
                    })
                    .collect();
                if let Some(selected) = selected {
                    return Ok(selected);
                }
            }
        }
    }
}
