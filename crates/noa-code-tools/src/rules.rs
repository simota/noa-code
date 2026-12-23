use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use noa_code_core::frontmatter::rule_parts;
use noa_code_core::instruction_markdown::{
    ExternalInstructions, InstructionAttachment, InstructionLoad, InstructionMarkdown,
    InstructionMemory, InstructionReason, MAX_IMPORT_DEPTH,
};
use noa_code_core::instruction_rules::{is_unscoped_rule, rule_files};
use noa_code_core::read_path::{canonical_instruction_import, open_canonical_regular_file};

use crate::PermissionRules;

pub struct PathInstructions {
    cwd: PathBuf,
    scopes: Vec<Scope>,
    permissions: Arc<PermissionRules>,
    guides: Option<NestedGuides>,
    exclusions: InstructionExcludes,
}

const NESTED_GUIDE_CHARS: usize = 40_000;
const NESTED_GUIDE_TRUNCATED: &str =
    "\n[Guide truncated. Use Read to see the remaining instructions.]";

#[derive(Clone, Default)]
pub struct InstructionExcludes(Option<Arc<Gitignore>>);

impl InstructionExcludes {
    pub fn new<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Self {
        let mut builder = GitignoreBuilder::new(Path::new("/"));
        for pattern in patterns {
            let _ = builder.add_line(None, pattern);
        }
        Self(builder.build().ok().map(Arc::new))
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.0
            .as_ref()
            .is_some_and(|patterns| path.is_absolute() && patterns.matched(path, false).is_ignore())
    }
}

struct NestedGuides {
    cwd: PathBuf,
    project: bool,
    local: bool,
    additional: bool,
}

struct Scope {
    base: PathBuf,
    rules: PathBuf,
    personal: bool,
}

impl PathInstructions {
    pub fn new(
        cwd: &Path,
        personal_config: Option<&Path>,
        project: bool,
        permissions: Arc<PermissionRules>,
    ) -> Self {
        let mut scopes = Vec::new();
        if let Some(config) = personal_config.and_then(|path| path.canonicalize().ok()) {
            scopes.push(Scope {
                base: cwd.to_owned(),
                rules: config.join("rules"),
                personal: true,
            });
        }
        if project {
            let root = cwd
                .ancestors()
                .find(|directory| {
                    directory.join(".git/HEAD").is_file() || directory.join(".git").is_file()
                })
                .unwrap_or(cwd);
            let bases = cwd
                .ancestors()
                .take_while(|directory| directory.starts_with(root))
                .collect::<Vec<_>>();
            scopes.extend(bases.into_iter().rev().map(Scope::project));
        }
        Self {
            cwd: cwd.to_owned(),
            scopes,
            permissions,
            guides: None,
            exclusions: InstructionExcludes::default(),
        }
    }

    pub fn with_nested_guides(
        mut self,
        cwd: &Path,
        project: bool,
        local: bool,
        additional: bool,
    ) -> Self {
        if project || local {
            self.guides = Some(NestedGuides {
                cwd: cwd.to_owned(),
                project,
                local,
                additional,
            });
        }
        self
    }

    pub fn with_exclusions(mut self, exclusions: InstructionExcludes) -> Self {
        self.exclusions = exclusions;
        self
    }

    pub fn for_file(&self, file: &Path) -> Vec<String> {
        self.for_file_with_external_imports(file, ExternalInstructions::Blocked)
    }

    pub fn for_file_with_external_imports(
        &self,
        file: &Path,
        external: ExternalInstructions<'_>,
    ) -> Vec<String> {
        self.attachments(file, external)
            .into_iter()
            .map(|instruction| instruction.text)
            .collect()
    }

    pub fn attachments(
        &self,
        file: &Path,
        external: ExternalInstructions<'_>,
    ) -> Vec<InstructionAttachment> {
        let mut seen = BTreeSet::new();
        let mut instructions = Vec::new();
        for scope in &self.scopes {
            self.append_rules(
                scope,
                file,
                (&self.cwd, false),
                &mut seen,
                &mut instructions,
                external,
            );
        }
        if let Some(guides) = &self.guides {
            self.nested_guides(guides, file, &mut seen, &mut instructions, external);
        }
        instructions
    }

    fn append_rules(
        &self,
        scope: &Scope,
        trigger: &Path,
        (root, nested): (&Path, bool),
        seen: &mut BTreeSet<PathBuf>,
        instructions: &mut Vec<InstructionAttachment>,
        external: ExternalInstructions<'_>,
    ) {
        let Ok(relative) = trigger.strip_prefix(&scope.base) else {
            return;
        };
        let external_rule = |requested: &Path, target: &Path| {
            !scope.personal && requested != target && !target.starts_with(root)
        };
        let files = rule_files(&scope.rules, |requested, target| {
            (!external_rule(requested, target)
                || nested && !matches!(external, ExternalInstructions::Blocked))
                && !self.exclusions.contains(requested)
                && !self.exclusions.contains(target)
                && self.permissions.permits_context_file(requested)
                && self.permissions.permits_context_file(target)
        });
        let home = std::env::home_dir();
        for rule in files {
            if seen.contains(&rule.target) {
                continue;
            }
            let Ok(mut file) = open_canonical_regular_file(&rule.target) else {
                continue;
            };
            let shared = external_rule(&rule.requested, &rule.target);
            if shared
                && (!is_unscoped_rule(&mut file, NESTED_GUIDE_CHARS * 4).unwrap_or(false)
                    || !external.permits(&rule.target, true)
                    || file.rewind().is_err())
            {
                continue;
            }
            let Some(text) = read_nested_guide(file) else {
                continue;
            };
            let (body, paths) = rule_parts(&text);
            let loads = if paths.is_empty() {
                nested
            } else {
                !shared && matches_path(&paths, relative)
            };
            if !loads {
                continue;
            }
            let markdown = InstructionMarkdown::parse(body);
            let memory = if scope.personal {
                InstructionMemory::User
            } else {
                InstructionMemory::Project
            };
            if let Some(text) = nested_guide(&rule.target, &markdown.body) {
                let reason = if paths.is_empty() {
                    InstructionReason::NestedTraversal
                } else {
                    InstructionReason::PathGlobMatch(paths)
                };
                instructions.push(InstructionAttachment {
                    text,
                    load: InstructionLoad {
                        file: rule.target.clone(),
                        reason,
                        memory,
                        trigger: Some(trigger.to_owned()),
                    },
                });
            }
            let pending = markdown.resolve_imports(&rule.target, home.as_deref());
            seen.insert(rule.target.clone());
            let import_root = (!scope.personal).then_some(root);
            self.append_guides(
                pending
                    .into_iter()
                    .rev()
                    .map(|path| (path, 1, InstructionReason::Include(rule.target.clone())))
                    .collect(),
                |requested, _| self.open_guide(import_root, requested, true, external),
                seen,
                instructions,
                (trigger, memory),
            );
        }
    }

    fn nested_guides(
        &self,
        guides: &NestedGuides,
        file: &Path,
        seen: &mut BTreeSet<PathBuf>,
        instructions: &mut Vec<InstructionAttachment>,
        external: ExternalInstructions<'_>,
    ) {
        let Ok(actual) = file.canonicalize() else {
            return;
        };
        let root = if actual.starts_with(&guides.cwd) {
            guides.cwd.clone()
        } else if guides.additional {
            let Some(root) = self
                .permissions
                .additional_directories()
                .into_iter()
                .filter(|root| actual.starts_with(root))
                .max_by_key(|root| root.components().count())
            else {
                return;
            };
            root
        } else {
            return;
        };
        let directory = if actual.is_dir() {
            actual.as_path()
        } else {
            actual.parent().unwrap_or(&root)
        };
        let names = ["CLAUDE.md", ".claude/CLAUDE.md"]
            .into_iter()
            .filter(|_| guides.project)
            .chain(guides.local.then_some("CLAUDE.local.md"));
        let parents = directory
            .ancestors()
            .take_while(|directory| directory.starts_with(&root) && *directory != root)
            .collect::<Vec<_>>();
        let open = |requested: &Path, depth| {
            let (file, path) = self.open_guide(Some(&root), requested, depth != 0, external)?;
            (path != actual && !names.clone().any(|name| path == root.join(name)))
                .then_some((file, path))
        };
        for parent in parents.into_iter().rev() {
            if guides.project {
                let pending = [".claude/CLAUDE.md", "CLAUDE.md"]
                    .map(|name| (parent.join(name), 0, InstructionReason::NestedTraversal));
                self.append_guides(
                    pending.into(),
                    open,
                    seen,
                    instructions,
                    (&actual, InstructionMemory::Project),
                );
                self.append_rules(
                    &Scope::project(parent),
                    &actual,
                    (&root, true),
                    seen,
                    instructions,
                    external,
                );
            }
            if guides.local {
                self.append_guides(
                    vec![(
                        parent.join("CLAUDE.local.md"),
                        0,
                        InstructionReason::NestedTraversal,
                    )],
                    open,
                    seen,
                    instructions,
                    (&actual, InstructionMemory::Local),
                );
            }
        }
    }

    fn append_guides(
        &self,
        mut pending: Vec<(PathBuf, usize, InstructionReason)>,
        open: impl Fn(&Path, usize) -> Option<(File, PathBuf)>,
        seen: &mut BTreeSet<PathBuf>,
        instructions: &mut Vec<InstructionAttachment>,
        (trigger, memory): (&Path, InstructionMemory),
    ) {
        let home = std::env::home_dir();
        while let Some((requested, depth, reason)) = pending.pop() {
            let Some((file, path)) = open(&requested, depth) else {
                continue;
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            let Some(text) = read_nested_guide(file) else {
                continue;
            };
            let markdown = InstructionMarkdown::parse(&text);
            if let Some(text) = nested_guide(&path, &markdown.body) {
                instructions.push(InstructionAttachment {
                    text,
                    load: InstructionLoad {
                        file: path.clone(),
                        reason,
                        memory,
                        trigger: Some(trigger.to_owned()),
                    },
                });
            }
            if depth < MAX_IMPORT_DEPTH {
                let imports = markdown.resolve_imports(&path, home.as_deref());
                pending.extend(
                    imports.into_iter().rev().map(|import| {
                        (import, depth + 1, InstructionReason::Include(path.clone()))
                    }),
                );
            }
        }
    }

    fn open_guide(
        &self,
        root: Option<&Path>,
        requested: &Path,
        imported: bool,
        external: ExternalInstructions<'_>,
    ) -> Option<(File, PathBuf)> {
        if self.exclusions.contains(requested) {
            return None;
        }
        let imported_target = if imported {
            Some(canonical_instruction_import(requested).ok()?)
        } else {
            None
        };
        if let Some(root) = root
            && imported_target
                .as_ref()
                .is_none_or(|target| target.starts_with(root))
        {
            let (file, entry) = self
                .permissions
                .open_workspace_entry(root, requested, &[])
                .ok()?;
            return (entry.metadata.is_file()
                && entry.actual.starts_with(root)
                && !self.exclusions.contains(&entry.actual))
            .then_some((file, entry.actual));
        }
        if !self.permissions.permits_context_file(requested) {
            return None;
        }
        let actual = imported_target?;
        if self.exclusions.contains(&actual)
            || !self.permissions.permits_context_file(&actual)
            || root.is_some() && (!actual.is_file() || !external.permits(&actual, true))
        {
            return None;
        }
        Some((open_canonical_regular_file(&actual).ok()?, actual))
    }
}

impl Scope {
    fn project(base: &Path) -> Self {
        Self {
            base: base.to_owned(),
            rules: base.join(".claude/rules"),
            personal: false,
        }
    }
}

fn path_instruction(path: &Path, body: &str) -> String {
    let label = path
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\n', "&#10;")
        .replace('\r', "&#13;");
    format!("\n\n<path_instructions file=\"{label}\">\n{body}\n</path_instructions>")
}

fn read_nested_guide(file: std::fs::File) -> Option<String> {
    let byte_limit = NESTED_GUIDE_CHARS * 4;
    let mut bytes = Vec::new();
    file.take(byte_limit as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(error) if bytes.len() > byte_limit && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    Some(text.to_owned())
}

fn nested_guide(path: &Path, text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    let available = NESTED_GUIDE_CHARS.saturating_sub(path_instruction(path, "").chars().count());
    if text.chars().nth(available).is_none() {
        return Some(path_instruction(path, text));
    }
    let prefix = available.checked_sub(NESTED_GUIDE_TRUNCATED.chars().count())?;
    let cut = text.char_indices().nth(prefix)?.0;
    Some(path_instruction(
        path,
        &format!("{}{NESTED_GUIDE_TRUNCATED}", &text[..cut]),
    ))
}

pub use noa_code_core::frontmatter::{frontmatter, scalar_field};

pub(crate) use noa_code_core::frontmatter::list_field;

fn matches_path(patterns: &[String], file: &Path) -> bool {
    let mut builder = GitignoreBuilder::new("");
    builder.allow_unclosed_class(false);
    for pattern in patterns {
        let escaped = if pattern.starts_with(['!', '#']) {
            format!("\\{pattern}")
        } else {
            pattern.clone()
        };
        let _ = builder.add_line(None, &escaped);
    }
    builder
        .build()
        .is_ok_and(|rules| rules.matched(file, false).is_ignore())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(header: &str) -> Vec<String> {
        list_field(header, "paths").unwrap_or_default()
    }

    #[test]
    fn path_rules_match_braces_classes_and_relative_anchors() {
        let names = patterns(
            "paths:\n  - 'src/**/*.{ts,tsx}'\n  - 'photos \\[2024/**'\n  - 'invalid [class/**'\n  - '/*.md'\n",
        );
        for matched in [
            "src/page.ts",
            "src/view/page.tsx",
            "photos [2024/work.png",
            "README.md",
        ] {
            assert!(matches_path(&names, Path::new(matched)), "{matched}");
        }
        for unmatched in ["lib/page.ts", "doc/README.md", "invalid [class/file"] {
            assert!(!matches_path(&names, Path::new(unmatched)), "{unmatched}");
        }
        assert_eq!(
            patterns("paths: [\"*.rs\", \"foo/**/*.toml\"] # selection"),
            ["*.rs", "foo/**/*.toml"]
        );
        assert_eq!(
            patterns("paths: 'src/**/*.{rs,toml}, docs/**'"),
            ["src/**/*.{rs,toml}", "docs/**"]
        );
        assert!(patterns("description: |\n  paths: data/**\n").is_empty());
    }

    #[test]
    fn instruction_lookup_checks_scope_and_permission_before_attaching_bodies() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let personal = root.join("personal");
        let cwd = root.join("work");
        let rules = cwd.join(".claude/rules");
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::create_dir_all(personal.join("rules")).unwrap();
        let document = |body| format!("---\npaths: '*.rs'\n---\n{body}\n");
        std::fs::write(rules.join("project.md"), document("project rule")).unwrap();
        std::fs::write(rules.join("denied.md"), document("denied body")).unwrap();
        std::fs::write(rules.join("general.md"), "unconditional body").unwrap();
        std::fs::write(
            personal.join("rules/personal.md"),
            document("personal rule"),
        )
        .unwrap();
        std::fs::write(root.join("escaped.md"), document("outside body")).unwrap();
        std::os::unix::fs::symlink(root.join("escaped.md"), rules.join("symlink.md")).unwrap();
        let mut permissions = PermissionRules::default();
        let deny = serde_json::json!({"permissions":{"deny":["Read(.claude/rules/denied.md)"]}});
        permissions
            .add_settings(&cwd, &cwd, false, deny.as_object().unwrap())
            .unwrap();
        let selection = PathInstructions::new(&cwd, Some(&personal), true, Arc::new(permissions));
        assert!(selection.for_file(&cwd.join("lib/a.toml")).is_empty());
        let attachments = selection.for_file(&cwd.join("lib/a.rs"));
        assert_eq!(attachments.len(), 2);
        assert!(attachments[0].contains("personal rule"));
        assert!(attachments[1].contains("project rule"));
        assert!(!attachments.join("").contains("paths:"));
    }

    #[test]
    fn scoped_rules_import_text_only_for_matching_paths_and_obey_source_permissions() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let cwd = root.join("work");
        let personal = root.join("personal");
        let rules = cwd.join(".claude/rules");
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::create_dir_all(personal.join("rules")).unwrap();
        for (path, body) in [
            (
                "personal/rules/check.md",
                "---\npaths: '*.rs'\n---\nPersonal rule. @../../personal-notes.md",
            ),
            ("personal-notes.md", "Personal imported notes."),
            (
                "work/.claude/rules/project.md",
                "---\npaths: '*.rs'\n---\nProject rule. @../../included.md @../../alias.md @../../denied.md @../../hidden.md @../../../outside.md @../../network.md\n<!-- Maintainer note. -->",
            ),
            (
                "work/included.md",
                "Included project notes. @.claude/rules/project.md",
            ),
            ("work/denied.md", "Denied project notes."),
            ("work/hidden.md", "Excluded project notes."),
            ("outside.md", "Outside project notes."),
        ] {
            std::fs::write(root.join(path), body).unwrap();
        }
        std::os::unix::fs::symlink("included.md", cwd.join("alias.md")).unwrap();
        std::os::unix::fs::symlink("/Network/guides/instructions.md", cwd.join("network.md"))
            .unwrap();
        let mut permissions = PermissionRules::default();
        let deny = serde_json::json!({"permissions":{"deny":["Read(./denied.md)"]}});
        permissions
            .add_settings(&cwd, &cwd, false, deny.as_object().unwrap())
            .unwrap();
        let selection = PathInstructions::new(&cwd, Some(&personal), true, Arc::new(permissions))
            .with_exclusions(InstructionExcludes::new(["**/hidden.md"]));

        assert!(selection.for_file(&cwd.join("lib/main.txt")).is_empty());
        let attached = selection.for_file(&cwd.join("lib/main.rs")).concat();
        let order = [
            "Personal rule.",
            "Personal imported notes.",
            "Project rule.",
            "Included project notes.",
        ]
        .map(|body| {
            attached
                .find(body)
                .unwrap_or_else(|| panic!("missing {body}"))
        });
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(attached.matches("Included project notes.").count(), 1);
        assert_eq!(attached.matches("Project rule.").count(), 1);
        for forbidden in [
            "Denied project notes.",
            "Excluded project notes.",
            "Outside project notes.",
            "Maintainer note.",
            "paths:",
        ] {
            assert!(!attached.contains(forbidden));
        }
        let external = std::cell::RefCell::new(Vec::new());
        let matched = cwd.join("lib/main.rs");
        let discovered = selection.for_file_with_external_imports(
            &matched,
            ExternalInstructions::Discover(&|path| {
                external.borrow_mut().push(path.to_owned());
            }),
        );
        assert_eq!(external.into_inner(), [root.join("outside.md")]);
        assert!(!discovered.concat().contains("Outside project notes."));
        let approved = selection
            .for_file_with_external_imports(&matched, ExternalInstructions::Approved)
            .concat();
        assert!(approved.contains("Outside project notes."));
        assert!(!approved.contains("Denied project notes."));
    }

    #[test]
    fn nested_guides_keep_local_sources_and_permissions_independent() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let cwd = root.join("work");
        let nested = cwd.join("nested");
        std::fs::create_dir_all(nested.join(".claude")).unwrap();
        std::fs::write(nested.join("data.txt"), "file body").unwrap();
        std::fs::write(nested.join("CLAUDE.md"), "Denied project guide.").unwrap();
        std::fs::write(nested.join("CLAUDE.local.md"), "Allowed local guide.").unwrap();
        std::fs::write(root.join("outside.md"), "Guide outside the workspace.").unwrap();
        std::os::unix::fs::symlink(root.join("outside.md"), nested.join(".claude/CLAUDE.md"))
            .unwrap();
        let mut permissions = PermissionRules::default();
        let deny = serde_json::json!({"permissions":{"deny":["Read(./nested/CLAUDE.md)"]}});
        permissions
            .add_settings(&cwd, &cwd, false, deny.as_object().unwrap())
            .unwrap();
        let expected = [path_instruction(
            &nested.join("CLAUDE.local.md"),
            "Allowed local guide.",
        )];
        let permissions = Arc::new(permissions);
        let project_and_local = PathInstructions::new(&cwd, None, true, permissions.clone())
            .with_nested_guides(&cwd, true, true, false);
        let local_only = PathInstructions::new(&cwd, None, false, permissions)
            .with_nested_guides(&cwd, false, true, false);
        assert_eq!(
            project_and_local.for_file(&nested.join("data.txt")),
            expected
        );
        assert_eq!(local_only.for_file(&nested), expected);
    }

    #[test]
    fn long_nested_guides_keep_a_bounded_unicode_prefix_and_a_read_hint() {
        let workspace = tempfile::tempdir().unwrap();
        let path = workspace.path().join("CLAUDE.md");
        std::fs::write(&path, "📘".repeat(NESTED_GUIDE_CHARS + 1)).unwrap();
        let contents = read_nested_guide(std::fs::File::open(&path).unwrap()).unwrap();
        let guide = nested_guide(&path, &contents).unwrap();
        assert_eq!(guide.chars().count(), NESTED_GUIDE_CHARS);
        assert!(guide.contains(NESTED_GUIDE_TRUNCATED));
        assert!(!guide.contains('\u{fffd}'));
    }

    #[test]
    fn subdirectory_rules_load_on_access_and_resolve_paths_from_their_directory() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let app = root.join("app");
        std::fs::create_dir_all(app.join(".claude/rules")).unwrap();
        std::fs::create_dir_all(root.join(".claude/rules")).unwrap();
        std::fs::write(root.join(".claude/rules/startup.md"), "Eager rule.").unwrap();
        std::fs::write(
            app.join(".claude/rules/general.md"),
            "Nested rule. @../../include.md",
        )
        .unwrap();
        std::fs::write(
            app.join(".claude/rules/source.md"),
            "---\npaths: '/code.rs'\n---\nMatching rule.",
        )
        .unwrap();
        std::fs::write(app.join("include.md"), "Nested import.").unwrap();
        for path in ["app/code.rs", "app/doc.txt", "other.rs"] {
            std::fs::write(root.join(path), "Fixture.").unwrap();
        }
        let lookup = PathInstructions::new(&root, None, true, Arc::new(PermissionRules::default()))
            .with_nested_guides(&root, true, true, false);
        assert!(lookup.for_file(&root.join("other.rs")).is_empty());
        let docs = lookup.for_file(&app.join("doc.txt")).concat();
        assert!(docs.contains("Nested rule."));
        assert!(docs.contains("Nested import."));
        assert!(!docs.contains("Eager rule."));
        assert!(!docs.contains("Matching rule."));
        assert!(
            lookup
                .for_file(&app.join("code.rs"))
                .concat()
                .contains("Matching rule.")
        );
    }

    #[test]
    fn registered_external_workspace_guides_require_the_additional_memory_setting() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let cwd = root.join("work");
        let extra = root.join("extra");
        let nested = extra.join("lib");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(extra.join("CLAUDE.md"), "Additional root guide.").unwrap();
        std::fs::write(nested.join("CLAUDE.md"), "Library guide.").unwrap();
        let file = nested.join("data.txt");
        std::fs::write(&file, "file body").unwrap();
        let rules = Arc::new(PermissionRules::default());
        rules.add_directory(&cwd, &extra).unwrap();
        let selection = |enabled| {
            PathInstructions::new(&cwd, None, true, rules.clone())
                .with_nested_guides(&cwd, true, false, enabled)
        };
        assert!(selection(false).for_file(&file).is_empty());
        assert_eq!(
            selection(true).for_file(&file),
            [path_instruction(
                &nested.join("CLAUDE.md"),
                "Library guide."
            )]
        );
    }
}
