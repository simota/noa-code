use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use noa_code_tools::{ChildGroup, PermissionRules, TempDir, tempdir_in};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::git;
use crate::telemetry::redact::Sha256;

pub(super) const DISABLED_ERROR: &str = "Command-sourced plugins are disabled by your organization's managed settings. The plugin was not installed or updated and its command was not run.";
pub(super) const DISABLED_LOAD_ERROR: &str =
    "Command-sourced plugins are disabled by your organization's managed settings";

const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MIN_TIMEOUT_SECS: u64 = 1;
const MAX_TIMEOUT_SECS: u64 = 600;
const MAX_COMMAND_LEN: usize = 500;
const MAX_STDOUT_BYTES: u64 = 16_384;
const MAX_COPY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_COPY_ENTRIES: usize = 20_000;

const TOP_LEVEL_CONTENT: &[&str] = &[
    ".claude-plugin",
    "SKILL.md",
    "skills",
    "commands",
    "agents",
    "hooks",
    ".mcp.json",
    ".lsp.json",
    "output-styles",
    "workflows",
    "themes",
    "monitors",
    "bin",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CommandMode {
    Copy,
    Link,
}

impl CommandMode {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Link => "link",
        }
    }

    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "copy" => Ok(Self::Copy),
            "link" => Ok(Self::Link),
            _ => Err("Command plugin source mode must be \"copy\" or \"link\"".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandSourceSpec {
    pub(super) command: String,
    pub(super) timeout: u64,
    pub(super) mode: CommandMode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandSourceRecord {
    pub(super) command: String,
    pub(super) mode: CommandMode,
}

impl CommandSourceRecord {
    pub(super) fn from_spec(spec: &CommandSourceSpec) -> Self {
        Self {
            command: spec.command.clone(),
            mode: spec.mode,
        }
    }

    pub(super) fn to_json(&self) -> Value {
        json!({
            "command": self.command,
            "mode": self.mode.as_str(),
        })
    }

    pub(super) fn from_json(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let command = object.get("command")?.as_str()?.to_owned();
        let mode = CommandMode::parse(object.get("mode")?.as_str()?).ok()?;
        Some(Self { command, mode })
    }

    pub(super) fn matches_spec(&self, spec: &CommandSourceSpec) -> bool {
        self.command == spec.command && self.mode == spec.mode
    }
}

pub(super) fn validate_command_text(command: &str) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("Command must be a nonempty string".into());
    }
    if command.len() > MAX_COMMAND_LEN {
        return Err("Command must be at most 500 characters".into());
    }
    if !command.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
        return Err("Command must contain only printable ASCII characters".into());
    }
    if command.contains("    ") {
        return Err("Command must not contain four or more consecutive spaces".into());
    }
    Ok(())
}

impl CommandSourceSpec {
    pub(super) fn parse(source: &Value) -> Result<Self, String> {
        let command = source
            .get("command")
            .and_then(Value::as_str)
            .ok_or("Command plugin source requires a command string")?;
        validate_command_text(command)?;
        let timeout = match source.get("timeout") {
            None | Some(Value::Null) => DEFAULT_TIMEOUT_SECS,
            Some(value) => {
                let seconds = value
                    .as_u64()
                    .filter(|_| value.is_u64())
                    .ok_or("Command plugin source timeout must be a whole number from 1 to 600")?;
                if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&seconds) {
                    return Err(
                        "Command plugin source timeout must be a whole number from 1 to 600".into(),
                    );
                }
                seconds
            }
        };
        let mode = match source.get("mode") {
            None | Some(Value::Null) => CommandMode::Copy,
            Some(value) => {
                let raw = value
                    .as_str()
                    .ok_or("Command plugin source mode must be \"copy\" or \"link\"")?;
                CommandMode::parse(raw)?
            }
        };
        Ok(Self {
            command: command.to_owned(),
            timeout,
            mode,
        })
    }
}

pub(super) fn is_command_source_entry(entry: &Value) -> bool {
    entry["source"]["source"].as_str() == Some("command")
}

#[derive(Debug)]
pub(super) struct PreparedCommandPlugin {
    pub(super) cache_path: PathBuf,
    pub(super) content_path: PathBuf,
    pub(super) version: String,
}

#[derive(Clone, Copy)]
struct CopyLimits {
    max_bytes: u64,
    max_entries: usize,
}

impl CopyLimits {
    const DEFAULT: Self = Self {
        max_bytes: MAX_COPY_BYTES,
        max_entries: MAX_COPY_ENTRIES,
    };
}

pub(super) async fn run_and_cache(
    root: &Path,
    (market, name): (&str, &str),
    spec: &CommandSourceSpec,
    cwd: &Path,
    rules: &PermissionRules,
) -> Result<PreparedCommandPlugin, String> {
    if spec.mode == CommandMode::Link && cfg!(windows) {
        return Err("Link mode for command plugin sources is not supported on Windows".into());
    }
    let printed = run_command(spec).await?;
    let canonical = validate_printed_directory(&printed, cwd, rules)?;
    prepare_cache(
        root,
        (market, name),
        spec,
        &canonical,
        rules,
        CopyLimits::DEFAULT,
    )
}

async fn run_command(spec: &CommandSourceSpec) -> Result<PathBuf, String> {
    let home = std::env::home_dir().ok_or("Cannot locate the user's home directory")?;
    let run = async {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", &spec.command])
            .current_dir(&home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|error| format!("Cannot start plugin command source: {error}"))?;
        let _group = ChildGroup::for_child(&child);
        let mut stdout = Vec::new();
        child
            .stdout
            .take()
            .expect("piped plugin command stdout")
            .take(MAX_STDOUT_BYTES + 1)
            .read_to_end(&mut stdout)
            .await
            .map_err(|error| format!("Cannot read plugin command source output: {error}"))?;
        if stdout.len() as u64 > MAX_STDOUT_BYTES {
            return Err("Plugin command source output exceeded the size limit".into());
        }
        let status = child
            .wait()
            .await
            .map_err(|error| format!("Cannot wait for plugin command source: {error}"))?;
        if !status.success() {
            return Err(format!("Plugin command source failed ({status})"));
        }
        parse_stdout_path(&stdout)
    };
    tokio::time::timeout(Duration::from_secs(spec.timeout), run)
        .await
        .map_err(|_| format!("Plugin command source timed out after {}s", spec.timeout))?
}

fn parse_stdout_path(output: &[u8]) -> Result<PathBuf, String> {
    let text = std::str::from_utf8(output)
        .map_err(|_| "Plugin command source must print a valid UTF-8 absolute path")?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.is_empty() || line.contains(['\n', '\r', '\0']) {
        return Err("Plugin command source must print exactly one absolute path on stdout".into());
    }
    let path = PathBuf::from(line);
    if !path.is_absolute() {
        return Err("Plugin command source must print an absolute path".into());
    }
    Ok(path)
}

fn validate_printed_directory(
    printed: &Path,
    cwd: &Path,
    rules: &PermissionRules,
) -> Result<PathBuf, String> {
    if !rules.permits_context_file(printed) {
        return Err("Plugin command source directory is denied by active settings".into());
    }
    let canonical = printed
        .canonicalize()
        .map_err(|error| format!("Cannot open plugin command source directory: {error}"))?;
    if !canonical.is_dir() {
        return Err("Plugin command source path must be a directory".into());
    }
    if !rules.permits_context_file(&canonical) {
        return Err("Plugin command source directory is denied by active settings".into());
    }
    let canonical_cwd = cwd
        .canonicalize()
        .or_else(|_| std::path::absolute(cwd))
        .map_err(|error| format!("Cannot resolve current directory: {error}"))?;
    if canonical_cwd.starts_with(&canonical) {
        return Err(
            "Plugin command source cannot return the session directory or one of its parents"
                .into(),
        );
    }
    if !has_plugin_content(&canonical) {
        return Err(
            "Plugin command source directory contains no plugin content at its top level".into(),
        );
    }
    Ok(canonical)
}

fn has_plugin_content(dir: &Path) -> bool {
    TOP_LEVEL_CONTENT.iter().any(|entry| {
        let path = dir.join(entry);
        if *entry == ".claude-plugin" {
            path.is_dir()
        } else {
            path.exists()
        }
    })
}

fn read_manifest_version(dir: &Path, rules: &PermissionRules) -> Option<String> {
    let manifest_path = dir.join(".claude-plugin/plugin.json");
    if !rules.permits_context_file(&manifest_path) {
        return None;
    }
    let canonical = manifest_path.canonicalize().ok()?;
    if !canonical.starts_with(dir)
        || !canonical.is_file()
        || !rules.permits_context_file(&canonical)
    {
        return None;
    }
    let bytes = fs::read(&canonical).ok()?;
    let document: Value = serde_json::from_slice(&bytes).ok()?;
    document
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| !version.is_empty())
        .map(str::to_owned)
}

fn compute_version(manifest_version: Option<&str>, hash_hex: &str) -> Result<String, String> {
    let short = &hash_hex[..12];
    let version = match manifest_version {
        Some(prefix) => format!("{prefix}-{short}"),
        None => short.to_owned(),
    };
    if !git::version_component(&version) {
        return Err("Plugin version is not a valid cache directory name".into());
    }
    Ok(version)
}

fn prepare_cache(
    root: &Path,
    (market, name): (&str, &str),
    spec: &CommandSourceSpec,
    printed: &Path,
    rules: &PermissionRules,
    limits: CopyLimits,
) -> Result<PreparedCommandPlugin, String> {
    let base = git::directory(root, &["cache", market, name])
        .map_err(|error| format!("Cannot prepare plugin cache: {error}"))?;
    let manifest_version = read_manifest_version(printed, rules);
    let (staging, hash_hex) = match spec.mode {
        CommandMode::Copy => stage_copy(printed, &base, rules, limits)?,
        CommandMode::Link => stage_link(printed, &base, rules)?,
    };
    let version = compute_version(manifest_version.as_deref(), &hash_hex)?;
    let destination = base.join(&version);
    git::publish_dir(staging.path(), &destination)
        .map_err(|error| format!("Cannot publish plugin cache: {error}"))?;
    let content_path = match spec.mode {
        CommandMode::Copy => destination.clone(),
        CommandMode::Link => printed.to_owned(),
    };
    Ok(PreparedCommandPlugin {
        cache_path: destination,
        content_path,
        version,
    })
}

fn sorted_dir_entries(dir: &Path) -> Result<Vec<(OsString, PathBuf)>, String> {
    let mut entries = Vec::new();
    for entry in
        fs::read_dir(dir).map_err(|error| format!("Cannot read plugin directory: {error}"))?
    {
        let entry = entry.map_err(|error| format!("Cannot read plugin entry: {error}"))?;
        entries.push((entry.file_name(), entry.path()));
    }
    entries.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    Ok(entries)
}

struct CopyWalk<'a> {
    printed_root: &'a Path,
    staging_root: &'a Path,
    rules: &'a PermissionRules,
    max_entries: usize,
    entries_seen: usize,
    remaining_bytes: u64,
    hasher: Sha256,
}

fn stage_copy(
    printed: &Path,
    base: &Path,
    rules: &PermissionRules,
    limits: CopyLimits,
) -> Result<(TempDir, String), String> {
    let staging =
        tempdir_in(base).map_err(|error| format!("Cannot prepare plugin copy: {error}"))?;
    let mut walk = CopyWalk {
        printed_root: printed,
        staging_root: staging.path(),
        rules,
        max_entries: limits.max_entries,
        entries_seen: 0,
        remaining_bytes: limits.max_bytes,
        hasher: Sha256::new(),
    };
    walk.copy_dir(printed, Path::new(""))?;
    let digest = walk.hasher.finalize_hex();
    Ok((staging, digest))
}

impl CopyWalk<'_> {
    fn copy_dir(&mut self, current_src: &Path, relative: &Path) -> Result<(), String> {
        for (name, src_path) in sorted_dir_entries(current_src)? {
            self.entries_seen += 1;
            if self.entries_seen > self.max_entries {
                return Err("Plugin command source directory exceeds 20,000 entries".into());
            }
            let rel_path = if relative.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                relative.join(&name)
            };
            let meta = fs::symlink_metadata(&src_path)
                .map_err(|error| format!("Cannot inspect plugin entry: {error}"))?;
            let file_type = meta.file_type();
            if file_type.is_dir() {
                let dst_dir = self.staging_root.join(&rel_path);
                fs::create_dir(&dst_dir)
                    .map_err(|error| format!("Cannot create plugin cache directory: {error}"))?;
                self.hasher.update(b"D\0");
                self.hasher.update(rel_path.as_os_str().as_bytes());
                self.hasher.update(b"\0");
                self.copy_dir(&src_path, &rel_path)?;
            } else if file_type.is_file() || file_type.is_symlink() {
                self.copy_file(&src_path, &rel_path)?;
            } else {
                return Err(
                    "Plugin command source directory contains an unsupported file type".into(),
                );
            }
        }
        Ok(())
    }

    fn copy_file(&mut self, src_path: &Path, rel_path: &Path) -> Result<(), String> {
        if !self.rules.permits_context_file(src_path) {
            return Err("Plugin file is denied by active settings".into());
        }
        let actual = src_path
            .canonicalize()
            .map_err(|error| format!("Cannot resolve plugin file: {error}"))?;
        if !actual.starts_with(self.printed_root)
            || !self.rules.permits_context_file(&actual)
            || !actual.is_file()
        {
            return Err(
                "Plugin file must resolve to a regular file inside the printed directory".into(),
            );
        }
        let actual_meta = fs::metadata(&actual)
            .map_err(|error| format!("Cannot inspect plugin file: {error}"))?;
        if actual_meta.len() > self.remaining_bytes {
            return Err("Plugin command source directory exceeds 256 MiB".into());
        }
        let mode = 0o600 | (actual_meta.permissions().mode() & 0o111);
        let dst_path = self.staging_root.join(rel_path);
        let mut input =
            File::open(&actual).map_err(|error| format!("Cannot open plugin file: {error}"))?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&dst_path)
            .map_err(|error| format!("Cannot write plugin cache file: {error}"))?;
        self.hasher.update(b"F\0");
        self.hasher.update(rel_path.as_os_str().as_bytes());
        self.hasher.update(b"\0");
        self.hasher.update(&[u8::from(mode & 0o100 != 0)]);
        let mut copied = 0_u64;
        let mut buf = [0_u8; 8192];
        loop {
            let read = input
                .read(&mut buf)
                .map_err(|error| format!("Cannot read plugin file: {error}"))?;
            if read == 0 {
                break;
            }
            let chunk = &buf[..read];
            copied += read as u64;
            if copied > self.remaining_bytes {
                return Err("Plugin command source directory exceeds 256 MiB".into());
            }
            output
                .write_all(chunk)
                .map_err(|error| format!("Cannot write plugin cache file: {error}"))?;
            self.hasher.update(chunk);
        }
        self.remaining_bytes -= copied;
        self.hasher.update(&copied.to_be_bytes());
        Ok(())
    }
}

fn stage_link(
    printed: &Path,
    base: &Path,
    rules: &PermissionRules,
) -> Result<(TempDir, String), String> {
    let entries = sorted_dir_entries(printed)?;
    if entries.is_empty() {
        return Err("Plugin command source directory is empty".into());
    }
    let staging =
        tempdir_in(base).map_err(|error| format!("Cannot prepare plugin link cache: {error}"))?;
    let mut hasher = Sha256::new();
    hasher.update(b"LINK\0");
    hasher.update(printed.as_os_str().as_bytes());
    hasher.update(b"\0");
    for (name, entry_path) in entries {
        if !rules.permits_context_file(&entry_path) {
            return Err("Plugin entry is denied by active settings".into());
        }
        let meta = fs::symlink_metadata(&entry_path)
            .map_err(|error| format!("Cannot inspect plugin entry: {error}"))?;
        if meta.file_type().is_symlink() {
            let target = entry_path.canonicalize().map_err(|_| {
                "Top-level symlink in command plugin source cannot be resolved".to_owned()
            })?;
            if !target.starts_with(printed) || !rules.permits_context_file(&target) {
                return Err(
                    "Top-level symlink in command plugin source points outside the printed directory"
                        .into(),
                );
            }
        }
        let kind_tag = if entry_path.is_dir() {
            b'D'
        } else if entry_path.is_file() {
            b'F'
        } else {
            b'O'
        };
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(&[kind_tag, 0]);
        symlink(&entry_path, staging.path().join(&name))
            .map_err(|error| format!("Cannot link plugin entry: {error}"))?;
    }
    Ok((staging, hasher.finalize_hex()))
}

pub(super) fn resolve_linked_root(
    cache_dir: &Path,
    cwd: &Path,
    rules: &PermissionRules,
) -> Result<Option<PathBuf>, String> {
    let entries = sorted_dir_entries(cache_dir)?;
    let mut symlinks = Vec::new();
    for (name, path) in &entries {
        let meta = fs::symlink_metadata(path)
            .map_err(|error| format!("Cannot inspect cached plugin entry: {error}"))?;
        if meta.file_type().is_symlink() {
            symlinks.push((name, path));
        }
    }
    if symlinks.is_empty() {
        return Ok(None);
    }
    if symlinks.len() != entries.len() {
        return Err("Linked plugin cache directory contains unexpected non-link entries".into());
    }
    let mut target_root: Option<PathBuf> = None;
    for (name, link_path) in symlinks {
        let raw_target = fs::read_link(link_path)
            .map_err(|error| format!("Cannot read plugin cache link: {error}"))?;
        let Some(parent) = raw_target.parent() else {
            return Err("Invalid plugin cache link target".into());
        };
        if raw_target.file_name() != Some(name.as_os_str()) || !parent.is_absolute() {
            return Err("Invalid plugin cache link target".into());
        }
        let canonical_parent = parent
            .canonicalize()
            .map_err(|error| format!("Cannot open linked plugin directory: {error}"))?;
        if !canonical_parent.is_dir() || !rules.permits_context_file(&canonical_parent) {
            return Err("Cannot access linked plugin directory".into());
        }
        match &target_root {
            Some(existing) if *existing != canonical_parent => {
                return Err("Linked plugin cache entries point to different directories".into());
            }
            None => target_root = Some(canonical_parent.clone()),
            _ => {}
        }
        let resolved = link_path
            .canonicalize()
            .map_err(|error| format!("Cannot resolve linked plugin entry: {error}"))?;
        if !resolved.starts_with(&canonical_parent) || !rules.permits_context_file(&resolved) {
            return Err("Linked plugin entry points outside its source directory".into());
        }
    }
    let target_root = target_root.expect("nonempty symlink list");
    let canonical_cwd = cwd
        .canonicalize()
        .or_else(|_| std::path::absolute(cwd))
        .map_err(|error| format!("Cannot resolve current directory: {error}"))?;
    if canonical_cwd.starts_with(&target_root) {
        return Err(
            "Link-mode command plugin is not loaded for sessions started inside its directory"
                .into(),
        );
    }
    Ok(Some(target_root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_minimal_plugin(dir: &Path, manifest_version: Option<&str>) {
        fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        fs::create_dir_all(dir.join("skills/hello")).unwrap();
        let mut manifest = json!({"name": "demo"});
        if let Some(version) = manifest_version {
            manifest["version"] = json!(version);
        }
        fs::write(dir.join(".claude-plugin/plugin.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("skills/hello/SKILL.md"), "Say hello.").unwrap();
    }

    #[test]
    fn command_source_spec_validates_command_timeout_and_mode() {
        let default_spec =
            CommandSourceSpec::parse(&json!({"source":"command","command":"echo /tmp/p"})).unwrap();
        assert_eq!(default_spec.timeout, 60);
        assert_eq!(default_spec.mode, CommandMode::Copy);

        let linked = CommandSourceSpec::parse(&json!({
            "source":"command",
            "command":"echo /tmp/p",
            "timeout":1,
            "mode":"link"
        }))
        .unwrap();
        assert_eq!(linked.timeout, 1);
        assert_eq!(linked.mode, CommandMode::Link);

        assert!(
            CommandSourceSpec::parse(
                &json!({"source":"command","command":"echo /tmp/p","timeout":600})
            )
            .is_ok()
        );

        for bad in [
            json!({"source":"command","command":""}),
            json!({"source":"command","command":"   "}),
            json!({"source":"command","command":"a".repeat(501)}),
            json!({"source":"command","command":"echo    /tmp/p"}),
            json!({"source":"command","command":"echo\t/tmp/p"}),
            json!({"source":"command","command":"echo /tmp/é"}),
            json!({"source":"command","command":"echo /tmp/p","timeout":0}),
            json!({"source":"command","command":"echo /tmp/p","timeout":601}),
            json!({"source":"command","command":"echo /tmp/p","timeout":1.5}),
            json!({"source":"command","command":"echo /tmp/p","timeout":"60"}),
            json!({"source":"command","command":"echo /tmp/p","mode":"symlink"}),
        ] {
            assert!(CommandSourceSpec::parse(&bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn command_source_rejects_bad_stdout_exit_timeout_and_invalid_directories() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let root = fixture.path().join("registry");
        let work = fixture.path().join("work/nested");
        let empty = fixture.path().join("empty");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(fixture.path().join("work/skills")).unwrap();
        let rules = PermissionRules::default();

        let run = |command: &str, timeout: u64| {
            let spec = CommandSourceSpec {
                command: command.to_owned(),
                timeout,
                mode: CommandMode::Copy,
            };
            let root = root.clone();
            let work = work.clone();
            let rules = rules.clone();
            async move { run_and_cache(&root, ("m", "demo"), &spec, &work, &rules).await }
        };

        assert!(run("exit 1", 5).await.is_err());
        assert!(run("sleep 3", 1).await.unwrap_err().contains("timed out"));
        assert!(run("printf ''", 5).await.is_err());
        assert!(run("printf '/a\\n/b\\n'", 5).await.is_err());
        assert!(run("printf 'relative/path\\n'", 5).await.is_err());
        assert!(
            run(&format!("printf '%s\\n' '{}'", empty.display()), 5)
                .await
                .unwrap_err()
                .contains("no plugin content")
        );
        assert!(
            run(
                &format!("printf '%s\\n' '{}'", fixture.path().join("work").display()),
                5,
            )
            .await
            .unwrap_err()
            .contains("session directory")
        );
    }

    #[test]
    fn command_source_copy_mode_enforces_limits_and_hashes_content() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let root = fixture.path().join("registry");
        let printed = fixture.path().join("printed");
        let outside = fixture.path().join("secret.txt");
        fs::create_dir_all(&root).unwrap();
        fs::write(&outside, "secret").unwrap();
        create_minimal_plugin(&printed, Some("2.0.0"));
        let canonical = printed.canonicalize().unwrap();
        let rules = PermissionRules::default();
        let spec = CommandSourceSpec {
            command: "true".into(),
            timeout: 60,
            mode: CommandMode::Copy,
        };

        let too_large = prepare_cache(
            &root,
            ("m", "demo"),
            &spec,
            &canonical,
            &rules,
            CopyLimits {
                max_bytes: 5,
                max_entries: 100,
            },
        )
        .expect_err("byte limit must reject");
        assert!(too_large.contains("256 MiB"), "{too_large}");

        let too_many = prepare_cache(
            &root,
            ("m", "demo"),
            &spec,
            &canonical,
            &rules,
            CopyLimits {
                max_bytes: 1024 * 1024,
                max_entries: 2,
            },
        )
        .expect_err("entry limit must reject");
        assert!(too_many.contains("20,000 entries"), "{too_many}");

        let first = prepare_cache(
            &root,
            ("m", "demo"),
            &spec,
            &canonical,
            &rules,
            CopyLimits::DEFAULT,
        )
        .unwrap();
        assert!(first.version.starts_with("2.0.0-"), "{}", first.version);
        assert_eq!(first.version.len(), "2.0.0-".len() + 12);

        let repeat = prepare_cache(
            &root,
            ("m", "demo"),
            &spec,
            &canonical,
            &rules,
            CopyLimits::DEFAULT,
        )
        .unwrap();
        assert_eq!(repeat.version, first.version);

        fs::write(printed.join("skills/hello/SKILL.md"), "Updated.").unwrap();
        let changed = prepare_cache(
            &root,
            ("m", "demo"),
            &spec,
            &canonical,
            &rules,
            CopyLimits::DEFAULT,
        )
        .unwrap();
        assert_ne!(changed.version, first.version);

        symlink(&outside, printed.join("escape.txt")).unwrap();
        assert!(
            prepare_cache(
                &root,
                ("m", "demo"),
                &spec,
                &canonical,
                &rules,
                CopyLimits::DEFAULT
            )
            .is_err()
        );
    }

    #[test]
    fn command_source_link_mode_links_top_level_and_guards_symlinks_and_cwd() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let root = fixture.path().join("registry");
        let printed_a = fixture.path().join("printed-a");
        let printed_b = fixture.path().join("printed-b");
        let outside = fixture.path().join("outside.txt");
        let external_cwd = fixture.path().join("work");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&external_cwd).unwrap();
        fs::write(&outside, "outside").unwrap();
        create_minimal_plugin(&printed_a, None);
        create_minimal_plugin(&printed_b, None);
        symlink(
            printed_a.join("skills/hello/SKILL.md"),
            printed_a.join("internal-link.md"),
        )
        .unwrap();
        let canonical_a = printed_a.canonicalize().unwrap();
        let canonical_b = printed_b.canonicalize().unwrap();
        let rules = PermissionRules::default();
        let spec = CommandSourceSpec {
            command: "true".into(),
            timeout: 60,
            mode: CommandMode::Link,
        };

        let linked_a = prepare_cache(
            &root,
            ("m", "demo"),
            &spec,
            &canonical_a,
            &rules,
            CopyLimits::DEFAULT,
        )
        .unwrap();
        assert_eq!(linked_a.version.len(), 12);
        assert!(
            fs::symlink_metadata(linked_a.cache_path.join("skills"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            resolve_linked_root(&linked_a.cache_path, &external_cwd, &rules).unwrap(),
            Some(canonical_a.clone())
        );
        assert!(resolve_linked_root(&linked_a.cache_path, &canonical_a, &rules).is_err());
        assert!(
            resolve_linked_root(&linked_a.cache_path, &canonical_a.join("skills"), &rules).is_err()
        );

        fs::write(printed_a.join("skills/hello/SKILL.md"), "Edited in place.").unwrap();
        let linked_a_same = prepare_cache(
            &root,
            ("m", "demo"),
            &spec,
            &canonical_a,
            &rules,
            CopyLimits::DEFAULT,
        )
        .unwrap();
        assert_eq!(linked_a_same.version, linked_a.version);

        let linked_b = prepare_cache(
            &root,
            ("m", "demo"),
            &spec,
            &canonical_b,
            &rules,
            CopyLimits::DEFAULT,
        )
        .unwrap();
        assert_ne!(linked_b.version, linked_a.version);

        symlink(&outside, printed_b.join("bad-link.txt")).unwrap();
        let error = prepare_cache(
            &root,
            ("m", "demo"),
            &spec,
            &canonical_b,
            &rules,
            CopyLimits::DEFAULT,
        )
        .expect_err("escaping top-level symlink must fail");
        assert!(error.contains("outside the printed directory"), "{error}");
    }
}
