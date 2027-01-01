use std::collections::BTreeSet;
use std::fs::{self, FileType};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use clap::ValueEnum;
use noa_code_tools::{PermissionRules, frontmatter, scalar_field};
use serde_json::{Value, json};

use crate::{tui, working_directory};

mod inventory;
mod manifest;
mod submission;

pub(super) use manifest::reserved_plugin_name;

pub(super) const PLUGIN: &str = ".claude-plugin/plugin.json";
pub(super) const MARKETPLACE: &str = ".claude-plugin/marketplace.json";
const MARKDOWN: [(Kind, &str); 3] = [
    (Kind::Skill, "skills"),
    (Kind::Agent, "agents"),
    (Kind::Command, "commands"),
];

#[derive(clap::Args)]
pub struct Arguments {
    path: PathBuf,
    /// Output the validation report as JSON
    #[arg(long)]
    json: bool,
    /// Apply the local checks for submission to the plugin directory
    #[arg(long, value_enum)]
    profile: Option<Profile>,
    /// Treat warnings as errors
    #[arg(long)]
    strict: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Profile {
    Directory,
}

impl Arguments {
    pub fn run(self, cwd: Option<&Path>) -> ExitCode {
        let result = (|| {
            let target = resolve(&working_directory(cwd)?, &self.path);
            let report = validate(Reader(None), target, self.strict, self.profile)?;
            let mut stdout = io::stdout().lock();
            if self.json {
                serde_json::to_writer(&mut stdout, &report.json())?;
                writeln!(stdout)?;
            } else {
                report.write(stdout)?;
            }
            Ok::<_, io::Error>(report.success)
        })();
        match result {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(error) => {
                eprintln!(
                    "Unexpected error during validation: {}",
                    tui::safe_text(&error.to_string())
                );
                ExitCode::from(2)
            }
        }
    }
}

pub(crate) fn session_notice(path: &str, cwd: &Path, rules: &PermissionRules) -> String {
    let target = resolve(cwd, Path::new(path));
    let result = validate(Reader(Some(rules)), target, false, None).and_then(|report| {
        let mut output = Vec::new();
        report.write(&mut output)?;
        Ok(String::from_utf8(output).expect("the validation report is UTF-8"))
    });
    match result {
        Ok(report) => report.trim_end().to_owned(),
        Err(error) => format!(
            "Unexpected error during validation: {}",
            tui::safe_text(&error.to_string())
        ),
    }
}

pub(super) fn release_manifest(
    root: &Path,
    file: &Path,
    rules: &PermissionRules,
    warnings: &mut String,
) -> Result<Value, String> {
    let reader = Reader(Some(rules));
    reader.check(file).map_err(|error| error.to_string())?;
    let bytes = crate::settings::read_file(file, Some(root)).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            format!("No plugin manifest found. Expected {}.", file.display())
        } else {
            format!("Cannot read plugin manifest {}: {error}", file.display())
        }
    })?;
    let content = std::str::from_utf8(&bytes).map_err(|error| error.to_string())?;
    let (report, document) = manifest::read_text(reader, root, file, Some(Kind::Plugin), content)
        .map_err(|error| error.to_string())?;
    for warning in report.warnings {
        warnings.push_str(&format!("⚠ {}: {}\n", file.display(), warning.message));
    }
    if !report.errors.is_empty() {
        let errors = report
            .errors
            .into_iter()
            .map(|issue| format!("{}: {}", issue.path, issue.message))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!(
            "Plugin validation failed for {}:\n{errors}",
            file.display()
        ));
    }
    Ok(document.expect("a valid manifest has a document"))
}

#[derive(Clone, Copy)]
struct Reader<'a>(Option<&'a PermissionRules>);

impl Reader<'_> {
    fn check(self, path: &Path) -> io::Result<()> {
        if self
            .0
            .is_some_and(|rules| !rules.permits_context_file(path))
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "Reading {} is denied by the session's permission rules",
                    path.display()
                ),
            ));
        }
        Ok(())
    }

    fn text(self, path: &Path) -> io::Result<String> {
        self.check(path)?;
        fs::read_to_string(path)
    }

    fn entries(self, path: &Path) -> io::Result<Vec<fs::DirEntry>> {
        self.check(path)?;
        fs::read_dir(path)?.collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Plugin,
    Marketplace,
    Skill,
    Agent,
    Command,
    Hooks,
    Mcp,
    Lsp,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Plugin => "plugin",
            Self::Marketplace => "marketplace",
            Self::Skill => "skill",
            Self::Agent => "agent",
            Self::Command => "command",
            Self::Hooks => "hooks",
            Self::Mcp => "mcp",
            Self::Lsp => "lsp",
        }
    }
}

struct Issue {
    path: String,
    message: String,
}

struct FileReport {
    file: PathBuf,
    kind: Kind,
    errors: Vec<Issue>,
    warnings: Vec<Issue>,
    notes: Vec<Issue>,
}

impl Issue {
    fn json(&self) -> Value {
        json!({"path":self.path,"message":self.message,"code":null})
    }
}

impl FileReport {
    fn json(&self) -> Value {
        json!({
            "file":self.file,"type":self.kind.label(),
            "errors":self.errors.iter().map(Issue::json).collect::<Vec<_>>(),
            "warnings":self.warnings.iter().map(Issue::json).collect::<Vec<_>>(),
            "notes":self.notes.iter().map(Issue::json).collect::<Vec<_>>(),
            "gatingHooks":[],"wasm":[],"modules":[]
        })
    }

    fn new(file: &Path, kind: Kind) -> Self {
        Self {
            file: file.to_owned(),
            kind,
            errors: vec![],
            warnings: vec![],
            notes: vec![],
        }
    }

    fn error(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.errors.push(Self::issue(path, message));
    }

    fn warn(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.warnings.push(Self::issue(path, message));
    }

    fn issue(path: impl Into<String>, message: impl Into<String>) -> Issue {
        Issue {
            path: path.into(),
            message: message.into(),
        }
    }

    fn has_findings(&self) -> bool {
        !(self.errors.is_empty() && self.warnings.is_empty() && self.notes.is_empty())
    }
}

struct Report {
    success: bool,
    strict: bool,
    target: PathBuf,
    manifest: Option<FileReport>,
    contents: Vec<FileReport>,
    provides: Option<Value>,
    hosts: Option<Value>,
    directory: Option<submission::Report>,
}

impl Report {
    fn json(&self) -> Value {
        json!({
            "success":self.success,"strict":self.strict,"target":self.target,
            "manifest":self.manifest.as_ref().map(FileReport::json),
            "contents":self.contents.iter().map(FileReport::json).collect::<Vec<_>>(),
            "provides":self.provides,"hosts":self.hosts,"advice":[],
            "directory":self.directory.as_ref().map(submission::Report::json)
        })
    }

    fn write(&self, mut output: impl Write) -> io::Result<()> {
        let label = match self.manifest.as_ref().map(|file| file.kind) {
            Some(Kind::Marketplace) => "marketplace manifest",
            Some(_) => "plugin manifest",
            None => "plugin components",
        };
        writeln!(
            output,
            "Validating {label}: {}",
            tui::safe_text(&self.target.to_string_lossy())
        )?;
        for report in self
            .manifest
            .iter()
            .chain(&self.contents)
            .filter(|report| report.has_findings())
        {
            if report.file != self.target {
                writeln!(
                    output,
                    "\n{}",
                    tui::safe_text(&report.file.to_string_lossy())
                )?;
            }
            for (label, issues) in [
                ("Error", &report.errors),
                ("Warning", &report.warnings),
                ("Note", &report.notes),
            ] {
                for issue in issues {
                    writeln!(
                        output,
                        "  {label} [{}] {}",
                        tui::safe_text(&issue.path),
                        tui::safe_text(&issue.message)
                    )?;
                }
            }
        }
        if let Some(directory) = &self.directory {
            directory.write(&mut output)?;
        }
        let errors = self
            .manifest
            .iter()
            .chain(&self.contents)
            .any(|report| !report.errors.is_empty());
        let warnings = self
            .manifest
            .iter()
            .chain(&self.contents)
            .any(|report| !report.warnings.is_empty());
        let verdict = match (self.success, warnings, errors, self.strict) {
            (true, false, _, _) => "Validation passed",
            (true, true, _, _) => "Validation passed with warnings",
            (false, true, false, true) => "Validation failed (--strict treats warnings as errors)",
            _ => "Validation failed",
        };
        writeln!(output, "\n{verdict}")
    }
}

pub(super) fn resolve(cwd: &Path, path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in cwd.join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            component => resolved.push(component),
        }
    }
    resolved
}

fn file_type(path: &Path) -> io::Result<Option<FileType>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.file_type())),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn child_type(root: &Path, relative: &Path) -> io::Result<Option<FileType>> {
    let mut path = root.to_owned();
    let mut found = file_type(root)?;
    for part in relative.components() {
        if !found.is_some_and(|kind| kind.is_dir()) {
            return Ok(None);
        }
        path.push(part);
        found = file_type(&path)?;
    }
    Ok(found)
}

fn validate(
    reader: Reader<'_>,
    input: PathBuf,
    strict: bool,
    profile: Option<Profile>,
) -> io::Result<Report> {
    reader.check(&input)?;
    let mut report = Report {
        success: true,
        strict,
        target: input.clone(),
        manifest: None,
        contents: Vec::new(),
        provides: None,
        hosts: None,
        directory: None,
    };
    match file_type(&input)? {
        Some(kind) if kind.is_dir() => {
            let marketplace =
                child_type(&input, Path::new(MARKETPLACE))?.is_some_and(|kind| kind.is_file());
            let plugin = child_type(&input, Path::new(PLUGIN))?.is_some_and(|kind| kind.is_file());
            if marketplace {
                report.target = input.join(MARKETPLACE);
                report.manifest = Some(
                    manifest::read(reader, &input, &report.target, Some(Kind::Marketplace))?.0,
                );
            }
            if plugin {
                let file = input.join(PLUGIN);
                read_plugin(
                    reader,
                    &input,
                    &file,
                    Some(Kind::Plugin),
                    profile,
                    &mut report,
                )?;
            }
            if !marketplace && !plugin && !scan_project(reader, &input, &mut report.contents)? {
                let mut missing = FileReport::new(&input, Kind::Plugin);
                missing.error("directory", "No manifest found in directory. Expected .claude-plugin/marketplace.json or .claude-plugin/plugin.json");
                report.manifest = Some(missing);
            }
        }
        Some(kind) if kind.is_file() => {
            let parent = input.parent().expect("absolute file path");
            let root = if parent.ends_with(".claude-plugin") {
                parent.parent().unwrap_or(parent)
            } else {
                parent
            };
            read_plugin(
                reader,
                root,
                &input,
                manifest::kind(&input),
                profile,
                &mut report,
            )?;
        }
        Some(kind) if kind.is_symlink() => {
            let component = MARKDOWN.iter().find(|(_, name)| input.ends_with(name));
            let mut invalid =
                FileReport::new(&input, component.map_or(Kind::Plugin, |(kind, _)| *kind));
            invalid.error(
                "directory",
                "Validation targets must be real paths. Pass the target of this symbolic link.",
            );
            if component.is_some() {
                report.contents.push(invalid);
            } else {
                report.manifest = Some(invalid);
            }
        }
        _ => {
            let mut missing = FileReport::new(&input, Kind::Plugin);
            missing.error("file", format!("File not found: {}", input.display()));
            report.manifest = Some(missing);
        }
    }
    report.success = report
        .manifest
        .iter()
        .chain(&report.contents)
        .all(|file| file.errors.is_empty() && (!strict || file.warnings.is_empty()))
        && report
            .directory
            .as_ref()
            .is_none_or(|submission| !submission.blocks(strict));
    Ok(report)
}

fn read_plugin(
    reader: Reader<'_>,
    root: &Path,
    file: &Path,
    kind: Option<Kind>,
    profile: Option<Profile>,
    report: &mut Report,
) -> io::Result<()> {
    let (manifest, document) = manifest::read(reader, root, file, kind)?;
    if manifest.kind == Kind::Plugin {
        if document.is_some() && manifest.errors.is_empty() {
            report.provides = Some(empty_inventory());
        }
        if child_type(root, Path::new("CLAUDE.md"))?.is_some_and(|kind| kind.is_file()) {
            let mut context = FileReport::new(&root.join("CLAUDE.md"), Kind::Plugin);
            context.warn("root", "CLAUDE.md at the plugin root is not loaded as project context. Place shared instructions in a skill instead.");
            report.contents.push(context);
        }
        scan_components(
            reader,
            root,
            document.as_ref(),
            &mut report.contents,
            report.provides.as_mut(),
        )?;
        if let Some(document) = &document {
            if let Some(provides) = report.provides.as_mut()
                && !inventory::collect(reader, root, document, provides)?
            {
                report.provides = None;
            }
            let remote = manifest::config_files(reader, root, file, document, report)?;
            report.directory = Some(submission::inspect(
                reader, root, document, profile, remote,
            )?);
        }
    }
    if report.manifest.is_some() {
        if manifest.has_findings() {
            report.contents.insert(0, manifest);
        }
    } else {
        report.target = file.to_owned();
        report.manifest = Some(manifest);
    }
    Ok(())
}

fn empty_inventory() -> Value {
    json!({
        "modules":[],"hooks":[],"mcpServers":[],"lspServers":[],"monitors":[],
        "skills":[],"commands":[],"agents":[],"outputStyles":[],"themes":[],"workflows":[],"bin":[]
    })
}

fn scan_project(
    reader: Reader<'_>,
    input: &Path,
    results: &mut Vec<FileReport>,
) -> io::Result<bool> {
    if let Some(&(kind, _)) = MARKDOWN.iter().find(|(_, name)| input.ends_with(name)) {
        if let Some(parent) = input.parent().filter(|path| path.ends_with(".claude"))
            && file_type(parent)?.is_some_and(|typ| typ.is_symlink())
        {
            let mut result = FileReport::new(input, kind);
            result.error("directory", "The enclosing .claude directory is a symbolic link. Pass the real directory instead.");
            results.push(result);
        } else {
            scan(reader, input, kind, results, &mut BTreeSet::new())?;
        }
        return Ok(true);
    }
    let root = if input.ends_with(".claude") {
        input.to_owned()
    } else {
        input.join(".claude")
    };
    if file_type(&root)?.is_some_and(|typ| typ.is_symlink()) {
        let mut result = FileReport::new(&root, Kind::Plugin);
        result.warn(
            "directory",
            "The .claude directory is a symbolic link. Its contents were not read.",
        );
        results.push(result);
        return Ok(true);
    }
    let mut found = false;
    for (kind, name) in MARKDOWN {
        let directory = root.join(name);
        found |= scan(reader, &directory, kind, results, &mut BTreeSet::new())?;
    }
    Ok(found)
}

fn scan_components(
    reader: Reader<'_>,
    root: &Path,
    document: Option<&Value>,
    results: &mut Vec<FileReport>,
    mut inventory: Option<&mut Value>,
) -> io::Result<()> {
    for (kind, key) in MARKDOWN {
        let mut names = BTreeSet::new();
        let value = document.and_then(|value| value.get(key));
        let mut seen = BTreeSet::new();
        let explicit = manifest::path_values(value);
        for (_, path) in explicit {
            let relative = Path::new(path);
            if !manifest::relative(path, kind == Kind::Skill) || !seen.insert(relative) {
                continue;
            }
            let path = root.join(relative);
            match child_type(root, relative)? {
                Some(typ) if typ.is_dir() => {
                    scan(reader, &path, kind, results, &mut names).map(|_| ())?
                }
                Some(typ) if typ.is_file() && kind != Kind::Skill => {
                    markdown(reader, &path, kind, results, &mut names)?
                }
                _ => {}
            }
        }
        if (kind == Kind::Skill || value.is_none() || value.is_some_and(Value::is_object))
            && !seen.iter().any(|path| *path == Path::new(key))
        {
            if value.is_none() || kind == Kind::Skill {
                scan(reader, &root.join(key), kind, results, &mut names)?;
            }
            if kind == Kind::Command
                && let Some(commands) = value.and_then(Value::as_object)
            {
                names.extend(commands.keys().cloned());
            }
        }
        if let Some(inventory) = inventory.as_deref_mut()
            && let Some(plugin) = document.and_then(|value| value["name"].as_str())
        {
            inventory[key] = json!(
                names
                    .into_iter()
                    .map(|name| format!("{plugin}:{name}"))
                    .collect::<Vec<_>>()
            );
        }
    }
    Ok(())
}

fn scan(
    reader: Reader<'_>,
    directory: &Path,
    kind: Kind,
    results: &mut Vec<FileReport>,
    names: &mut BTreeSet<String>,
) -> io::Result<bool> {
    let Some(typ) = file_type(directory)? else {
        return Ok(false);
    };
    if typ.is_symlink() {
        let mut result = FileReport::new(directory, kind);
        result.warn(
            "directory",
            "This directory is a symbolic link. Its contents were not read.",
        );
        results.push(result);
        return Ok(true);
    }
    if !typ.is_dir() {
        return Ok(false);
    }
    if kind == Kind::Skill
        && child_type(directory, Path::new("SKILL.md"))?.is_some_and(|typ| typ.is_file())
    {
        markdown(reader, &directory.join("SKILL.md"), kind, results, names)?;
        return Ok(true);
    }
    let mut pending = vec![directory.to_owned()];
    while let Some(directory) = pending.pop() {
        let mut entries = reader.entries(&directory)?;
        entries.sort_by_key(|entry| entry.file_name());
        let mut skipped = 0;
        let mut subdirs = Vec::new();
        for entry in entries {
            let typ = entry.file_type()?;
            let path = entry.path();
            if typ.is_symlink() {
                skipped += 1;
            } else if kind == Kind::Skill && typ.is_dir() {
                let skill = path.join("SKILL.md");
                if file_type(&skill)?.is_some_and(|typ| typ.is_file()) {
                    markdown(reader, &skill, kind, results, names)?;
                }
            } else if typ.is_dir() {
                subdirs.push(path);
            } else if typ.is_file()
                && path.extension().is_some_and(|extension| extension == "md")
                && kind != Kind::Skill
            {
                markdown(reader, &path, kind, results, names)?;
            }
        }
        pending.extend(subdirs.into_iter().rev());
        if skipped > 0 {
            let mut result = FileReport::new(&directory, kind);
            result.warn(
                "directory",
                format!("Skipped {skipped} symbolic link(s). Validate their targets separately."),
            );
            results.push(result);
        }
    }
    Ok(true)
}

fn markdown(
    reader: Reader<'_>,
    path: &Path,
    kind: Kind,
    results: &mut Vec<FileReport>,
    names: &mut BTreeSet<String>,
) -> io::Result<()> {
    let text = reader.text(path)?;
    let mut result = FileReport::new(path, kind);
    let header =
        frontmatter(text.strip_prefix('\u{feff}').unwrap_or(&text)).map(|(header, _)| header);
    let name = if kind == Kind::Skill {
        path.parent().and_then(Path::file_name)
    } else {
        path.file_stem()
    };
    if let Some(name) = name.and_then(|name| name.to_str()) {
        names.insert(name.to_owned());
    }
    match header {
        None if kind == Kind::Agent => {}
        None => result.warn(
            "frontmatter",
            "No frontmatter block found. Add YAML frontmatter at the top of the file.",
        ),
        Some(header)
            if scalar_field(header, "description").is_none_or(|value| value.trim().is_empty()) =>
        {
            result.warn(
                "description",
                format!(
                    "No description in frontmatter. Describe when to use this {}.",
                    kind.label()
                ),
            );
        }
        _ => {}
    }
    if result.has_findings() {
        results.push(result);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_marketplace_checks_command_source_fields() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let dir = fixture.path();
        fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        let manifest = dir.join(MARKETPLACE);
        fs::write(
            &manifest,
            json!({
                "name": "tools",
                "owner": {"name": "Team"},
                "description": "Dynamic plugins",
                "plugins": [{
                    "name": "formatter",
                    "source": {
                        "source": "command",
                        "command": "my-tool plugin-path",
                        "timeout": 120,
                        "mode": "link"
                    }
                }]
            })
            .to_string(),
        )
        .unwrap();
        let valid = validate(Reader(None), dir.to_owned(), false, None).unwrap();
        assert!(valid.success);

        fs::write(
            &manifest,
            json!({
                "name": "tools",
                "owner": {"name": "Team"},
                "description": "Dynamic plugins",
                "plugins": [{
                    "name": "formatter",
                    "source": {
                        "source": "command",
                        "command": "bad    spaces",
                        "timeout": 601,
                        "mode": "invalid"
                    }
                }]
            })
            .to_string(),
        )
        .unwrap();
        let invalid = validate(Reader(None), dir.to_owned(), false, None).unwrap();
        assert!(!invalid.success);
        let errors = &invalid.manifest.unwrap().errors;
        assert!(
            errors
                .iter()
                .any(|issue| issue.path == "plugins[0].source.command")
        );
        assert!(
            errors
                .iter()
                .any(|issue| issue.path == "plugins[0].source.timeout")
        );
        assert!(
            errors
                .iter()
                .any(|issue| issue.path == "plugins[0].source.mode")
        );
    }
}
