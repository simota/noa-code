use super::{InvokedSkill, SKILL_MARKER, SkillShellFailure, Task};
use crate::settings::DirectorySettings;
use crate::tui::commands::skill_command;
use noa_code_tools::{ContextFiles, ForkedSkill, SkillContent};
use std::io;

impl Task {
    pub(crate) fn has_expanded_skill(&self) -> bool {
        !self.skills.is_empty() || self.forked_skill.is_some()
    }

    pub(crate) fn discard_skill_expansions(&mut self) {
        self.skills.clear();
        self.forked_skill = None;
    }

    pub(crate) fn may_stack_skills(&self) -> bool {
        self.terminal_input
            && skill_command(&self.text)
                .and_then(|(_, arguments)| skill_command(arguments))
                .is_some()
    }

    pub(crate) fn stacked_skill_invocations(&self) -> impl Iterator<Item = (&str, &str)> {
        self.skills
            .iter()
            .filter(|_| self.skills.len() > 1)
            .map(|skill| (skill.name.as_str(), skill.arguments.as_str()))
    }

    pub(crate) fn skip_stacked_skills(&mut self, indices: &[usize]) {
        let mut index = 0;
        self.skills.retain(|_| {
            let keep = !indices.contains(&index);
            index += 1;
            keep
        });
    }

    pub(crate) fn apply_project_skill(&mut self, skills: &ContextFiles) -> io::Result<()> {
        if !self.skills.is_empty()
            || self.forked_skill.is_some()
            || self
                .builtin_prompt_command()
                .is_some_and(|(name, _)| matches!(name, "doctor" | "debug"))
        {
            return Ok(());
        }
        if let Some(command) = self.bound_command {
            if command == crate::print_input::BoundCommand::Skill {
                let name = self.text.strip_prefix('/').expect("bound skill name");
                let content = skills.prepare_user_skill(name)?.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("Skill /{name} is unavailable."),
                    )
                })?;
                Self::attach_skill(&mut self.skills, &mut self.forked_skill, name, "", content);
            }
            return Ok(());
        }
        if let Some((name, arguments)) = skill_command(&self.text) {
            if self.terminal_input {
                let candidates =
                    std::iter::successors(Some((name, arguments)), |(_, rest)| skill_command(rest));
                let prepared = skills.prepare_skill_stack(candidates)?;
                for (name, arguments, content) in prepared {
                    Self::attach_skill(
                        &mut self.skills,
                        &mut self.forked_skill,
                        name,
                        arguments,
                        content,
                    );
                }
            } else {
                let content = if self.scheduled.is_some() {
                    skills.prepare_scheduled_skill(name, arguments)?
                } else {
                    skills.prepare_skill(name, Some(arguments))?
                };
                if let Some(content) = content {
                    Self::attach_skill(
                        &mut self.skills,
                        &mut self.forked_skill,
                        name,
                        arguments,
                        content,
                    );
                }
            }
        }
        if self.skills.is_empty()
            && self.forked_skill.is_none()
            && let Some(name) = self.selected_skill.take()
        {
            let skill = skills
                .prepare_skill(&name, None)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown skill"))?;
            Self::attach_skill(&mut self.skills, &mut self.forked_skill, &name, "", skill);
        }
        Ok(())
    }

    pub(crate) async fn render_skill_shell(
        &mut self,
        bash: Option<&noa_code_tools::Bash>,
        settings: (&DirectorySettings, &ContextFiles),
        cx: &noa_code_core::ToolContext,
        guard: Option<&dyn noa_code_tools::SkillShellGuard>,
    ) -> Result<(), SkillShellFailure> {
        let (directories, files) = settings;
        if let Some(skill) = &mut self.forked_skill {
            files.note_ignored_skill_tools(&skill.permissions);
            skill
                .expand_effort()
                .await
                .map_err(|error| SkillShellFailure {
                    name: skill.name.clone(),
                    arguments: skill_command(&self.text)
                        .map_or("", |(_, args)| args)
                        .to_owned(),
                    report: error.to_string(),
                })?;
        }
        for InvokedSkill {
            name,
            arguments,
            mut content,
        } in std::mem::take(&mut self.skills)
        {
            let failure = |error: io::Error| SkillShellFailure {
                name: name.clone(),
                arguments: arguments.clone(),
                report: error.to_string(),
            };
            content.expand_effort().await.map_err(failure)?;
            let content = match content {
                SkillContent::Shell(shell) => {
                    files.note_ignored_skill_tools(shell.permissions());
                    let source = files.user_skill_source(&name).unwrap_or("projectSettings");
                    let invoked_by = if self.scheduled.is_some() {
                        "claude"
                    } else {
                        "user"
                    };
                    shell
                        .render(
                            bash,
                            directories.skill_shell_disabled(),
                            cx,
                            guard,
                            (source, invoked_by),
                        )
                        .await
                        .map_err(failure)?
                }
                SkillContent::Inline {
                    ref permissions, ..
                } => {
                    files.note_ignored_skill_tools(permissions);
                    content
                }
                SkillContent::Fork(_) => unreachable!("forked skill is stored separately"),
            };
            match content {
                SkillContent::Fork(skill) => self.forked_skill = Some(Box::new(skill)),
                _ => self.skills.push(InvokedSkill {
                    name,
                    arguments,
                    content,
                }),
            }
        }
        Ok(())
    }

    fn attach_skill(
        skills: &mut Vec<InvokedSkill>,
        forked: &mut Option<Box<ForkedSkill>>,
        name: &str,
        arguments: &str,
        content: SkillContent,
    ) {
        match content {
            SkillContent::Fork(skill) => *forked = Some(Box::new(skill)),
            _ => skills.push(InvokedSkill {
                name: name.to_owned(),
                arguments: arguments.to_owned(),
                content,
            }),
        }
    }

    pub(crate) fn skill_permissions(
        &self,
    ) -> impl Iterator<Item = noa_code_tools::SkillPermissions> + '_ {
        self.skills.iter().filter_map(|skill| match &skill.content {
            SkillContent::Inline { permissions, .. } => Some(permissions.clone()),
            _ => None,
        })
    }

    pub(crate) fn invoked_skill_names(&self) -> impl Iterator<Item = &str> {
        self.skills
            .iter()
            .map(|skill| skill.name.as_str())
            .chain(self.forked_skill.iter().map(|skill| skill.name.as_str()))
    }

    pub(crate) fn skill_models(&self) -> impl Iterator<Item = &str> {
        self.skills
            .iter()
            .rev()
            .filter(|_| self.scheduled.is_none())
            .filter_map(|skill| skill.content.inline_model())
    }

    pub(crate) fn skill_effort(&self) -> Option<&str> {
        self.skills
            .iter()
            .rev()
            .find_map(|skill| match &skill.content {
                SkillContent::Inline {
                    effort: Some(effort),
                    ..
                } if crate::settings::EFFORTS.contains(&effort.as_str()) => Some(effort.as_str()),
                _ => None,
            })
    }

    pub(crate) fn invoked_skill_bodies(&self) -> Vec<noa_code_core::InvokedSkillBody> {
        self.skills
            .iter()
            .filter_map(|skill| match &skill.content {
                SkillContent::Inline { body, .. } => {
                    Some(noa_code_core::InvokedSkillBody::new(&skill.name, body))
                }
                _ => None,
            })
            .collect()
    }
}

pub(super) fn skill_attachment(name: &str, body: &str) -> String {
    format!("{SKILL_MARKER}{name}\">\n{body}\n</selected_skill>")
}
