use std::io;

use crate::{SkillPermissions, permissions::Access};

use super::{ContextFiles, SkillContent};

impl ContextFiles {
    pub fn load_skill(&self, name: &str) -> std::io::Result<String> {
        let skill = self.skill(name)?;
        skill
            .prepare(
                (name, self.skill_source(&skill)),
                None,
                false,
                &self.project_root,
            )?
            .inline()
    }

    pub fn render_skill(&self, name: &str, arguments: &str) -> std::io::Result<Option<String>> {
        self.prepare_skill(name, Some(arguments))?
            .map(SkillContent::inline)
            .transpose()
    }

    pub fn prepare_skill(
        &self,
        name: &str,
        arguments: Option<&str>,
    ) -> io::Result<Option<SkillContent>> {
        self.prepare_skill_invocation(name, arguments, false)
    }

    pub fn prepare_user_skill(&self, name: &str) -> io::Result<Option<SkillContent>> {
        self.prepare_skill_invocation(name, Some(""), true)
    }

    fn prepare_skill_invocation(
        &self,
        name: &str,
        arguments: Option<&str>,
        user_invocable_only: bool,
    ) -> io::Result<Option<SkillContent>> {
        if !self.rules.permits_tool("Skill") {
            return Ok(None);
        }
        let skill = self
            .catalog
            .read()
            .expect("skill catalog")
            .entries
            .get(name)
            .filter(|skill| !user_invocable_only || skill.user_invocable)
            .cloned();
        skill
            .map(|skill| {
                skill.prepare(
                    (name, self.skill_source(&skill)),
                    arguments,
                    false,
                    &self.project_root,
                )
            })
            .transpose()
    }

    pub fn prepare_skill_stack<'a>(
        &self,
        candidates: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> io::Result<Vec<(&'a str, &'a str, SkillContent)>> {
        if !self.rules.permits_tool("Skill") {
            return Ok(Vec::new());
        }
        let candidates = {
            let catalog = self.catalog.read().expect("skill catalog");
            candidates
                .take(6)
                .map_while(|(name, remaining)| {
                    let skill = catalog.entries.get(name)?.clone();
                    Some((name, remaining, skill))
                })
                .collect::<Vec<_>>()
        };
        let mut selected = Vec::new();
        let mut shared_arguments = "";
        for (name, remaining, skill) in candidates {
            let first = selected.is_empty();
            let text = match skill.read(false) {
                Err(error)
                    if !first
                        && matches!(
                            error.kind(),
                            io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                        ) =>
                {
                    break;
                }
                result => result?,
            };
            let forks = skill.forks(&text);
            if forks && !first {
                break;
            }
            selected.push((name, skill, text));
            shared_arguments = remaining;
            if forks {
                break;
            }
        }
        selected
            .into_iter()
            .map(|(name, skill, text)| {
                let content = skill.prepare_document(
                    (name, self.skill_source(&skill)),
                    Some(shared_arguments),
                    &self.project_root,
                    text,
                )?;
                Ok((name, shared_arguments, content))
            })
            .collect()
    }

    pub fn prepare_scheduled_skill(
        &self,
        name: &str,
        arguments: &str,
    ) -> io::Result<Option<SkillContent>> {
        let skill = self
            .model_skill(name, Some(arguments), false)
            .ok()
            .filter(|(_, access)| *access == Access::Allow);
        match skill.map(|(skill, _)| {
            skill.prepare(
                (name, self.skill_source(&skill)),
                Some(arguments),
                true,
                &self.project_root,
            )
        }) {
            Some(Err(error)) if error.kind() == io::ErrorKind::PermissionDenied => Ok(None),
            prepared => prepared.transpose(),
        }
    }

    pub fn note_ignored_skill_tools(&self, permissions: &SkillPermissions) {
        self.rules.note_ignored_skill_tools(permissions);
    }

    pub fn ignored_skill_tools(&self) -> Vec<crate::IgnoredSkillTools> {
        self.rules.ignored_skill_tools()
    }
}
