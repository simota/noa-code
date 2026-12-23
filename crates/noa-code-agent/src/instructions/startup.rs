use std::collections::HashSet;
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};

use noa_code_core::frontmatter::rule_parts;
use noa_code_core::instruction_markdown::{
    ExternalInstructions, InstructionLoad, InstructionMarkdown, InstructionMemory,
    InstructionReason, MAX_IMPORT_DEPTH,
};
use noa_code_core::instruction_rules::{is_unscoped_rule, rule_files};
use noa_code_core::read_path::{canonical_instruction_import, open_canonical_regular_file};

use super::{
    INSTRUCTION_BYTES, INSTRUCTION_FRAMING_BYTES, InstructionDocument, InstructionPrompt,
    InstructionScope, instruction_exists,
};

pub(super) struct StartupInstructions<'a> {
    root: &'a Path,
    import_root: &'a Path,
    home: Option<PathBuf>,
    scope: InstructionScope,
    permits: &'a dyn Fn(&Path) -> bool,
    external: ExternalInstructions<'a>,
    start: usize,
    prompt: String,
    remaining: usize,
    seen: HashSet<PathBuf>,
    events: Vec<InstructionLoad>,
    documents: Vec<InstructionDocument>,
}

impl<'a> StartupInstructions<'a> {
    pub(super) fn new(
        root: &'a Path,
        import_root: &'a Path,
        prompt: String,
        scope: InstructionScope,
        permits: &'a dyn Fn(&Path) -> bool,
        external: ExternalInstructions<'a>,
    ) -> Self {
        Self {
            root,
            import_root,
            home: std::env::home_dir(),
            scope,
            permits,
            external,
            start: prompt.len(),
            prompt,
            remaining: INSTRUCTION_BYTES,
            seen: HashSet::new(),
            events: Vec::new(),
            documents: Vec::new(),
        }
    }

    pub(super) fn finish(self) -> InstructionPrompt {
        InstructionPrompt {
            text: self.prompt,
            files: self.seen,
            events: self.events,
            documents: self.documents,
        }
    }

    fn memory(&self, local: bool) -> InstructionMemory {
        if self.scope == InstructionScope::User {
            InstructionMemory::User
        } else if local {
            InstructionMemory::Local
        } else {
            InstructionMemory::Project
        }
    }

    pub(super) fn guide(&mut self, name: &Path) -> io::Result<()> {
        let requested = self.root.join(name);
        if (self.permits)(&requested) && instruction_exists(self.root, name)? {
            let requestable = name.file_name().is_none_or(|name| name != "AGENTS.md");
            let local = name
                .file_name()
                .is_some_and(|name| name == "CLAUDE.local.md");
            self.append(&requested, None, 0, requestable, self.memory(local), None)?;
        }
        Ok(())
    }

    pub(super) fn rules(&mut self, directory: &Path) -> io::Result<()> {
        let files = rule_files(&self.root.join(directory), |requested, target| {
            (self.permits)(requested)
                && (self.permits)(target)
                && (!self.external_rule(requested, target)
                    || !matches!(self.external, ExternalInstructions::Blocked))
        });
        for rule in files {
            self.append(
                &rule.requested,
                Some(&rule.target),
                0,
                true,
                self.memory(false),
                None,
            )?;
        }
        Ok(())
    }

    fn external_rule(&self, requested: &Path, target: &Path) -> bool {
        self.scope != InstructionScope::User
            && target != requested
            && !target.starts_with(self.import_root)
    }

    fn name<'p>(&self, path: &'p Path) -> &'p Path {
        if self.scope == InstructionScope::Additional {
            path
        } else {
            path.strip_prefix(self.root).unwrap_or(path)
        }
    }

    fn append(
        &mut self,
        requested: &Path,
        rule_target: Option<&Path>,
        depth: usize,
        requestable: bool,
        memory: InstructionMemory,
        parent: Option<&Path>,
    ) -> io::Result<()> {
        let name = self.name(rule_target.unwrap_or(requested));
        let Some((target, text)) = self
            .read(requested, rule_target, depth, requestable)
            .map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", name.display()))
            })?
        else {
            return Ok(());
        };
        let body = if rule_target.is_some() {
            let (body, paths) = rule_parts(&text);
            if !paths.is_empty() {
                return Ok(());
            }
            body
        } else {
            &text
        };
        self.seen.insert(target.clone());
        self.remaining -= text.len();
        let markdown = InstructionMarkdown::parse(body);
        let (label, prefix, suffix) = self.scope.framing();
        let (prefix, suffix) = if depth == 0 {
            (prefix, suffix)
        } else {
            (
                "\n\n<imported_instructions file=\"",
                "\n</imported_instructions>",
            )
        };
        let name = name
            .to_string_lossy()
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('\n', "&#10;")
            .replace('\r', "&#13;");
        self.prompt.push_str(&format!("{prefix}{name}\">\n"));
        let start = self.prompt.len();
        self.prompt.push_str(&markdown.body);
        self.documents.push(InstructionDocument {
            file: target.clone(),
            body: start..self.prompt.len(),
            rule: rule_target.is_some(),
            direct_memory: (depth == 0 && rule_target.is_none() && requested == target)
                .then_some(memory),
        });
        if depth != 0 {
            self.prompt.push_str(suffix);
        }
        self.check_budget(label)?;
        if requestable || parent.is_some() {
            self.events.push(InstructionLoad {
                file: target.clone(),
                memory,
                reason: parent.map_or(InstructionReason::SessionStart, |path| {
                    InstructionReason::Include(path.to_owned())
                }),
                trigger: None,
            });
        }
        if depth < MAX_IMPORT_DEPTH {
            for import in markdown.resolve_imports(&target, self.home.as_deref()) {
                self.append(&import, None, depth + 1, requestable, memory, Some(&target))?;
            }
        }
        if depth == 0 {
            self.prompt.push_str(suffix);
        }
        self.check_budget(label)
    }

    fn check_budget(&self, label: &str) -> io::Result<()> {
        if self.prompt.len() - self.start > INSTRUCTION_BYTES + INSTRUCTION_FRAMING_BYTES {
            return Err(io::Error::other(format!(
                "{label} instructions exceed the prompt budget"
            )));
        }
        Ok(())
    }

    fn read(
        &self,
        requested: &Path,
        rule_target: Option<&Path>,
        depth: usize,
        requestable: bool,
    ) -> io::Result<Option<(PathBuf, String)>> {
        let target = match rule_target {
            Some(target) => Ok(target.to_owned()),
            None if depth == 0 => requested.canonicalize(),
            None => canonical_instruction_import(requested),
        };
        let target = match target {
            Ok(target) => target,
            Err(_) if depth != 0 => return Ok(None),
            Err(error) => return Err(error),
        };
        if !(self.permits)(requested) || !(self.permits)(&target) || self.seen.contains(&target) {
            return Ok(None);
        }
        if rule_target.is_none()
            && self.scope != InstructionScope::User
            && !target.starts_with(if depth == 0 {
                self.root
            } else {
                self.import_root
            })
        {
            if depth == 0 {
                return Err(io::Error::other(
                    "expected a regular file inside the workspace",
                ));
            }
            if !target.is_file() || !self.external.permits(&target, requestable) {
                return Ok(None);
            }
        }
        let read = || -> io::Result<Option<Vec<u8>>> {
            let mut file = open_canonical_regular_file(&target)?;
            if rule_target.is_some() {
                if !is_unscoped_rule(&mut file, INSTRUCTION_BYTES)?
                    || self.external_rule(requested, &target)
                        && !self.external.permits(&target, true)
                {
                    return Ok(None);
                }
                file.rewind()?;
            }
            let mut bytes = Vec::new();
            file.take(self.remaining as u64 + 1)
                .read_to_end(&mut bytes)?;
            Ok(Some(bytes))
        };
        let bytes = match read() {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(None),
            Err(_) if depth != 0 || rule_target.is_some() => return Ok(None),
            Err(error) => return Err(error),
        };
        if bytes.len() > self.remaining {
            let (label, _, _) = self.scope.framing();
            return Err(io::Error::other(format!(
                "{label} instructions exceed 128 KiB in total"
            )));
        }
        match String::from_utf8(bytes) {
            Ok(text) => Ok(Some((target, text))),
            Err(_) if depth != 0 => Ok(None),
            Err(_) => Err(io::Error::other("expected UTF-8")),
        }
    }
}
