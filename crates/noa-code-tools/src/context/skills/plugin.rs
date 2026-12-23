use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use crate::PermissionRules;
use crate::context::{
    LocalPlugin, SkillOrigin, checked_context_file,
    plugins::{CommandSource, MANIFEST, PluginCommand},
    valid_name,
};
use crate::permissions::SkillGrantSource;

use super::discovery::{command_skills, folder_skills};
use super::{NativeSkills, Skill, SkillKind};

pub(in crate::context) fn plugin_skills(
    plugin: &LocalPlugin,
    rules: &Arc<PermissionRules>,
    native: Option<&NativeSkills>,
) -> BTreeMap<String, Skill> {
    let root = &plugin.root;
    let options = Arc::new(plugin.markdown_user_config());
    let grant_source = plugin_grant_source(plugin);
    let mut found = BTreeMap::new();
    let mut root_skill = None;
    for path in &plugin.commands {
        if !plugin.contains(path) {
            continue;
        }
        if path.is_dir() {
            found.extend(command_skills(root, path, rules));
        } else if let Some(name) = path
            .file_stem()
            .and_then(|name| name.to_str())
            .filter(|name| valid_name(name))
            && let Some((skill, _)) = Skill::discover(root, path.clone(), SkillKind::Command, rules)
        {
            found.insert(name.to_owned(), skill);
        }
    }
    for (name, command) in &plugin.named_commands {
        if let Some(skill) = named_command_skill(root, name, command, rules) {
            found.insert(name.clone(), skill);
        }
    }
    for directory in &plugin.skills {
        if !plugin.contains(directory) {
            continue;
        }
        if plugin.adopted_from_skills && directory == root {
            continue;
        }
        let skill_file = directory.join("SKILL.md");
        if let Some((skill, name)) = Skill::discover(root, skill_file, SkillKind::Native, rules) {
            let name = name.unwrap_or_else(|| {
                directory
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| valid_name(name))
                    .unwrap_or(&plugin.name)
                    .to_owned()
            });
            found.insert(name, skill);
        } else {
            found.extend(folder_skills(
                Some(root),
                directory,
                SkillKind::Native,
                rules,
                None,
            ));
        }
    }
    if plugin.adopted_from_skills
        && let Some((mut skill, name)) = match native {
            Some(native) => native.get(&root.join("SKILL.md")).cloned().or_else(|| {
                native
                    .values()
                    .find(|(skill, _)| {
                        skill.snapshot.as_ref().and_then(|(path, _)| path.parent()) == Some(root)
                    })
                    .cloned()
            }),
            None => Skill::discover(root, root.join("SKILL.md"), SkillKind::Native, rules),
        }
    {
        skill.plugin = Some(options.clone());
        skill.plugin_id = plugin.id().map(Arc::from);
        let directory = root
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| valid_name(name));
        let name = name.as_deref().or(directory).unwrap_or(&plugin.name);
        root_skill = Some((name.to_owned(), skill));
    }
    found
        .into_iter()
        .map(|(name, mut skill)| {
            skill.plugin = Some(options.clone());
            skill.plugin_id = plugin.id().map(Arc::from);
            skill.grant_source = grant_source.clone();
            (format!("{}:{name}", plugin.name), skill)
        })
        .chain(root_skill)
        .collect()
}

fn plugin_grant_source(plugin: &LocalPlugin) -> SkillGrantSource {
    if let Some(marketplace) = &plugin.skill_marketplace {
        SkillGrantSource::Marketplace(marketplace.clone())
    } else if plugin.id().is_some_and(|id| {
        id.ends_with("@inline") && id != "anthropic-skills@inline" && !plugin.adopted_from_skills
    }) {
        SkillGrantSource::InlinePlugin
    } else {
        SkillGrantSource::Standard
    }
}

fn named_command_skill(
    root: &Path,
    name: &str,
    command: &PluginCommand,
    rules: &Arc<PermissionRules>,
) -> Option<Skill> {
    let mut skill = match &command.source {
        CommandSource::File(path) => {
            let (skill, _) = Skill::discover(root, path.clone(), SkillKind::Command, rules)?;
            skill
        }
        CommandSource::Inline(body) => {
            let path = root.join(MANIFEST);
            checked_context_file(root, &path, rules)?;
            let (mut skill, _) = Skill::from_document(
                root,
                SkillOrigin::Manifest {
                    path,
                    name: name.to_owned(),
                },
                body,
                SkillKind::Command,
                rules,
            );
            skill.inline = Some(body.clone());
            skill
        }
    };
    if let Some(description) = &command.description {
        skill.description = description.chars().take(160).collect();
        skill.model_description = description.trim().to_owned();
    }
    if let Some(hint) = &command.argument_hint {
        skill.argument_hint = Some(hint.clone());
    }
    skill.model = command.model.clone();
    Some(skill)
}
