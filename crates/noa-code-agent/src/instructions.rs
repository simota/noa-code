use std::collections::HashSet;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use noa_code_core::instruction_markdown::{
    ExternalInstructions, InstructionLoad, InstructionMemory, PROJECT_INSTRUCTION_PREFIX,
    PROJECT_INSTRUCTION_SUFFIX, USER_INSTRUCTION_PREFIX, USER_INSTRUCTION_SUFFIX,
};

use crate::HARNESS_PROMPT;

mod startup;
use startup::StartupInstructions;

pub const INSTRUCTION_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
pub(crate) const INSTRUCTION_BYTES: usize = 128 * 1024;
const INSTRUCTION_FRAMING_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstructionSources {
    pub user: bool,
    pub project: bool,
    pub local: bool,
}

impl InstructionSources {
    pub const ALL: Self = Self {
        user: true,
        project: true,
        local: true,
    };

    pub fn saved(system: &str) -> Self {
        let mut sources = Self {
            user: system.contains(USER_INSTRUCTION_PREFIX),
            ..Self::default()
        };
        for block in system.split("\n<project_instructions file=").skip(1) {
            let file = block
                .strip_prefix('"')
                .and_then(|block| block.split_once("\">\n"))
                .map(|(file, _)| file);
            if file
                .is_some_and(|file| file == "CLAUDE.local.md" || file.ends_with("/CLAUDE.local.md"))
            {
                sources.local = true;
            } else {
                sources.project = true;
            }
        }
        sources
    }

    pub fn includes(self, other: Self) -> bool {
        (!other.user || self.user)
            && (!other.project || self.project)
            && (!other.local || self.local)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstructionScope {
    User,
    Project,
    Additional,
}

impl InstructionScope {
    fn framing(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::User => ("user", USER_INSTRUCTION_PREFIX, USER_INSTRUCTION_SUFFIX),
            Self::Project => (
                "project",
                PROJECT_INSTRUCTION_PREFIX,
                PROJECT_INSTRUCTION_SUFFIX,
            ),
            Self::Additional => (
                "additional workspace",
                PROJECT_INSTRUCTION_PREFIX,
                PROJECT_INSTRUCTION_SUFFIX,
            ),
        }
    }
}

pub fn validate_saved_instructions(system: &str) -> io::Result<()> {
    for scope in [InstructionScope::User, InstructionScope::Project] {
        let (label, prefix, suffix) = scope.framing();
        let Some((_, blocks)) = system.split_once(prefix) else {
            continue;
        };
        let (blocks, _) = blocks.rsplit_once(suffix).ok_or_else(|| {
            io::Error::other(format!(
                "incomplete saved {label} instructions; use --handoff"
            ))
        })?;
        let size = prefix.len() + blocks.len() + suffix.len();
        if size > INSTRUCTION_BYTES + INSTRUCTION_FRAMING_BYTES {
            return Err(io::Error::other(format!(
                "saved {label} instructions exceed the prompt budget; use --handoff to load the current guides"
            )));
        }
    }
    Ok(())
}

pub fn system_prompt_with_user(config_dir: &Path, prompt: String) -> io::Result<String> {
    system_prompt_with_user_filter(config_dir, prompt, &|_| true)
}

pub fn system_prompt_with_user_filter(
    config_dir: &Path,
    prompt: String,
    permits: &dyn Fn(&Path) -> bool,
) -> io::Result<String> {
    user_instructions(config_dir, prompt, permits).map(|loaded| loaded.text)
}

#[derive(Default)]
pub struct InstructionPrompt {
    pub text: String,
    pub files: HashSet<PathBuf>,
    pub events: Vec<InstructionLoad>,
    pub documents: Vec<InstructionDocument>,
}

pub struct InstructionDocument {
    pub file: PathBuf,
    pub body: Range<usize>,
    pub rule: bool,
    pub direct_memory: Option<InstructionMemory>,
}

pub fn user_instructions(
    config_dir: &Path,
    prompt: String,
    permits: &dyn Fn(&Path) -> bool,
) -> io::Result<InstructionPrompt> {
    let config_dir = std::path::absolute(config_dir)?;
    let mut instructions = StartupInstructions::new(
        &config_dir,
        &config_dir,
        prompt,
        InstructionScope::User,
        permits,
        ExternalInstructions::Blocked,
    );
    instructions.guide(Path::new("CLAUDE.md"))?;
    instructions.rules(Path::new("rules"))?;
    Ok(instructions.finish())
}

pub fn system_prompt_with<'a>(
    cwd: &Path,
    files: impl IntoIterator<Item = &'a str>,
) -> io::Result<String> {
    system_prompt_with_base(cwd, HARNESS_PROMPT.to_owned(), files)
}

pub fn system_prompt_with_base<'a>(
    cwd: &Path,
    prompt: String,
    files: impl IntoIterator<Item = &'a str>,
) -> io::Result<String> {
    system_prompt_with_base_filter(cwd, prompt, files, &|_| true)
}

pub fn system_prompt_with_base_filter<'a>(
    cwd: &Path,
    prompt: String,
    files: impl IntoIterator<Item = &'a str>,
    permits: &dyn Fn(&Path) -> bool,
) -> io::Result<String> {
    system_prompt_with_base_imports(cwd, prompt, files, permits, ExternalInstructions::Blocked)
        .map(|loaded| loaded.text)
}

pub fn system_prompt_with_base_imports<'a>(
    cwd: &Path,
    prompt: String,
    files: impl IntoIterator<Item = &'a str>,
    permits: &dyn Fn(&Path) -> bool,
    external: ExternalInstructions<'_>,
) -> io::Result<InstructionPrompt> {
    let cwd = cwd.canonicalize()?;
    let mut instructions = StartupInstructions::new(
        &cwd,
        &cwd,
        prompt,
        InstructionScope::Project,
        permits,
        external,
    );
    for name in files {
        instructions.guide(Path::new(name))?;
    }
    Ok(instructions.finish())
}

pub fn system_prompt_with_workspace(cwd: &Path, prompt: String) -> io::Result<String> {
    system_prompt_with_workspace_sources(cwd, prompt, InstructionSources::ALL)
}

pub fn system_prompt_with_workspace_sources(
    cwd: &Path,
    prompt: String,
    sources: InstructionSources,
) -> io::Result<String> {
    system_prompt_with_workspace_filter(cwd, prompt, sources, &|_| true)
}

pub fn system_prompt_with_workspace_filter(
    cwd: &Path,
    prompt: String,
    sources: InstructionSources,
    permits: &dyn Fn(&Path) -> bool,
) -> io::Result<String> {
    system_prompt_with_workspace_imports(
        cwd,
        prompt,
        sources,
        permits,
        ExternalInstructions::Blocked,
    )
    .map(|loaded| loaded.text)
}

pub fn system_prompt_with_workspace_imports(
    cwd: &Path,
    prompt: String,
    sources: InstructionSources,
    permits: &dyn Fn(&Path) -> bool,
    external: ExternalInstructions<'_>,
) -> io::Result<InstructionPrompt> {
    let cwd = cwd.canonicalize()?;
    let automount = noa_code_core::env::automount_roots();
    let root = cwd
        .ancestors()
        .find(|directory| {
            !noa_code_core::env::is_automount_root(directory, &cwd, &automount)
                && directory.join(".git").exists()
        })
        .unwrap_or(&cwd);
    let directories = cwd
        .ancestors()
        .take_while(|directory| directory.starts_with(root))
        .filter(|directory| !noa_code_core::env::is_automount_root(directory, &cwd, &automount))
        .filter_map(|directory| directory.strip_prefix(root).ok())
        .collect::<Vec<_>>();
    const GUIDES: [&str; 2] = ["CLAUDE.md", ".claude/CLAUDE.md"];
    const LOCAL: &str = "CLAUDE.local.md";
    let mut names = GUIDES;
    if sources.project {
        let mut has_claude = false;
        for directory in &directories {
            for name in GUIDES.into_iter().chain([LOCAL]) {
                has_claude |= instruction_exists(root, &directory.join(name))?;
            }
        }
        if !has_claude {
            names = ["AGENTS.md", ".claude/AGENTS.md"];
        }
    }
    let mut instructions = StartupInstructions::new(
        root,
        &cwd,
        prompt,
        InstructionScope::Project,
        permits,
        external,
    );
    for directory in directories.into_iter().rev() {
        if sources.project {
            for name in names {
                instructions.guide(&directory.join(name))?;
            }
            instructions.rules(&directory.join(".claude/rules"))?;
        }
        if sources.local {
            instructions.guide(&directory.join(LOCAL))?;
        }
    }
    Ok(instructions.finish())
}

pub fn additional_directory_instructions(
    directories: &[PathBuf],
    sources: InstructionSources,
    permits: &dyn Fn(&Path) -> bool,
) -> io::Result<String> {
    additional_directory_instruction_imports(
        directories,
        sources,
        permits,
        ExternalInstructions::Blocked,
    )
    .map(|loaded| loaded.text)
}

pub fn additional_directory_instruction_imports(
    directories: &[PathBuf],
    sources: InstructionSources,
    permits: &dyn Fn(&Path) -> bool,
    external: ExternalInstructions<'_>,
) -> io::Result<InstructionPrompt> {
    let mut instructions = InstructionPrompt::default();
    for root in directories {
        if !root.canonicalize().is_ok_and(|path| path == *root) {
            continue;
        }
        let mut loader = StartupInstructions::new(
            root,
            root,
            instructions.text,
            InstructionScope::Additional,
            permits,
            external,
        );
        if sources.project {
            loader.guide(Path::new("CLAUDE.md"))?;
            loader.guide(Path::new(".claude/CLAUDE.md"))?;
            loader.rules(Path::new(".claude/rules"))?;
        }
        if sources.local {
            loader.guide(Path::new("CLAUDE.local.md"))?;
        }
        let loaded = loader.finish();
        instructions.text = loaded.text;
        instructions.events.extend(loaded.events);
        instructions.files.extend(loaded.files);
        instructions.documents.extend(loaded.documents);
        if instructions.text.len() > INSTRUCTION_BYTES + INSTRUCTION_FRAMING_BYTES {
            return Err(io::Error::other(
                "additional workspace instructions exceed the prompt budget",
            ));
        }
    }
    Ok(instructions)
}

fn instruction_exists(root: &Path, name: &Path) -> io::Result<bool> {
    match root.join(name).symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("{}: {error}", name.display()),
        )),
    }
}
