use std::collections::{BTreeMap, BTreeSet};

use noa_code_core::ToolOutput;

use crate::permissions::Access;

use super::skills;
use super::{ContextFiles, MAX_PRELOADED_SKILLS};

impl ContextFiles {
    pub fn preload_skills(&self, names: &[String]) -> String {
        self.preload_skills_recording(names, |_| {})
    }

    pub fn preload_skills_recording(
        &self,
        names: &[String],
        mut loaded: impl FnMut(&str),
    ) -> String {
        let mut seen = BTreeSet::new();
        let mut prompt = String::new();
        for name in names
            .iter()
            .filter(|name| seen.insert(name.as_str()))
            .take(MAX_PRELOADED_SKILLS)
        {
            let Ok((skill, Access::Allow)) = self.model_skill(name, None, false) else {
                continue;
            };
            let Ok(text) = skill.preload(&self.project_root) else {
                continue;
            };
            loaded(name);
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str("### Skill: ");
            prompt.push_str(name);
            prompt.push_str("\n\n");
            prompt.push_str(&text);
        }
        prompt
    }

    pub(super) fn list_model_skills(&self, summary: &mut String, prefix: &str) {
        self.visit_model_skill_listing(prefix, |_, line| summary.push_str(&line));
    }

    pub fn model_skill_listing_bytes(&self) -> Vec<(String, usize)> {
        if !self.rules.permits_tool("Skill") && !self.rules.permits_tool("project_context") {
            return Vec::new();
        }
        let mut listing = Vec::new();
        self.visit_model_skill_listing("", |name, line| {
            listing.push((name.to_owned(), line.len()));
        });
        listing
    }

    fn visit_model_skill_listing(&self, prefix: &str, mut visit: impl FnMut(&str, String)) {
        let catalog = self.catalog.read().expect("skill catalog");
        let limits = catalog.listing_limits;
        let mut aliases = BTreeMap::<_, Vec<_>>::new();
        for (name, skill) in &catalog.entries {
            aliases
                .entry(skill.source())
                .or_default()
                .push(name.as_str());
        }
        let mut items = Vec::new();
        for (name, skill) in &catalog.entries {
            if skill.listed
                && skill.model_invocable
                && self.rules.skill_access(&aliases[skill.source()], "") != Access::Deny
            {
                let base = format!("\n- {prefix}{name}");
                let description = skill.model_description().map(|text| {
                    text.chars()
                        .filter(|ch| !ch.is_control())
                        .take(limits.max_desc_chars)
                        .collect::<String>()
                });
                items.push((name.as_str(), base, description));
            }
        }
        let mut remaining_for_descriptions = limits.char_budget.map(|budget| {
            let names_chars: usize = items.iter().map(|(_, base, _)| base.chars().count()).sum();
            budget.saturating_sub(names_chars)
        });
        for (name, mut line, description) in items {
            if let Some(description) = description
                && !description.is_empty()
            {
                let addition_chars = 3 + description.chars().count();
                let fits = match &mut remaining_for_descriptions {
                    None => true,
                    Some(remaining) if addition_chars <= *remaining => {
                        *remaining -= addition_chars;
                        true
                    }
                    Some(_) => false,
                };
                if fits {
                    line.push_str(" — ");
                    line.push_str(&description);
                }
            }
            visit(name, line);
        }
    }

    pub(super) fn model_skill(
        &self,
        name: &str,
        args: Option<&str>,
        exported: bool,
    ) -> Result<(skills::Skill, Access), ToolOutput> {
        let catalog = self.catalog.read().expect("skill catalog");
        let Some(skill) = catalog.entries.get(name) else {
            if exported {
                return Err(ToolOutput::error(format!(
                    "Tool Skill input is invalid: Unknown skill: {name}"
                )));
            }
            return Err(ToolOutput::error("Unknown skill."));
        };
        if !skill.model_invocable {
            if exported {
                return Err(ToolOutput::rejected(format!(
                    "Skill {name} is reserved for explicit user invocation by disable-model-invocation."
                )));
            }
            return Err(ToolOutput::rejected("Skill invocation is disabled."));
        }
        let names: Vec<_> = catalog
            .entries
            .iter()
            .filter_map(|(name, candidate)| {
                (skill.source() == candidate.source()).then_some(name.as_str())
            })
            .collect();
        let access = self.rules.skill_access(&names, args.unwrap_or_default());
        access.reject_denial()?;
        Ok((skill.clone(), access))
    }
}
