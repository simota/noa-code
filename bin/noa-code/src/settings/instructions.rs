use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use noa_code_agent::{
    FileInstruction, FileInstructionLookup, InstructionObserver, InstructionPrompt,
    InstructionSources, additional_directory_instruction_imports, system_prompt_with_base_imports,
    system_prompt_with_workspace_imports, user_instructions,
};
use noa_code_core::instruction_markdown::{
    ExternalInstructions, InstructionLoad, InstructionReason,
};
use noa_code_tools::memory::MemoryDirectory;
use noa_code_tools::{
    ClaudePermissionMode, InstructionExcludes, PathInstructions, PermissionRules,
};

use crate::tui;

use super::Settings;
use super::local::LocalSettings;
use super::memory::{self, AutoMemory};

#[derive(Clone)]
pub struct InstructionSettings {
    cwd: PathBuf,
    always: Option<Vec<String>>,
    personal: Option<PathBuf>,
    managed_claude_md: Option<String>,
    permissions: Arc<PermissionRules>,
    pub sources: InstructionSources,
    pub trusted: bool,
    pub disabled: bool,
    additional_enabled: bool,
    exclusions: InstructionExcludes,
    external: Arc<ImportApproval>,
    observer: Arc<InstructionObserver>,
    auto_memory: AutoMemory,
    profile_memory: Arc<RwLock<Option<MemoryDirectory>>>,
}

impl InstructionSettings {
    pub fn enabled(&self) -> bool {
        !self.disabled
            && (self.managed_claude_md.is_some()
                || self.sources.user && self.personal.is_some()
                || self.trusted && (self.sources.project || self.sources.local))
    }

    pub fn file_instructions(&self) -> Option<Arc<FileInstructionLookup>> {
        let project = self.trusted && self.sources.project;
        let local = self.trusted && self.sources.local;
        let personal = self.personal.as_deref().filter(|_| self.sources.user);
        if !self.enabled() {
            return None;
        }
        let rules = PathInstructions::new(&self.cwd, personal, project, self.permissions.clone())
            .with_nested_guides(&self.cwd, project, local, self.additional_enabled)
            .with_exclusions(self.exclusions.clone());
        let external = self.external.clone();
        let observer = self.observer.clone();
        Some(Arc::new(move |file| {
            external
                .load(|approval| Ok(rules.attachments(file, approval)))
                .unwrap_or_else(|error| {
                    eprintln!(
                        "Cannot approve external instruction imports: {}",
                        tui::safe_text(&error)
                    );
                    rules.attachments(file, ExternalInstructions::Blocked)
                })
                .into_iter()
                .map(|attachment| FileInstruction::observe(attachment, observer.clone()))
                .collect()
        }))
    }

    pub fn new(
        cwd: &Path,
        always: Option<&[String]>,
        settings: &Settings,
        sources: InstructionSources,
        trusted: bool,
        interactive: Option<bool>,
    ) -> Result<Self, String> {
        let disabled = settings.instruction_files_disabled();
        let local = LocalSettings::for_workspace(cwd);
        let personal = crate::claude_config_dir();
        let auto_memory = AutoMemory::new(&local.root, settings, personal.as_deref(), sources.user);
        let decision = if !disabled && trusted && (sources.project || sources.local) {
            local.external_imports_allowed().map_err(|error| {
                format!("cannot read approval for external instruction imports: {error}")
            })?
        } else {
            Some(false)
        };
        let observer = {
            let cwd = cwd.to_owned();
            let permissions = settings.permissions.clone();
            let hooks = settings.directories.clone();
            Arc::new(move |event| {
                let mode = permissions
                    .active_mode()
                    .unwrap_or(ClaudePermissionMode::Manual);
                hooks.notify_instruction_loaded(&cwd, mode, event);
            })
        };
        Ok(Self {
            cwd: cwd.to_owned(),
            always: always.map(<[String]>::to_vec),
            personal,
            managed_claude_md: settings.managed_plugins.claude_md().map(str::to_owned),
            permissions: settings.permissions.clone(),
            sources,
            trusted,
            disabled,
            additional_enabled: settings.additional_instructions_enabled(),
            exclusions: settings.instruction_excludes(),
            external: Arc::new(ImportApproval {
                local,
                decision: Mutex::new(decision),
                interactive,
            }),
            observer,
            auto_memory,
            profile_memory: Arc::default(),
        })
    }

    pub fn primary(&self) -> Result<String, String> {
        self.external
            .load(|external| self.primary_with_imports(external))
            .map(|loaded| self.publish(loaded))
    }

    fn primary_with_imports(
        &self,
        external: ExternalInstructions<'_>,
    ) -> Result<InstructionPrompt, String> {
        if self.disabled {
            return Ok(InstructionPrompt::default());
        }
        let managed = self.managed_claude_md.clone().unwrap_or_default();
        let mut instructions = match self.personal.as_ref().filter(|_| self.sources.user) {
            Some(config) => user_instructions(config, managed, &|path| self.permits(path))
                .map_err(|error| format!("cannot load personal instructions: {error}"))?,
            None => InstructionPrompt {
                text: managed,
                ..InstructionPrompt::default()
            },
        };
        if self.trusted && (self.sources.project || self.sources.local) {
            let permits = |path: &Path| !instructions.files.contains(path) && self.permits(path);
            let loaded = match &self.always {
                Some(always) => system_prompt_with_base_imports(
                    &self.cwd,
                    instructions.text,
                    always
                        .iter()
                        .filter(|_| self.sources.project)
                        .map(String::as_str)
                        .chain(self.sources.local.then_some("CLAUDE.local.md")),
                    &permits,
                    external,
                ),
                None => system_prompt_with_workspace_imports(
                    &self.cwd,
                    instructions.text,
                    self.sources,
                    &permits,
                    external,
                ),
            }
            .map_err(|error| format!("cannot load trusted project instructions: {error}"))?;
            instructions.text = loaded.text;
            instructions.files.extend(loaded.files);
            instructions.events.extend(loaded.events);
            instructions.documents.extend(loaded.documents);
        }
        Ok(instructions)
    }

    pub(crate) fn memory_files(&self, roots: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
        let imports = ExternalInstructions::Blocked;
        let mut paths = BTreeSet::new();
        paths.extend(self.primary_with_imports(imports)?.files);
        paths.extend(self.additional_with_imports(roots, imports)?.files);
        if let Some((path, _)) = self
            .active_memory_directory()
            .and_then(|directory| memory::read_index(&directory, |path| self.permits(path)))
        {
            paths.insert(path);
        }
        let personal = (!self.disabled && self.sources.user)
            .then(|| {
                self.personal
                    .as_ref()
                    .map(|config| config.join("CLAUDE.md"))
            })
            .flatten();
        let project = (!self.disabled && self.sources.project && self.trusted)
            .then(|| self.cwd.join("CLAUDE.md"));
        for path in personal.iter().chain(project.iter()) {
            paths.remove(path);
        }
        Ok(paths
            .into_iter()
            .chain(personal)
            .chain(project)
            .filter(|path| self.permits(path))
            .collect())
    }

    pub(crate) fn workspace(&self) -> &Path {
        &self.cwd
    }

    pub(crate) fn memory_file_scope(&self, path: &Path) -> Option<&'static str> {
        if path.starts_with(&self.cwd) {
            return Some("this project");
        }
        let personal = self.personal.as_deref()?;
        (path == personal.join("CLAUDE.md")).then_some("all projects")
    }

    pub(crate) fn auto_memory_directory(&self) -> Option<PathBuf> {
        self.memory_directory()
            .map(|directory| directory.path().to_owned())
    }

    pub(crate) fn auto_memory_enabled(&self) -> bool {
        self.active_memory_directory().is_some()
    }

    pub(crate) fn memory_configured(&self) -> bool {
        self.auto_memory.enabled()
    }

    pub(crate) fn with_profile_memory(self, directory: Option<MemoryDirectory>) -> Self {
        self.set_profile_memory(directory);
        self
    }

    pub(super) fn set_profile_memory(&self, directory: Option<MemoryDirectory>) {
        *self.profile_memory.write().expect("agent memory") = directory;
    }

    fn memory_directory(&self) -> Option<MemoryDirectory> {
        self.profile_memory
            .read()
            .expect("agent memory")
            .clone()
            .or_else(|| self.auto_memory.directory().cloned())
    }

    pub(super) fn auto_memory_prompt(&self) -> String {
        let Some(directory) = self.active_memory_directory() else {
            return String::new();
        };
        memory::prompt(&directory, |path| self.permits(path))
    }

    pub(crate) fn active_memory_directory(&self) -> Option<MemoryDirectory> {
        self.memory_configured()
            .then(|| self.memory_directory())
            .flatten()
    }

    pub(crate) fn can_toggle_auto_memory(&self, currently_enabled: bool) -> bool {
        self.memory_directory().is_some() && self.auto_memory.can_toggle(currently_enabled)
    }

    pub(crate) fn set_auto_memory_enabled(&self, enabled: bool) -> io::Result<()> {
        self.auto_memory.set_enabled(enabled)
    }

    pub fn additional(&self, roots: &[PathBuf]) -> Result<String, String> {
        self.external
            .load(|external| self.additional_with_imports(roots, external))
            .map(|loaded| self.publish(loaded))
    }

    fn additional_with_imports(
        &self,
        roots: &[PathBuf],
        external: ExternalInstructions<'_>,
    ) -> Result<InstructionPrompt, String> {
        if self.disabled || !self.additional_enabled || !self.trusted {
            return Ok(InstructionPrompt::default());
        }
        additional_directory_instruction_imports(
            roots,
            self.sources,
            &|path| self.permits(path),
            external,
        )
        .map_err(|error| format!("cannot load additional workspace instructions: {error}"))
    }

    pub fn load_conversation_instructions(
        &self,
        roots: &[PathBuf],
    ) -> Result<(InstructionPrompt, InstructionPrompt), String> {
        self.external.load(|external| {
            Ok((
                self.primary_with_imports(external)?,
                self.additional_with_imports(roots, external)?,
            ))
        })
    }

    pub(crate) fn diagnostic_instructions(
        &self,
        roots: &[PathBuf],
    ) -> Result<(InstructionPrompt, InstructionPrompt), String> {
        let approved = *self
            .external
            .decision
            .lock()
            .expect("external instruction approval");
        let external = if approved == Some(true) {
            ExternalInstructions::Approved
        } else {
            ExternalInstructions::Blocked
        };
        Ok((
            self.primary_with_imports(external)?,
            self.additional_with_imports(roots, external)?,
        ))
    }

    pub fn observe_instructions(
        &self,
        events: impl IntoIterator<Item = InstructionLoad>,
        compacted: bool,
    ) {
        for mut event in events {
            if compacted {
                event.reason = InstructionReason::Compact;
            }
            (self.observer)(event);
        }
    }

    fn publish(&self, loaded: InstructionPrompt) -> String {
        for event in loaded.events {
            (self.observer)(event);
        }
        loaded.text
    }

    pub(crate) fn permits(&self, path: &Path) -> bool {
        !self.exclusions.contains(path) && self.permissions.permits_context_file(path)
    }
}

struct ImportApproval {
    local: LocalSettings,
    decision: Mutex<Option<bool>>,
    interactive: Option<bool>,
}

impl ImportApproval {
    fn load<T>(
        &self,
        read: impl Fn(ExternalInstructions<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let decision = *self.decision.lock().expect("external instruction approval");
        if decision == Some(true) {
            return read(ExternalInstructions::Approved);
        }
        let Some(rich) = self.interactive.filter(|_| decision.is_none()) else {
            return read(ExternalInstructions::Blocked);
        };
        let paths = RefCell::new(BTreeSet::new());
        let blocked = read(ExternalInstructions::Discover(&|path| {
            paths.borrow_mut().insert(path.to_owned());
        }))?;
        let paths = paths.into_inner();
        if paths.is_empty() {
            return Ok(blocked);
        }
        let mut decision = self.decision.lock().expect("external instruction approval");
        let approved = match *decision {
            Some(value) => value,
            None => {
                let message = |error| {
                    format!("cannot save approval for external instruction imports: {error}")
                };
                let approved = match self.local.external_imports_allowed().map_err(message)? {
                    Some(approved) => approved,
                    None => {
                        let Some(choice) = confirm_external_imports(&paths, rich).map_err(|error| {
                            format!(
                                "cannot ask for approval of external instruction imports: {error}"
                            )
                        })? else {
                            return Ok(blocked);
                        };
                        self.local
                            .remember_external_imports(choice)
                            .map_err(message)?
                    }
                };
                *decision = Some(approved);
                approved
            }
        };
        drop(decision);
        if approved {
            read(ExternalInstructions::Approved)
        } else {
            Ok(blocked)
        }
    }
}

fn confirm_external_imports(paths: &BTreeSet<PathBuf>, rich: bool) -> io::Result<Option<bool>> {
    let stdin = io::stdin();
    if !stdin.is_terminal() || !io::stderr().is_terminal() {
        return Ok(None);
    }
    let mut prompt = "Allow external instruction imports for this project?\nThis choice also applies to future instruction imports in this project.".to_owned();
    for path in paths {
        prompt.push_str("\n  ");
        prompt.push_str(&tui::safe_text(&path.to_string_lossy()));
    }
    let ask = || {
        if rich
            && crossterm::terminal::size().is_ok_and(|(width, height)| {
                prompt.lines().count() + 3 <= usize::from(height)
                    && prompt
                        .lines()
                        .all(|line| line.len() <= usize::from(width.saturating_sub(2)))
            })
        {
            let choices = [
                ("Disable external imports", false),
                ("Allow external imports", false),
            ];
            return tui::select_menu_item_at(&prompt, &choices, false, 0)
                .map(|choice| Some(choice.is_some_and(|(index, _)| index == 1)));
        }
        let newline = if rich { "\r\n" } else { "\n" };
        for line in prompt.lines() {
            eprint!("{line}{newline}");
        }
        eprint!("Type yes to allow or press Enter to disable: ");
        io::stderr().flush()?;
        crate::terminal_reply(&stdin, rich)
            .map(|answer| answer.map(|answer| tui::typed_yes(&answer)))
    };
    if rich { tui::with_dialog(ask) } else { ask() }
}
