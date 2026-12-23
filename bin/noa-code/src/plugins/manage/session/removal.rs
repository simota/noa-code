use serde_json::Value;

use super::super::{Store, WriteScope, check_disabled_dependents, locked_plugin, plugin_id, tui};
use super::RemovalTarget;
use crate::plugins::Catalog;
use crate::settings::managed::PluginPolicy;

impl<'a> Store<'a> {
    pub(crate) fn removal_target(
        self,
        plugin: &str,
        policy: &'a PluginPolicy,
    ) -> Result<RemovalTarget, String> {
        let installations = self.installations()?;
        let installed = self.find_installation_optional(&installations, plugin, None)?;
        let project = self
            .sources
            .project
            .then(|| self.read_scope(WriteScope::Project))
            .transpose()?;
        let mut shared = project
            .iter()
            .filter_map(|project| project["enabledPlugins"].as_object())
            .flatten()
            .filter(|(id, enabled)| {
                **enabled == true
                    && plugin_id(id)
                        .is_some_and(|(name, _)| plugin == name || plugin == id.as_str())
            })
            .map(|(id, _)| id.as_str());
        if let Some(id) = shared.next() {
            if shared.next().is_some()
                || installed
                    .as_ref()
                    .is_some_and(|(installed_id, _, _)| *installed_id != id)
            {
                return Err(
                    "Plugin is in more than one marketplace. Specify name@marketplace.".into(),
                );
            }
            if policy.plugin_state(id) == Some(true) {
                return Err(format!("Plugin {id:?} is required by managed settings"));
            }
            let record = self
                .find_installation_optional(&installations, id, Some(WriteScope::Project))?
                .map(|(_, record, _)| record.clone());
            return Ok(RemovalTarget {
                id: id.to_owned(),
                project_enabled: true,
                scope: WriteScope::Project,
                record,
            });
        }
        let (id, record, install) =
            installed.ok_or_else(|| format!("Plugin {plugin} is not installed in this project"))?;
        let scope = WriteScope::from_record(install.scope)
            .ok_or("Plugin is managed and cannot be changed")?;
        if policy.plugin_state(id) == Some(true) {
            return Err(format!("Plugin {id:?} is required by managed settings"));
        }
        Ok(RemovalTarget {
            id: id.to_owned(),
            project_enabled: false,
            scope,
            record: Some(record.clone()),
        })
    }

    fn validate_removal_target(
        self,
        target: &RemovalTarget,
        policy: &'a PluginPolicy,
    ) -> Result<(), String> {
        if self.removal_target(&target.id, policy)? != *target {
            return Err(
                "Plugin installation or project setting changed. Open the uninstall menu again."
                    .into(),
            );
        }
        Ok(())
    }

    pub(crate) fn disable_for_me(
        self,
        target: &RemovalTarget,
        policy: &'a PluginPolicy,
        discover: impl FnOnce() -> Result<Catalog, String>,
    ) -> Result<bool, String> {
        if !target.project_enabled || !self.sources.local {
            return Err(
                "Disabling only for you requires local settings and a project-enabled plugin."
                    .into(),
            );
        }
        let _mutation = self.lock_mutations()?;
        self.validate_removal_target(target, policy)?;
        let id = &target.id;
        if policy.plugin_state(id).is_some() {
            return Err(locked_plugin(id).message);
        }
        if self.read_scope(WriteScope::Local)?["enabledPlugins"][id] == false {
            return Ok(false);
        }
        let catalog = discover()?;
        let (name, _) = plugin_id(id).expect("project-enabled marketplace plugin ID");
        check_disabled_dependents(id, name, &catalog.reverse_dependencies)
            .map_err(|error| error.message)?;
        let mut changed = false;
        self.change_setting(WriteScope::Local, "enabledPlugins", |entries| {
            if entries.get(id) != Some(&Value::Bool(false)) {
                entries.insert(id.clone(), Value::Bool(false));
                changed = true;
            }
            Ok(())
        })?;
        if changed {
            println!("Disabled {} for you in this project.", tui::safe_text(id));
        }
        Ok(changed)
    }

    pub(crate) fn uninstall_in_session(
        self,
        target: &RemovalTarget,
        keep_data: bool,
        policy: &'a PluginPolicy,
    ) -> Result<(), String> {
        let _mutation = self.lock_mutations()?;
        self.validate_removal_target(target, policy)?;
        if target.has_installation() {
            return self.with_managed(policy).uninstall_reviewed(
                &target.id,
                target.scope,
                keep_data,
                false,
                target.project_enabled,
            );
        }
        self.change_setting(WriteScope::Project, "enabledPlugins", |entries| {
            if entries.get(&target.id) != Some(&Value::Bool(true)) {
                return Err(std::io::Error::other(
                    "The project plugin setting changed. Open the uninstall menu again.",
                ));
            }
            entries.remove(&target.id);
            Ok(())
        })?;
        println!(
            "Removed {} from the project settings.",
            tui::safe_text(&target.id)
        );
        Ok(())
    }
}
