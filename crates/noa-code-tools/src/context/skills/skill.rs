use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::context::{
    ForkedSkill, SkillContent, SkillHooks, SkillOrigin, checked_context_file,
    plugins::expand_plugin_markdown, read_context, valid_name,
};
use crate::permissions::SkillGrantSource;
use crate::rules::{list_field, scalar_field};
use crate::{PermissionRules, SkillPermissions};

use super::expansion::{expand, expand_directories};
use super::frontmatter::{boolean, document, value};
use super::{Skill, SkillKind, SkillShell};

impl Skill {
    pub(in crate::context) fn source(&self) -> &SkillOrigin {
        &self.origin
    }

    pub(super) fn discover(
        root: &Path,
        path: PathBuf,
        kind: SkillKind,
        rules: &Arc<PermissionRules>,
    ) -> Option<(Self, Option<String>)> {
        let resolved = checked_context_file(root, &path, rules)?;
        let text = read_context(&resolved).ok()?;
        Some(Self::from_document(
            root,
            SkillOrigin::File(path),
            &text,
            kind,
            rules,
        ))
    }

    pub(super) fn from_document(
        root: &Path,
        origin: SkillOrigin,
        text: &str,
        kind: SkillKind,
        rules: &Arc<PermissionRules>,
    ) -> (Self, Option<String>) {
        let (header, _) = document(text);
        let field = |key| value(header, key);
        let name = field("name")
            .filter(|name| valid_name(name))
            .map(str::to_owned);
        let raw_description = field("description").unwrap_or_default();
        let when_to_use = field("when_to_use").or_else(|| field("when-to-use"));
        let model_description = match (raw_description.trim(), when_to_use.map(str::trim)) {
            ("", Some(when)) if !when.is_empty() => when.to_owned(),
            (desc, Some(when)) if !when.is_empty() => format!("{desc} {when}"),
            (desc, _) => desc.to_owned(),
        };
        (
            Self {
                root: root.to_owned(),
                origin,
                inline: None,
                snapshot: None,
                description: raw_description.chars().take(160).collect(),
                model_description,
                argument_hint: scalar_field(header, "argument-hint"),
                model: None,
                user_invocable: kind == SkillKind::Legacy
                    || boolean(header, "user-invocable") != Some(false),
                model_invocable: kind == SkillKind::Legacy
                    || boolean(header, "disable-model-invocation") != Some(true),
                declares_hooks: kind != SkillKind::Legacy
                    && noa_code_core::frontmatter::has_field(header, "hooks"),
                listed: true,
                policy: false,
                kind,
                plugin: None,
                plugin_id: None,
                grant_source: SkillGrantSource::Standard,
                rules: rules.clone(),
            },
            name,
        )
    }

    fn path(&self) -> io::Result<PathBuf> {
        let source = self.origin.path();
        let path = crate::context::contained_file(&self.root, source)
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "inaccessible skill file"))?;
        if !self.rules.permits_context_file(source) || !self.rules.permits_context_file(&path) {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "denied by Claude Code settings",
            ));
        }
        Ok(path)
    }

    pub fn read(&self, for_model: bool) -> io::Result<String> {
        let text = if let Some((resolved, text)) = &self.snapshot {
            if !self.rules.permits_context_file(self.origin.path())
                || !self.rules.permits_context_file(resolved)
            {
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    "denied by Claude Code settings",
                ));
            }
            text.to_string()
        } else {
            let path = self.path()?;
            match &self.inline {
                Some(body) => body.to_string(),
                None => read_context(&path)?,
            }
        };
        let (header, _) = document(&text);
        if self.kind != SkillKind::Legacy
            && (if for_model {
                !self.model_invocable || boolean(header, "disable-model-invocation") == Some(true)
            } else {
                !self.user_invocable || boolean(header, "user-invocable") == Some(false)
            })
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "skill invocation is disabled",
            ));
        }
        Ok(text)
    }

    pub fn model_description(&self) -> Option<&str> {
        (self.kind != SkillKind::Legacy && !self.model_description.is_empty())
            .then_some(&self.model_description)
    }

    pub fn is_policy(&self) -> bool {
        self.policy
    }

    pub fn preload(&self, project: &Path) -> io::Result<String> {
        let text = self.read(true)?;
        if let Some(options) = &self.plugin {
            Ok(expand_plugin_markdown(&text, &self.root, project, options))
        } else {
            Ok(text)
        }
    }

    pub fn is_plugin(&self) -> bool {
        self.plugin.is_some()
    }

    pub(in crate::context) fn forks(&self, text: &str) -> bool {
        self.kind != SkillKind::Legacy
            && scalar_field(document(text).0, "context").as_deref() == Some("fork")
    }

    pub fn prepare(
        &self,
        source: (&str, &'static str),
        arguments: Option<&str>,
        for_model: bool,
        project_root: &Path,
    ) -> io::Result<SkillContent> {
        self.prepare_document(source, arguments, project_root, self.read(for_model)?)
    }

    pub(in crate::context) fn prepare_document(
        &self,
        (name, source_label): (&str, &'static str),
        arguments: Option<&str>,
        project_root: &Path,
        text: String,
    ) -> io::Result<SkillContent> {
        let (header, body) = document(&text);
        let effort = scalar_field(header, "effort");
        let model = self
            .model
            .clone()
            .or_else(|| scalar_field(header, "model"))
            .filter(|model| !model.is_empty());
        let fork = self.forks(&text);
        let fork_agent = fork
            .then(|| scalar_field(header, "agent"))
            .flatten()
            .filter(|name| !name.is_empty());
        let explicit_fork_agent = fork_agent.is_some();
        let retain_header = !fork && arguments.is_none();
        let header_bytes = text.len() - body.len();
        let project_root = if self.kind == SkillKind::Legacy {
            &self.root
        } else {
            project_root
        };
        let skill_directory = match &self.origin {
            SkillOrigin::File(path) => path.parent().expect("skill directory"),
            SkillOrigin::Manifest { .. } => &self.root,
        };
        let disallowed = list_field(header, "disallowed-tools").unwrap_or_default();
        let permissions = self.skill_permissions(
            (name, source_label),
            header,
            project_root,
            skill_directory,
            &disallowed,
        )?;
        let (mut body, mut commands) = expand(
            body,
            arguments.unwrap_or_default(),
            project_root,
            skill_directory,
            self.plugin
                .as_deref()
                .map(|options| (self.root.as_path(), options)),
        );
        if retain_header {
            if commands.is_empty() && self.plugin.is_none() {
                return Ok(SkillContent::Inline {
                    body: text,
                    permissions,
                    effort,
                    model,
                });
            }
            body.insert_str(0, &text[..header_bytes]);
            for (range, _) in &mut commands {
                range.start += header_bytes;
                range.end += header_bytes;
            }
        }
        let template = if fork {
            SkillContent::Fork(ForkedSkill {
                origin: self.origin.clone(),
                name: name.into(),
                body,
                agent: fork_agent.unwrap_or_else(|| "general-purpose".into()),
                background: boolean(header, "background").unwrap_or(true),
                model,
                effort,
                disallowed_tools: disallowed,
                permissions,
            })
        } else {
            SkillContent::Inline {
                body,
                permissions,
                effort,
                model,
            }
        };
        Ok(if commands.is_empty() {
            template
        } else {
            SkillContent::Shell(Box::new(SkillShell {
                template,
                commands,
                name: name.to_owned(),
                explicit_fork_agent,
            }))
        })
    }

    fn skill_permissions(
        &self,
        (name, source_label): (&str, &'static str),
        header: &str,
        project_root: &Path,
        skill_directory: &Path,
        disallowed: &[String],
    ) -> io::Result<SkillPermissions> {
        if self.kind == SkillKind::Legacy {
            return Ok(SkillPermissions::default());
        }
        let mut allowed = list_field(header, "allowed-tools").unwrap_or_default();
        for rule in &mut allowed {
            let (tool, pattern) = crate::permissions::rule_parts(rule);
            if tool.eq_ignore_ascii_case("Bash") && pattern.is_some() {
                *rule = expand_directories(
                    rule,
                    project_root,
                    skill_directory,
                    self.plugin.as_ref().map(|_| self.root.as_path()),
                );
            }
        }
        let permissions = SkillPermissions::new(
            (name, source_label),
            project_root,
            allowed,
            disallowed.to_vec(),
            self.grant_source.clone(),
            !self.is_plugin() && noa_code_core::frontmatter::has_field(header, "hooks"),
        )
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
        Ok(permissions.with_hooks(
            noa_code_core::frontmatter::structured_map_field(header, "hooks")
                .filter(|definitions| !definitions.is_empty())
                .map(|definitions| SkillHooks {
                    name: name.to_owned(),
                    origin: self.origin.clone(),
                    source: source_label,
                    root: self.root.clone(),
                    plugin_id: self.plugin_id.clone(),
                    plugin_options: self.plugin.clone(),
                    definitions,
                }),
        ))
    }
}
