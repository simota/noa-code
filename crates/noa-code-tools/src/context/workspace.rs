use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::PermissionRules;

use super::skills;
use super::{ContextFiles, SkillCatalog, contained_file};

impl ContextFiles {
    pub fn new(cwd: &Path, on_demand: &[String], skills_dir: &str) -> Self {
        Self::with_skill_sources(cwd, on_demand, Some(skills_dir), None)
    }

    pub fn with_skill_sources(
        cwd: &Path,
        on_demand: &[String],
        skills_dir: Option<&str>,
        personal_config: Option<&Path>,
    ) -> Self {
        Self::with_permission_rules(cwd, on_demand, skills_dir, personal_config, Arc::default())
    }

    pub fn with_permission_rules(
        cwd: &Path,
        on_demand: &[String],
        skills_dir: Option<&str>,
        personal_config: Option<&Path>,
        rules: Arc<PermissionRules>,
    ) -> Self {
        Self::with_workspace_directories(cwd, on_demand, skills_dir, personal_config, rules, &[])
    }

    pub fn with_workspace_directories(
        cwd: &Path,
        on_demand: &[String],
        skills_dir: Option<&str>,
        personal_config: Option<&Path>,
        rules: Arc<PermissionRules>,
        added_directories: &[PathBuf],
    ) -> Self {
        Self::configured(
            cwd,
            on_demand,
            skills_dir,
            personal_config,
            rules,
            added_directories,
            false,
        )
    }

    pub fn bare(cwd: &Path, rules: Arc<PermissionRules>, added_directories: &[PathBuf]) -> Self {
        Self::configured(cwd, &[], None, None, rules, added_directories, true)
    }

    fn configured(
        cwd: &Path,
        on_demand: &[String],
        skills_dir: Option<&str>,
        personal_config: Option<&Path>,
        rules: Arc<PermissionRules>,
        added_directories: &[PathBuf],
        bare: bool,
    ) -> Self {
        let files = on_demand
            .iter()
            .filter_map(|name| {
                let path = cwd.join(name);
                (rules.permits_context_file(&path) && contained_file(cwd, &path).is_some())
                    .then(|| (name.clone(), path))
            })
            .collect();
        let project_root = skills::project_root(cwd).to_owned();
        let entries = skills::discover(
            cwd,
            &project_root,
            &rules,
            skills::Discovery {
                legacy_dir: skills_dir,
                personal_config,
                policy_skills_dir: None,
                added_directories,
                bare,
                native: None,
            },
        );
        Self {
            files,
            cwd: cwd.to_owned(),
            project_root,
            skills_dir: skills_dir.map(str::to_owned),
            personal_config: personal_config.map(Path::to_owned),
            policy_skills_dir: None,
            bare,
            catalog: Arc::new(RwLock::new(SkillCatalog {
                directories: added_directories.to_vec(),
                entries,
                ..SkillCatalog::default()
            })),
            skill_changes: Arc::default(),
            rules,
            approve: |_| false,
            fork_handler: None,
            skill_observer: None,
        }
    }

    pub fn add_workspace_directory(&self, directory: &Path) -> io::Result<bool> {
        self.add_directory(directory, false, true)
    }

    pub fn remove_workspace_directory(&self, directory: &Path) {
        let mut catalog = self.catalog.write().expect("skill catalog");
        self.rules.remove_workspace_directory(directory);
        let previous = catalog.directories.len();
        catalog.directories.retain(|path| path != directory);
        if catalog.directories.len() != previous {
            self.refresh_skills(&mut catalog);
        }
    }

    pub fn register_workspace_directory(
        &self,
        directory: &Path,
        reload_skills: bool,
    ) -> io::Result<bool> {
        self.add_directory(directory, true, reload_skills)
    }

    fn add_directory(
        &self,
        directory: &Path,
        register: bool,
        reload_skills: bool,
    ) -> io::Result<bool> {
        let mut catalog = self.catalog.write().expect("skill catalog");
        if directory == self.cwd
            || catalog.directories.iter().any(|path| path == directory)
            || register
                && self
                    .rules
                    .additional_directories()
                    .iter()
                    .any(|path| path == directory)
        {
            return Ok(false);
        }
        self.rules.restore_directory(&self.cwd, directory)?;
        if register {
            self.rules.grant_directory(&self.cwd, directory);
        }
        catalog.directories.push(directory.to_owned());
        if reload_skills {
            self.refresh_skills(&mut catalog);
        }
        Ok(true)
    }

    pub fn explicit_workspace_directories(&self) -> Vec<PathBuf> {
        self.catalog
            .read()
            .expect("skill catalog")
            .directories
            .clone()
    }

    pub fn is_workspace_directory(&self, path: &Path) -> bool {
        self.rules.contains_workspace_path(&self.cwd, path)
    }
}
