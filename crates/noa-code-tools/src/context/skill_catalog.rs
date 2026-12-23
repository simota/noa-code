use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::plugins;
use super::skills;
use super::{
    ContextFiles, LocalPlugin, SkillCatalog, SkillListingLimits, SkillReload, WatchedSkills,
};

impl ContextFiles {
    pub fn reload_skills(&self) {
        self.refresh_skills(&mut self.catalog.write().expect("skill catalog"));
    }

    pub fn with_policy_skills_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.policy_skills_dir = dir;
        if self.policy_skills_dir.is_some() {
            self.reload_skills();
        }
        self
    }

    pub fn set_skill_listing_limits(&self, max_desc_chars: usize, char_budget: Option<usize>) {
        let mut catalog = self.catalog.write().expect("skill catalog");
        catalog.listing_limits = SkillListingLimits {
            max_desc_chars: max_desc_chars.max(1),
            char_budget,
        };
    }

    pub fn skill_catalog_revision(&self) -> u64 {
        self.catalog.read().expect("skill catalog").revision
    }

    pub fn skill_catalog_changed(&self, revision: u64) -> impl Future<Output = ()> + use<> {
        let catalog = self.catalog.clone();
        let changes = self.skill_changes.clone();
        async move {
            loop {
                let changed = changes.notified();
                if catalog.read().expect("skill catalog").revision != revision {
                    return;
                }
                changed.await;
            }
        }
    }

    pub fn watch_skill_reloads(&self, protected: bool) {
        let mut catalog = self.catalog.write().expect("skill catalog");
        catalog.watched = Some(WatchedSkills {
            accepted: self.snapshot_skills(&catalog.directories),
            directories: catalog.directories.clone(),
            protected,
        });
        self.rebuild_skills(&mut catalog);
    }

    pub fn protect_skill_reloads(&self) {
        let mut catalog = self.catalog.write().expect("skill catalog");
        if let Some(watched) = &mut catalog.watched {
            watched.protected = true;
        }
    }

    pub fn watched_skill_paths(&self) -> Vec<PathBuf> {
        let catalog = self.catalog.read().expect("skill catalog");
        let Some(watched) = &catalog.watched else {
            return Vec::new();
        };
        self.native_skill_sources(&watched.directories)
            .into_iter()
            .filter(|(dir, _)| self.rules.permits_context_file(dir))
            .flat_map(|(dir, root)| {
                skills::native_skill_paths(&dir)
                    .filter(|path| skills::native_skill_file(path, root, &self.rules).is_some())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    pub fn prepare_skill_reload(&self, path: PathBuf) -> SkillReload {
        let catalog = self.catalog.read().expect("skill catalog");
        let skill = catalog.watched.as_ref().and_then(|watched| {
            let directory = path.parent()?.parent()?;
            let (_, root) = self
                .native_skill_sources(&watched.directories)
                .into_iter()
                .find(|(source, _)| source == directory)?;
            skills::snapshot_skill(&path, root, &self.rules)
        });
        SkillReload { path, skill }
    }

    pub fn apply_skill_reloads(&self, updates: Vec<SkillReload>) {
        if updates.is_empty() {
            return;
        }
        let mut catalog = self.catalog.write().expect("skill catalog");
        let watched = catalog.watched.as_mut().expect("watched skill catalog");
        for SkillReload { path, skill } in updates {
            if let Some(skill) = skill {
                watched.accepted.insert(path, skill);
            } else {
                watched.accepted.remove(&path);
            }
        }
        self.rebuild_skills(&mut catalog);
    }

    fn native_skill_sources<'a>(
        &'a self,
        directories: &'a [PathBuf],
    ) -> Vec<(PathBuf, Option<&'a Path>)> {
        let mut sources = Vec::new();
        if self.skills_dir.is_some() {
            sources.extend(
                skills::project_directories(&self.cwd, &self.project_root).map(|dir| {
                    (
                        dir.join(".claude/skills"),
                        Some(self.project_root.as_path()),
                    )
                }),
            );
            sources.extend(
                directories
                    .iter()
                    .map(|root| (root.join(".claude/skills"), Some(root.as_path()))),
            );
        }
        if let Some(config) = self
            .personal_config
            .as_ref()
            .and_then(|path| path.canonicalize().ok())
        {
            sources.push((config.join("skills"), None));
        }
        sources
    }

    fn snapshot_skills(&self, directories: &[PathBuf]) -> skills::NativeSkills {
        let sources = self.native_skill_sources(directories);
        let mut skills = BTreeMap::new();
        for (directory, root) in sources {
            if self.rules.permits_context_file(&directory) {
                for path in skills::native_skill_paths(&directory) {
                    if let Some(candidate) = skills::snapshot_skill(&path, root, &self.rules) {
                        skills.entry(path).or_insert(candidate);
                    }
                }
            }
        }
        skills
    }

    pub fn reload_skills_report(&self) -> String {
        let mut catalog = self.catalog.write().expect("skill catalog");
        let previous = std::mem::take(&mut catalog.entries);
        self.refresh_skills(&mut catalog);
        let listed_names = |entries: &BTreeMap<String, skills::Skill>| {
            entries
                .iter()
                .filter(|(_, skill)| {
                    skill.listed && (skill.user_invocable || skill.model_invocable)
                })
                .map(|(name, _)| name.clone())
                .collect::<BTreeSet<_>>()
        };
        let before = listed_names(&previous);
        let after = listed_names(&catalog.entries);
        format!(
            "Reloaded skills: {} available · {} added · {} removed.",
            after.len(),
            after.difference(&before).count(),
            before.difference(&after).count(),
        )
    }

    pub fn with_plugins(self, plugins: Arc<[LocalPlugin]>) -> Self {
        if !plugins.is_empty() {
            self.replace_plugins(plugins, (false, false), false);
        }
        self
    }

    pub fn replace_plugins(
        &self,
        plugins: Arc<[LocalPlugin]>,
        (adopt_personal, adopt_project): (bool, bool),
        plain_skills_locked: bool,
    ) -> usize {
        let mut catalog = self.catalog.write().expect("skill catalog");
        let catalog = &mut *catalog;
        catalog.entries.retain(|_, skill| !skill.is_plugin());
        catalog.entries.append(&mut catalog.excluded_plain);
        catalog.plugins = plugins;
        catalog.adopt_personal = adopt_personal && !self.bare;
        catalog.adopt_project = adopt_project && !self.bare;
        catalog.plain_skills_locked = plain_skills_locked;
        self.append_plugin_skills(catalog);
        self.advance_skill_catalog(catalog);
        catalog
            .entries
            .values()
            .filter(|skill| skill.is_plugin() && skill.listed)
            .count()
    }

    pub(super) fn refresh_skills(&self, catalog: &mut SkillCatalog) {
        if let Some(watched) = &mut catalog.watched {
            if watched.protected {
                for directory in catalog
                    .directories
                    .iter()
                    .filter(|dir| !watched.directories.contains(dir))
                {
                    let folder = directory.join(".claude/skills");
                    if !self.rules.permits_context_file(&folder) {
                        continue;
                    }
                    for path in skills::native_skill_paths(&folder) {
                        if let Some(snapshot) =
                            skills::snapshot_skill(&path, Some(directory), &self.rules)
                        {
                            watched.accepted.entry(path).or_insert(snapshot);
                        }
                    }
                }
            } else {
                watched.accepted = self.snapshot_skills(&catalog.directories);
            }
            watched.directories.clone_from(&catalog.directories);
        }
        self.rebuild_skills(catalog);
    }

    fn rebuild_skills(&self, catalog: &mut SkillCatalog) {
        catalog.entries = skills::discover(
            &self.cwd,
            &self.project_root,
            &self.rules,
            skills::Discovery {
                legacy_dir: self.skills_dir.as_deref(),
                personal_config: self.personal_config.as_deref(),
                policy_skills_dir: self.policy_skills_dir.as_deref(),
                added_directories: catalog
                    .watched
                    .as_ref()
                    .map_or(&catalog.directories, |watched| &watched.directories),
                bare: self.bare,
                native: catalog.watched.as_ref().map(|watched| &watched.accepted),
            },
        );
        self.append_plugin_skills(catalog);
        self.advance_skill_catalog(catalog);
    }

    fn advance_skill_catalog(&self, catalog: &mut SkillCatalog) {
        catalog.revision = catalog.revision.wrapping_add(1);
        self.skill_changes.notify_waiters();
    }

    fn append_plugin_skills(&self, catalog: &mut SkillCatalog) {
        let personal = catalog
            .adopt_personal
            .then(|| {
                let config = self.personal_config.as_deref()?.canonicalize().ok()?;
                Some(config.join("skills"))
            })
            .flatten();
        let project = catalog
            .adopt_project
            .then(|| self.cwd.join(".claude/skills"));
        let plain_locked = catalog.plain_skills_locked;
        catalog.excluded_plain = catalog
            .entries
            .extract_if(.., |_, skill| {
                if plain_locked {
                    return !skill.is_policy();
                }
                let path = skill.source().path();
                let Some(directory) = path.parent().filter(|_| path.ends_with("SKILL.md")) else {
                    return false;
                };
                let selected = personal
                    .as_deref()
                    .is_some_and(|path| directory.parent() == Some(path))
                    || (project
                        .as_deref()
                        .is_some_and(|path| directory.parent() == Some(path))
                        && directory
                            .canonicalize()
                            .is_ok_and(|resolved| resolved.starts_with(&self.cwd)));
                let manifest = directory.join(plugins::MANIFEST);
                selected && self.rules.permits_context_file(&manifest) && manifest.is_file()
            })
            .collect();
        for plugin in catalog.plugins.iter() {
            for (name, skill) in skills::plugin_skills(
                plugin,
                &self.rules,
                catalog.watched.as_ref().map(|watched| &watched.accepted),
            ) {
                catalog.entries.entry(name).or_insert(skill);
            }
        }
    }
}
