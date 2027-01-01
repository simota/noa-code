use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader, ErrorKind, IsTerminal, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use noa_code_agent::Session;
use noa_code_core::file_lock::{FileLock, INHERITED_LOCK_GRACE};
use noa_code_core::read_path::open_canonical_regular_file;
use serde_json::Value;

use crate::managed_sessions::{self, Store, parse_session_id};
use crate::settings;
use crate::tui::safe_text;

#[derive(clap::Args)]
pub(crate) struct Arguments {
    /// Project directory
    path: Option<PathBuf>,
    /// Delete local data for every project
    #[arg(long)]
    all: bool,
    /// Preview the files and settings that would be deleted
    #[arg(long)]
    dry_run: bool,
    /// Confirm each item individually
    #[arg(short, long)]
    interactive: bool,
    /// Skip the overall confirmation
    #[arg(short, long)]
    yes: bool,
}

struct Inventory {
    config: Option<PathBuf>,
    global: Option<PathBuf>,
    projects: BTreeMap<String, Value>,
    history: Option<(Target, String)>,
    archives: Vec<Archive>,
    sessions: Vec<ManagedSession>,
    background: Vec<(PathBuf, String, Target)>,
    checkpoints: Vec<(PathBuf, Target)>,
}

struct Archive {
    directory: Target,
    projects: BTreeSet<PathBuf>,
    sessions: Vec<(String, PathBuf)>,
}

struct ManagedSession {
    id: String,
    project: PathBuf,
    directory: Target,
    transcripts: Vec<PathBuf>,
}

struct Target {
    path: PathBuf,
    metadata: Metadata,
}

enum Change {
    Remove(Target, Vec<PathBuf>),
    Background(Target, String),
    ProjectSetting {
        path: PathBuf,
        name: String,
        recorded: Value,
    },
    History {
        target: Target,
        remaining: String,
    },
}

struct Item {
    change: Change,
    description: &'static str,
}

impl Arguments {
    pub(crate) fn run(self, cwd: Option<&Path>) -> io::Result<()> {
        if self.all && self.path.is_some() {
            return Err(io::Error::other("Use either a path or --all, not both."));
        }
        if self.all && self.interactive {
            return Err(io::Error::other(
                "-i/--interactive doesn't work with --all.",
            ));
        }
        let cwd = crate::working_directory(cwd)?;
        let inventory = Inventory::load()?;
        let explicit = self.path.map(|path| absolute_project(&cwd.join(path)));
        let mut terminal = None;
        let project = match (explicit, self.all) {
            (Some(path), _) => Some(path),
            (None, true) => None,
            (None, false) => {
                let input = terminal.insert(terminal_input()?);
                let project = select_project(&inventory, input)?;
                Some(project)
            }
        };
        let items = inventory.plan(project.as_deref())?;
        let scope = project
            .as_deref()
            .map_or_else(|| "all projects".to_owned(), display);
        if items.is_empty() {
            return Err(io::Error::new(
                ErrorKind::NotFound,
                format!("No local project data found for {scope}."),
            ));
        }
        println!("\nPurge plan for {scope}:\n");
        for item in &items {
            println!("  {}\n           {}", item.change.label(), item.description);
        }
        println!("\nThis operation deletes locally stored data on this computer.");
        if self.dry_run {
            println!("Dry run: {} item(s) would be deleted.", items.len());
            return Ok(());
        }
        let selected = if self.interactive {
            let input = match &mut terminal {
                Some(input) => input,
                None => terminal.insert(terminal_input()?),
            };
            let mut selected = Vec::new();
            for item in items {
                if confirm(&format!("Delete {}?", item.change.label()), input)? {
                    selected.push(item);
                }
            }
            selected
        } else {
            if !self.yes
                && !confirm(
                    &format!(
                        "Delete {} item(s) for {scope}? This can't be undone.",
                        items.len()
                    ),
                    &mut io::stdin().lock(),
                )?
            {
                return Err(io::Error::other("Stopped. Nothing was deleted."));
            }
            items
        };
        let mut locks = Vec::new();
        for item in &selected {
            item.change.prepare(&mut locks)?;
        }
        let count = selected.len();
        for item in selected {
            item.change.apply()?;
        }
        println!("Purged {count} item(s) for {scope}.");
        Ok(())
    }
}

impl Inventory {
    fn load() -> io::Result<Self> {
        let config = crate::claude_config_dir().map(canonical_root).transpose()?;
        let global = crate::mcp::global_config(config.as_deref())
            .map(|path| {
                canonical_root(path.parent().expect("configuration parent").to_owned())
                    .map(|parent| parent.join(".claude.json"))
            })
            .transpose()?;
        let projects = match global.as_deref().map(Target::new).transpose()?.flatten() {
            Some(target) => settings::read_object(&target.path, target.parent())?
                .remove("projects")
                .and_then(|value| value.as_object().cloned())
                .unwrap_or_default()
                .into_iter()
                .collect(),
            None => BTreeMap::new(),
        };
        let mut archives = Vec::new();
        let mut history = None;
        if let Some(config) = &config {
            for directory in targets(&config.join("projects"))? {
                if directory.metadata.is_dir() {
                    archives.push(Archive::load(directory)?);
                }
            }
            if let Some(target) = Target::new(&config.join("history.jsonl"))? {
                let mut contents = String::new();
                open_canonical_regular_file(&target.path)?.read_to_string(&mut contents)?;
                history = Some((target, contents));
            }
        }
        let state = canonical_root(managed_sessions::state_directory()?)?;
        let sessions = if Target::new(&state.join("sessions"))?.is_some() {
            ManagedSession::load(&state)?
        } else {
            Vec::new()
        };
        let mut background = Vec::new();
        for directory in targets(&crate::background_sessions::jobs_directory(&state))? {
            if !directory.metadata.is_dir() {
                continue;
            }
            let Some(id) = directory
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| parse_session_id(name).ok())
            else {
                continue;
            };
            if let Ok(workspace) = crate::background_sessions::purge_workspace(&id) {
                background.push((workspace, id, directory));
            }
        }
        let mut checkpoints = Vec::new();
        for file in targets(&state.join("file-checkpoints"))? {
            let stem = file.path.file_stem().and_then(|name| name.to_str());
            if file.metadata.is_file()
                && file.path.extension().is_some_and(|kind| kind == "json")
                && stem.is_some_and(|stem| parse_session_id(stem).is_ok())
                && let Ok(workspace) =
                    noa_code_tools::checkpoints::FileCheckpoints::recorded_workspace(&file.path)
            {
                checkpoints.push((workspace, file));
            }
        }
        Ok(Self {
            config,
            global,
            projects,
            history,
            archives,
            sessions,
            background,
            checkpoints,
        })
    }

    fn paths(&self) -> BTreeSet<PathBuf> {
        self.projects
            .keys()
            .map(PathBuf::from)
            .chain(
                self.archives
                    .iter()
                    .flat_map(|archive| archive.projects.iter().cloned()),
            )
            .chain(self.sessions.iter().map(|session| session.project.clone()))
            .chain(
                self.background
                    .iter()
                    .map(|(project, _, _)| project.clone()),
            )
            .chain(self.checkpoints.iter().map(|(project, _)| project.clone()))
            .chain(
                self.history
                    .iter()
                    .flat_map(|(_, text)| text.lines().filter_map(history_project)),
            )
            .filter(|path| path.is_absolute())
            .collect()
    }

    fn plan(self, project: Option<&Path>) -> io::Result<Vec<Item>> {
        let matches = |path: &Path| project.is_none_or(|selected| selected == path);
        let mut items = Vec::new();
        let related = self.paths();
        let mut session_ids = BTreeSet::new();
        let mut foreign_ids = BTreeSet::new();
        let mut background_ids = BTreeSet::new();
        for (workspace, id, directory) in self.background {
            if matches(&workspace) {
                session_ids.insert(id.clone());
                background_ids.insert(id.clone());
                items.push(Item {
                    change: Change::Background(directory, id),
                    description: "background session records",
                });
            } else {
                foreign_ids.insert(id);
            }
        }
        for session in self.sessions {
            if matches(&session.project) || background_ids.contains(&session.id) {
                session_ids.insert(session.id);
                add_removal(
                    &mut items,
                    session.directory,
                    session.transcripts,
                    "noa-code session and its subagent records",
                );
            } else {
                foreign_ids.insert(session.id);
            }
        }
        if let Some(project) = project {
            let key = project_key(project);
            for archive in self.archives {
                if archive
                    .directory
                    .path
                    .file_name()
                    .is_none_or(|name| name != key.as_str())
                {
                    foreign_ids.extend(archive.sessions.into_iter().map(|(id, _)| id));
                    continue;
                }
                if archive.projects.iter().any(|owner| owner != project)
                    || related
                        .iter()
                        .any(|other| other != project && project_key(other) == key)
                {
                    return Err(io::Error::other(format!(
                        "Cannot determine which project owns {}.",
                        display(&archive.directory.path),
                    )));
                }
                let transcripts = archive
                    .sessions
                    .into_iter()
                    .map(|(id, path)| {
                        session_ids.insert(id);
                        path
                    })
                    .collect();
                add_removal(
                    &mut items,
                    archive.directory,
                    transcripts,
                    "project transcripts and memory",
                );
            }
        } else if let Some(config) = &self.config
            && let Some(directory) = Target::new(&config.join("projects"))?
            && directory.metadata.is_dir()
        {
            let known_keys: BTreeSet<_> = related.iter().map(|path| project_key(path)).collect();
            let mut archived = Vec::new();
            for archive in self.archives {
                let name = archive
                    .directory
                    .path
                    .file_name()
                    .and_then(|name| name.to_str());
                if name.is_some_and(|name| known_keys.contains(name))
                    || name.is_some_and(|name| {
                        name.starts_with('-')
                            && name
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    }) && (!archive.sessions.is_empty()
                        || Target::new(&archive.directory.path.join("memory/MEMORY.md"))?
                            .is_some_and(|target| target.metadata.is_file()))
                {
                    let locks = archive.sessions.into_iter().map(|(_, path)| path).collect();
                    archived.push((archive.directory, locks));
                }
            }
            add_group(
                &mut items,
                directory,
                archived,
                "all project transcripts and memory",
            )?;
        }
        session_ids.retain(|id| !foreign_ids.contains(id));
        for (workspace, checkpoint) in self.checkpoints {
            if matches(&workspace) {
                let activity = Target::new(&checkpoint.path.with_extension("activity"))?;
                let locks = activity.iter().map(|file| file.path.clone()).collect();
                add_removal(&mut items, checkpoint, locks, "file edit checkpoint");
                if let Some(activity) = activity {
                    add_removal(
                        &mut items,
                        activity,
                        Vec::new(),
                        "file edit checkpoint activity",
                    );
                }
            }
        }
        if let Some(config) = self.config {
            for team in targets(&config.join("teams"))? {
                if !team.metadata.is_dir() {
                    continue;
                }
                let Some(team_file) = Target::new(&team.path.join("config.json"))? else {
                    continue;
                };
                let Ok(record) = serde_json::from_reader::<_, Value>(open_canonical_regular_file(
                    &team_file.path,
                )?) else {
                    continue;
                };
                let Some(id) = record["leadSessionId"]
                    .as_str()
                    .and_then(|id| parse_session_id(id).ok())
                else {
                    continue;
                };
                let name = format!("session-{}", &id[..8]);
                if team
                    .path
                    .file_name()
                    .is_none_or(|file| file != name.as_str())
                    || project.is_some() && !session_ids.contains(&id)
                {
                    continue;
                }
                let lock = config.join("tasks").join(name).join(".noa-code-team.lock");
                let locks = Target::new(&lock)?
                    .into_iter()
                    .map(|target| target.path)
                    .collect();
                add_removal(&mut items, team, locks, "noa-code agent team records");
            }
            for (folder, extension, label) in [
                ("tasks", None, "session task lists"),
                ("debug", Some("txt"), "session debug logs"),
                ("file-history", None, "session file edit history"),
            ] {
                if project.is_none() {
                    if let Some(target) =
                        Target::new(&config.join(folder))?.filter(|target| target.metadata.is_dir())
                    {
                        let mut owned = Vec::new();
                        for entry in targets(&target.path)? {
                            if standard_session_data(&entry, extension) {
                                owned.push((entry, Vec::new()));
                            } else if folder == "tasks" && known_team_tasks(&entry)? {
                                let locks = Target::new(&entry.path.join(".noa-code-team.lock"))?
                                    .into_iter()
                                    .map(|lock| lock.path)
                                    .collect();
                                owned.push((entry, locks));
                            }
                        }
                        add_group(&mut items, target, owned, label)?;
                    }
                    continue;
                }
                for id in &session_ids {
                    let file =
                        extension.map_or_else(|| id.clone(), |suffix| format!("{id}.{suffix}"));
                    if let Some(target) = Target::new(&config.join(folder).join(file))?
                        .filter(|target| standard_session_data(target, extension))
                    {
                        add_removal(&mut items, target, Vec::new(), label);
                    }
                    if folder == "tasks" {
                        let team_tasks = config.join("tasks").join(format!("session-{}", &id[..8]));
                        if let Some(owner) =
                            Target::new(&team_tasks.join(".noa-code-session.json"))?
                            && serde_json::from_reader::<_, Value>(open_canonical_regular_file(
                                &owner.path,
                            )?)?["sessionId"]
                                == id.as_str()
                            && let Some(target) = Target::new(&team_tasks)?
                        {
                            let locks = Target::new(&team_tasks.join(".noa-code-team.lock"))?
                                .into_iter()
                                .map(|lock| lock.path)
                                .collect();
                            add_removal(&mut items, target, locks, label);
                        }
                    }
                }
            }
        }
        if let Some(global) = self.global {
            for (name, recorded) in self.projects {
                if matches(Path::new(&name)) {
                    items.push(Item {
                        change: Change::ProjectSetting {
                            path: global.clone(),
                            name,
                            recorded,
                        },
                        description: "project entry in the global configuration",
                    });
                }
            }
        }
        if let Some((target, text)) = self.history {
            if project.is_none() {
                add_removal(
                    &mut items,
                    target,
                    Vec::new(),
                    "prompt history across all projects",
                );
            } else {
                let remaining: String = text
                    .split_inclusive('\n')
                    .filter(|line| history_project(line).is_none_or(|path| !matches(&path)))
                    .collect();
                if remaining.len() != text.len() {
                    items.push(Item {
                        change: Change::History { target, remaining },
                        description: "prompts typed in this project",
                    });
                }
            }
        }
        let protected = items
            .iter()
            .filter_map(|item| match &item.change {
                Change::Remove(target, _) | Change::Background(target, _)
                    if target.metadata.is_dir() =>
                {
                    Some(&target.path)
                }
                _ => None,
            })
            .find(|target| {
                related
                    .iter()
                    .map(PathBuf::as_path)
                    .chain(project)
                    .any(|path| path.starts_with(target))
            });
        if let Some(path) = protected {
            return Err(io::Error::other(format!(
                "Purge target contains a project directory: {}",
                display(path)
            )));
        }
        Ok(items)
    }
}

impl Archive {
    fn load(directory: Target) -> io::Result<Self> {
        let mut projects = BTreeSet::new();
        let mut sessions = Vec::new();
        for target in targets(&directory.path)? {
            let id = target
                .path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(|stem| parse_session_id(stem).ok());
            let Some(id) = id.filter(|_| {
                target.metadata.is_file()
                    && target
                        .path
                        .extension()
                        .is_some_and(|extension| extension == "jsonl")
            }) else {
                continue;
            };
            let file = open_canonical_regular_file(&target.path)?;
            for line in BufReader::new(file.take(1024 * 1024)).lines().take(64) {
                let Ok(line) = line else { break };
                if let Some(path) = serde_json::from_str::<Value>(&line)
                    .ok()
                    .and_then(|record| record["cwd"].as_str().map(PathBuf::from))
                    .filter(|path| path.is_absolute())
                {
                    projects.insert(path);
                    break;
                }
            }
            sessions.push((id, target.path));
        }
        Ok(Self {
            directory,
            projects,
            sessions,
        })
    }
}

impl ManagedSession {
    fn load(state: &Path) -> io::Result<Vec<Self>> {
        let mut directories = BTreeMap::<_, Vec<_>>::new();
        for path in Store::from_state_directory(state).paths(true)? {
            directories
                .entry(path.parent().expect("managed session directory").to_owned())
                .or_default()
                .push(path);
        }
        let mut sessions = Vec::new();
        for (path, transcripts) in directories {
            let Some(directory) = Target::new(&path)? else {
                continue;
            };
            let Ok(config) = Session::inspect(&transcripts[0]) else {
                continue;
            };
            if transcripts
                .iter()
                .skip(1)
                .any(|path| !Session::inspect(path).is_ok_and(|other| other.cwd == config.cwd))
            {
                continue;
            }
            let id =
                managed_sessions::id_from_transcript(&transcripts[0]).expect("managed session ID");
            sessions.push(Self {
                id,
                project: config.cwd,
                directory,
                transcripts,
            });
        }
        Ok(sessions)
    }
}

fn add_removal(
    items: &mut Vec<Item>,
    target: Target,
    locks: Vec<PathBuf>,
    description: &'static str,
) {
    items.push(Item {
        change: Change::Remove(target, locks),
        description,
    });
}

fn standard_session_data(entry: &Target, extension: Option<&str>) -> bool {
    let id = match extension {
        Some(extension)
            if entry.metadata.is_file()
                && entry
                    .path
                    .extension()
                    .is_some_and(|suffix| suffix == extension) =>
        {
            entry.path.file_stem()
        }
        None if entry.metadata.is_dir() => entry.path.file_name(),
        _ => None,
    };
    id.and_then(|name| name.to_str())
        .is_some_and(|name| parse_session_id(name).is_ok())
}

fn known_team_tasks(entry: &Target) -> io::Result<bool> {
    if !entry.metadata.is_dir() {
        return Ok(false);
    }
    let Some(owner) = Target::new(&entry.path.join(".noa-code-session.json"))? else {
        return Ok(false);
    };
    let Ok(record) = serde_json::from_reader::<_, Value>(open_canonical_regular_file(&owner.path)?)
    else {
        return Ok(false);
    };
    Ok(record["sessionId"]
        .as_str()
        .and_then(|id| parse_session_id(id).ok())
        .is_some_and(|id| {
            entry
                .path
                .file_name()
                .is_some_and(|name| name == format!("session-{}", &id[..8]).as_str())
        }))
}

fn add_group(
    items: &mut Vec<Item>,
    directory: Target,
    children: Vec<(Target, Vec<PathBuf>)>,
    description: &'static str,
) -> io::Result<()> {
    let mut complete = true;
    for entry in fs::read_dir(&directory.path)? {
        let path = entry?.path();
        if !children.iter().any(|(child, _)| child.path == path) {
            complete = false;
            break;
        }
    }
    if complete {
        let locks = children.into_iter().flat_map(|(_, locks)| locks).collect();
        add_removal(items, directory, locks, description);
    } else {
        for (child, locks) in children {
            add_removal(items, child, locks, description);
        }
    }
    Ok(())
}

impl Change {
    fn label(&self) -> String {
        match self {
            Self::Remove(target, _) | Self::Background(target, _) => format!(
                "{}:  {}",
                if target.metadata.is_dir() {
                    "dir"
                } else {
                    "file"
                },
                display(&target.path),
            ),
            Self::ProjectSetting { name, .. } => format!("config: projects[{:?}]", safe_text(name)),
            Self::History { target, .. } => format!("filter: {}", display(&target.path)),
        }
    }

    fn prepare(&self, locks: &mut Vec<FileLock>) -> io::Result<()> {
        if let Self::Remove(target, paths) = self {
            target.verify()?;
            for path in paths {
                let file = open_canonical_regular_file(path)?;
                let meta = file.metadata()?;
                if locks.iter().any(|lock| {
                    lock.metadata().is_ok_and(|locked| {
                        (meta.dev(), meta.ino()) == (locked.dev(), locked.ino())
                    })
                }) {
                    continue;
                }
                let lock =
                    FileLock::exclusive_within(file, INHERITED_LOCK_GRACE).map_err(|error| {
                        let error = io::Error::from(error);
                        io::Error::new(
                            error.kind(),
                            format!("Cannot delete {}: {error}", display(path)),
                        )
                    })?;
                locks.push(lock);
            }
        }
        if let Self::History { target, .. } = self {
            target.verify()?;
        }
        if let Self::Background(target, id) = self {
            target.verify()?;
            locks.extend(crate::background_sessions::lock_purge_data(
                id,
                &target.path,
            )?);
        }
        if let Self::ProjectSetting {
            path,
            name,
            recorded,
        } = self
        {
            let root = path.parent().expect("configuration parent");
            if settings::read_object(path, root)?
                .get("projects")
                .and_then(|projects| projects.get(name))
                != Some(recorded)
            {
                return Err(io::Error::other(
                    "Project settings changed since the purge preview.",
                ));
            }
        }
        Ok(())
    }

    fn apply(self) -> io::Result<()> {
        match self {
            Self::Remove(target, _) | Self::Background(target, _) => {
                let (parent, path) = target.bound_path()?;
                let result = if target.metadata.is_dir() {
                    fs::remove_dir_all(path)
                } else {
                    fs::remove_file(path)
                };
                drop(parent);
                result
            }
            Self::ProjectSetting {
                path,
                name,
                recorded,
            } => {
                let root = path.parent().expect("configuration parent");
                settings::update_settings_file(root, ".claude.json", |object| {
                    let projects = object
                        .get_mut("projects")
                        .and_then(Value::as_object_mut)
                        .filter(|projects| projects.get(&name) == Some(&recorded))
                        .ok_or_else(|| {
                            io::Error::other("Project settings changed since the purge preview.")
                        })?;
                    projects.remove(&name);
                    Ok(())
                })
            }
            Self::History { target, remaining } => {
                let (parent, path) = target.bound_path()?;
                let result = settings::replace_file_contents(&path, &remaining);
                drop(parent);
                result
            }
        }
    }
}

impl Target {
    fn new(path: &Path) -> io::Result<Option<Self>> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !(metadata.is_dir() || metadata.is_file()) || path.canonicalize()? != path {
            return Ok(None);
        }
        Ok(Some(Self {
            path: path.to_owned(),
            metadata,
        }))
    }

    fn parent(&self) -> &Path {
        self.path.parent().expect("storage location has a parent")
    }

    fn verify(&self) -> io::Result<()> {
        let valid = Self::new(&self.path)?.is_some_and(|current| self.matches(&current.metadata));
        if valid {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "Purge target changed: {}",
                display(&self.path)
            )))
        }
    }

    fn matches(&self, metadata: &Metadata) -> bool {
        metadata.dev() == self.metadata.dev()
            && metadata.ino() == self.metadata.ino()
            && metadata.modified().ok() == self.metadata.modified().ok()
            && metadata.len() == self.metadata.len()
    }

    fn bound_path(&self) -> io::Result<(File, PathBuf)> {
        let parent = File::open(self.parent())?;
        let stored = parent.metadata()?;
        let current = self.parent().symlink_metadata()?;
        if !current.is_dir()
            || (stored.dev(), stored.ino()) != (current.dev(), current.ino())
            || self.parent().canonicalize()? != self.parent()
        {
            return Err(io::Error::other(format!(
                "Purge directory changed: {}",
                display(self.parent())
            )));
        }
        #[cfg(target_os = "linux")]
        let path = {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()))
                .join(self.path.file_name().expect("purge target name"))
        };
        #[cfg(not(target_os = "linux"))]
        let path = self.path.clone();
        if !self.matches(&path.symlink_metadata()?) {
            return Err(io::Error::other(format!(
                "Purge target changed: {}",
                display(&self.path)
            )));
        }
        Ok((parent, path))
    }
}

fn targets(directory: &Path) -> io::Result<Vec<Target>> {
    if Target::new(directory)?.is_none_or(|target| !target.metadata.is_dir()) {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(directory)? {
        if let Some(target) = Target::new(&entry?.path())? {
            result.push(target);
        }
    }
    result.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(result)
}

fn canonical_root(path: PathBuf) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    };
    Ok(absolute_project(&absolute))
}

fn absolute_project(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        let mut result = PathBuf::new();
        for part in path.components() {
            if part == Component::ParentDir {
                result.pop();
            } else {
                result.push(part.as_os_str());
            }
        }
        result
    })
}

fn project_key(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect()
}

fn history_project(line: &str) -> Option<PathBuf> {
    let record = serde_json::from_str::<Value>(line).ok()?;
    record["project"].as_str().map(PathBuf::from)
}

fn display(path: &Path) -> String {
    safe_text(&path.to_string_lossy())
}

fn terminal_input() -> io::Result<Box<dyn BufRead>> {
    if io::stdin().is_terminal() {
        return Ok(Box::new(BufReader::new(io::stdin())));
    }
    let terminal = File::open("/dev/tty").map_err(|_| {
        io::Error::other("A terminal is needed to pick a project or confirm individual items. Pass a project path without -i for a single confirmation.")
    })?;
    Ok(Box::new(BufReader::new(terminal)))
}

fn select_project(inventory: &Inventory, input: &mut impl BufRead) -> io::Result<PathBuf> {
    let paths: Vec<_> = inventory.paths().into_iter().collect();
    if paths.is_empty() {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            "No local project data found.",
        ));
    }
    println!("Select a project to purge");
    for (index, path) in paths.iter().enumerate() {
        println!("  {}. {}", index + 1, display(path));
    }
    let choice = answer("Project number (Enter to cancel):", input)?;
    choice
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|index| index.checked_sub(1))
        .and_then(|index| paths.get(index).cloned())
        .ok_or_else(|| io::Error::other("Stopped. Nothing was deleted."))
}

fn confirm(prompt: &str, input: &mut impl BufRead) -> io::Result<bool> {
    let choice = answer(&format!("{prompt} [y/N]"), input)?;
    Ok(matches!(
        choice.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn answer(prompt: &str, input: &mut impl BufRead) -> io::Result<String> {
    print!("{prompt} ");
    io::stdout().flush()?;
    let mut response = String::new();
    input.read_line(&mut response)?;
    Ok(response)
}
