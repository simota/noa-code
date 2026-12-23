use std::sync::Arc;

use super::ContextFiles;
use super::skills;

impl ContextFiles {
    pub fn summary(&self) -> String {
        let mut summary = if self.skills_dir.is_some()
            || self.personal_config.is_some()
            || !self
                .catalog
                .read()
                .expect("skill catalog")
                .plugins
                .is_empty()
        {
            String::from(
                "Load optional repository guides and skill instructions with project_context by name.",
            )
        } else {
            String::from("Load optional repository guides with project_context by name.")
        };
        for name in self.files.keys() {
            summary.push_str(&format!("\n- {name}"));
        }
        self.list_model_skills(&mut summary, "skill:");
        summary
    }

    pub fn without_skills(mut self) -> Self {
        self.skills_dir = None;
        self.personal_config = None;
        self.catalog = Arc::default();
        self
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && !self
                .catalog
                .read()
                .expect("skill catalog")
                .entries
                .values()
                .any(|skill| skill.model_invocable)
    }

    pub fn skills(&self) -> impl Iterator<Item = (String, String)> {
        let allowed = self.rules.permits_tool("Skill");
        self.catalog
            .read()
            .expect("skill catalog")
            .entries
            .iter()
            .filter(|(_, skill)| allowed && skill.user_invocable && skill.listed)
            .map(|(name, skill)| (name.clone(), skill.description.clone()))
            .collect::<Vec<_>>()
            .into_iter()
    }

    pub fn skill_argument_hint(&self, name: &str) -> Option<String> {
        if !self.rules.permits_tool("Skill") {
            return None;
        }
        self.catalog
            .read()
            .expect("skill catalog")
            .entries
            .get(name)
            .filter(|skill| skill.user_invocable)?
            .argument_hint
            .clone()
    }

    pub fn user_skill(&self, name: &str) -> bool {
        self.rules.permits_tool("Skill")
            && self
                .catalog
                .read()
                .expect("skill catalog")
                .entries
                .get(name)
                .is_some_and(|skill| skill.user_invocable)
    }

    pub fn has_skill_hooks(&self) -> bool {
        self.rules.permits_tool("Skill")
            && self
                .catalog
                .read()
                .expect("skill catalog")
                .entries
                .values()
                .any(|skill| {
                    skill.declares_hooks && (skill.user_invocable || skill.model_invocable)
                })
    }

    pub fn user_skill_source(&self, name: &str) -> Option<&'static str> {
        if !self.rules.permits_tool("Skill") {
            return None;
        }
        let catalog = self.catalog.read().expect("skill catalog");
        let skill = catalog
            .entries
            .get(name)
            .filter(|skill| skill.user_invocable)?;
        Some(self.skill_source(skill))
    }

    pub fn skill_plugin(&self, name: &str) -> Option<String> {
        let catalog = self.catalog.read().expect("skill catalog");
        let skill = catalog
            .entries
            .get(name)
            .filter(|skill| skill.is_plugin())?;
        let source = skill.source().path();
        catalog
            .plugins
            .iter()
            .filter(|plugin| source.starts_with(plugin.root()))
            .max_by_key(|plugin| plugin.root().as_os_str().len())
            .map(|plugin| plugin.name().to_owned())
    }

    pub(super) fn skill_source(&self, skill: &skills::Skill) -> &'static str {
        if skill.is_plugin() {
            return "plugin";
        }
        let personal = self
            .personal_config
            .as_ref()
            .and_then(|path| path.canonicalize().ok())
            .is_some_and(|path| skill.source().path().starts_with(path));
        if personal {
            "userSettings"
        } else {
            "projectSettings"
        }
    }

    pub(super) fn skill(&self, name: &str) -> std::io::Result<skills::Skill> {
        self.catalog
            .read()
            .expect("skill catalog")
            .entries
            .get(name)
            .cloned()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "unknown skill"))
    }
}
