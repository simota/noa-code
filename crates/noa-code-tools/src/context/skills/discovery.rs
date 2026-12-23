use std::collections::{BTreeMap, btree_map::Entry};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::PermissionRules;
use crate::context::{SkillOrigin, checked_context_file, read_context, valid_name};

use super::{Discovery, NativeSkills, Skill, SkillKind};

pub fn project_root(cwd: &Path) -> &Path {
    let automount = noa_code_core::env::automount_roots();
    cwd.ancestors()
        .find(|directory| {
            !noa_code_core::env::is_automount_root(directory, cwd, &automount)
                && directory.join(".git").exists()
        })
        .unwrap_or(cwd)
}

pub(in crate::context) fn discover(
    cwd: &Path,
    root: &Path,
    rules: &Arc<PermissionRules>,
    sources: Discovery<'_>,
) -> BTreeMap<String, Skill> {
    let Discovery {
        legacy_dir,
        personal_config,
        policy_skills_dir,
        added_directories,
        bare,
        native,
    } = sources;
    let mut skills = BTreeMap::new();
    if bare {
        for directory in added_directories {
            for (name, skill) in folder_skills(
                Some(directory),
                &directory.join(".claude/skills"),
                SkillKind::Native,
                rules,
                native,
            ) {
                skills.entry(name).or_insert(skill);
            }
        }
        return skills;
    }
    if let Some(legacy_dir) = legacy_dir {
        skills = folder_skills(
            Some(cwd),
            &cwd.join(legacy_dir),
            SkillKind::Legacy,
            rules,
            None,
        );
        skills.extend(project_skills(cwd, root, rules, native));
        for directory in added_directories {
            for (name, skill) in project_skills(directory, directory, rules, native) {
                skills.entry(name).or_insert(skill);
            }
        }
    }
    if let Some(config) = personal_config.and_then(|path| path.canonicalize().ok()) {
        for (name, command) in command_skills(&config, &config.join("commands"), rules) {
            if skills
                .get(&name)
                .is_none_or(|skill| skill.kind != SkillKind::Native)
            {
                skills.insert(name, command);
            }
        }
        skills.extend(folder_skills(
            None,
            &config.join("skills"),
            SkillKind::Native,
            rules,
            native,
        ));
    }
    if let Some(policy_dir) = policy_skills_dir.and_then(|path| path.canonicalize().ok()) {
        for (name, mut skill) in folder_skills(None, &policy_dir, SkillKind::Native, rules, None) {
            skill.policy = true;
            skills.insert(name, skill);
        }
    }
    skills
}

fn project_skills(
    cwd: &Path,
    root: &Path,
    rules: &Arc<PermissionRules>,
    native: Option<&NativeSkills>,
) -> BTreeMap<String, Skill> {
    let mut directories = project_directories(cwd, root).collect::<Vec<_>>();
    let mut project = BTreeMap::new();
    while let Some(directory) = directories.pop() {
        let claude = directory.join(".claude");
        let mut local = command_skills(root, &claude.join("commands"), rules);
        local.extend(folder_skills(
            Some(root),
            &claude.join("skills"),
            SkillKind::Native,
            rules,
            native,
        ));
        for (name, skill) in local {
            match project.entry(name) {
                Entry::Vacant(entry) => {
                    entry.insert(skill);
                }
                Entry::Occupied(entry) => {
                    let prefix = directory
                        .strip_prefix(root)
                        .expect("directory is inside repository");
                    if prefix
                        .iter()
                        .all(|part| part.to_str().is_some_and(valid_name))
                    {
                        let name = format!("{}:{}", prefix.display(), entry.key());
                        project.insert(name, skill);
                    }
                }
            }
        }
    }
    project
}

pub(in crate::context) fn project_directories<'a>(
    cwd: &'a Path,
    root: &Path,
) -> impl Iterator<Item = &'a Path> {
    let automount = noa_code_core::env::automount_roots();
    cwd.ancestors()
        .take_while(move |directory| directory.starts_with(root))
        .filter(move |directory| !noa_code_core::env::is_automount_root(directory, cwd, &automount))
}

fn skill_paths(directory: &Path, kind: SkillKind) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(move |entry| {
            let name = entry.file_name();
            let name = name.to_str().filter(|name| valid_name(name))?;
            if kind == SkillKind::Native
                && matches!(
                    name.to_ascii_lowercase().as_str(),
                    "synced" | "anthropic-skills"
                )
            {
                return None;
            }
            Some(entry.path().join("SKILL.md"))
        })
}

pub(in crate::context) fn native_skill_paths(directory: &Path) -> impl Iterator<Item = PathBuf> {
    skill_paths(directory, SkillKind::Native)
}

pub(in crate::context) fn snapshot_skill(
    path: &Path,
    containment_root: Option<&Path>,
    rules: &Arc<PermissionRules>,
) -> Option<(Skill, Option<String>)> {
    let (root, resolved) = native_skill_file(path, containment_root, rules)?;
    let text: Arc<str> = read_context(&resolved).ok()?.into();
    let (mut skill, name) = Skill::from_document(
        &root,
        SkillOrigin::File(path.to_owned()),
        &text,
        SkillKind::Native,
        rules,
    );
    skill.snapshot = Some((resolved, text));
    Some((skill, name))
}

pub(in crate::context) fn native_skill_file(
    path: &Path,
    containment_root: Option<&Path>,
    rules: &PermissionRules,
) -> Option<(PathBuf, PathBuf)> {
    if !rules.permits_context_file(path) {
        return None;
    }
    let root = match containment_root {
        Some(root) => root.to_owned(),
        None => path.parent()?.canonicalize().ok()?,
    };
    let resolved = checked_context_file(&root, path, rules)?;
    Some((root, resolved))
}

pub(super) fn folder_skills(
    containment_root: Option<&Path>,
    directory: &Path,
    kind: SkillKind,
    rules: &Arc<PermissionRules>,
    native: Option<&NativeSkills>,
) -> BTreeMap<String, Skill> {
    let mut skills = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    let mut insert = |path: &Path, (skill, alias): (Skill, Option<String>)| {
        let name = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .expect("discovered skill directory name");
        skills.insert(name.to_owned(), skill);
        if let Some(alias) = alias.filter(|alias| kind == SkillKind::Native && alias != name) {
            aliases.insert(name.to_owned(), alias);
        }
    };
    if kind == SkillKind::Native
        && let Some(native) = native
    {
        for (path, source) in native {
            if path.parent().and_then(Path::parent) == Some(directory) {
                insert(path, source.clone());
            }
        }
    } else {
        for path in skill_paths(directory, kind) {
            let canonical;
            let root = match containment_root {
                Some(root) => root,
                None => {
                    let Ok(resolved) = path.parent().expect("skill directory").canonicalize()
                    else {
                        continue;
                    };
                    canonical = resolved;
                    &canonical
                }
            };
            if let Some(source) = Skill::discover(root, path.clone(), kind, rules) {
                insert(&path, source);
            }
        }
    }
    for (name, alias) in aliases {
        if skills.contains_key(&alias) {
            continue;
        }
        let skill = skills.get_mut(&name).expect("discovered skill");
        let listed = skill.clone();
        skill.listed = false;
        skills.insert(alias, listed);
    }
    skills
}

pub(super) fn command_skills(
    root: &Path,
    directory: &Path,
    rules: &Arc<PermissionRules>,
) -> BTreeMap<String, Skill> {
    ignore::WalkBuilder::new(directory)
        .standard_filters(false)
        .build()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.into_path();
            if path.extension()? != "md" {
                return None;
            }
            let relative = path.strip_prefix(directory).ok()?.with_extension("");
            let parts = relative
                .iter()
                .map(|part| part.to_str().filter(|name| valid_name(name)))
                .collect::<Option<Vec<_>>>()?;
            let (skill, _) = Skill::discover(root, path, SkillKind::Command, rules)?;
            Some((parts.join(":"), skill))
        })
        .collect()
}
