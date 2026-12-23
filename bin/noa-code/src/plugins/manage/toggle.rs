use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;

use noa_code_tools::LocalPlugin;
use serde_json::{Value, json};

use super::{Installation, Scope, Store, ToggleFailure, WriteScope, plugin_id, report};
use crate::plugins::dependencies::ReverseDependencies;
use crate::plugins::{Action, Catalog, skills_dir};

impl<'a> Store<'a> {
    pub(in crate::plugins) fn toggle(
        self,
        action: Action,
        plugin: &str,
        scope: Option<WriteScope>,
        as_json: bool,
        reverse: Option<&ReverseDependencies>,
    ) -> Result<(), String> {
        let command = match action {
            Action::Enable => "enable",
            Action::Disable => "disable",
        };
        let enabled = matches!(action, Action::Enable);
        let result = self.update_enabled(plugin, scope, enabled, reverse);
        let message = result
            .as_ref()
            .map(|(id, scope, dependencies)| {
                let name = plugin_id(id)
                    .map(|(name, _)| name)
                    .or_else(|| id.strip_suffix("@skills-dir"))
                    .unwrap_or(plugin);
                let mut message = format!(
                    "Successfully {command}d plugin: {name} (scope: {})",
                    scope.record_scope().label(),
                );
                if !dependencies.is_empty() {
                    let noun = if dependencies.len() == 1 {
                        "dependency"
                    } else {
                        "dependencies"
                    };
                    message.push_str(&format!(
                        " (also enabled {} {noun}: {})",
                        dependencies.len(),
                        dependencies.join(", ")
                    ));
                }
                message
            })
            .map_err(|error| error.message.clone());
        let details = match result {
            Ok((id, scope, _)) => {
                json!({"plugin":plugin,"pluginId":id,"scope":scope.record_scope().label()})
            }
            Err(error) => {
                let mut details = error.details;
                details["plugin"] = json!(plugin);
                details["scope"] = json!(scope.map(|scope| scope.record_scope().label()));
                details
            }
        };
        report(command, as_json, &message, details)
    }

    pub(crate) fn toggle_in_session(
        self,
        action: Action,
        plugin: &str,
        discover: impl FnOnce() -> Result<Catalog, String>,
    ) -> Result<(), String> {
        let _mutation = self.lock_mutations()?;
        let catalog = matches!(action, Action::Disable)
            .then(discover)
            .transpose()?;
        self.toggle(
            action,
            plugin,
            None,
            false,
            catalog
                .as_ref()
                .map(|catalog| &catalog.reverse_dependencies),
        )
    }

    fn update_enabled(
        self,
        plugin: &str,
        requested: Option<WriteScope>,
        enabled: bool,
        reverse: Option<&ReverseDependencies>,
    ) -> Result<(String, WriteScope, Vec<String>), ToggleFailure> {
        let policy = self.marketplace_policy()?;
        if policy.plugin_state(plugin).is_some() {
            return Err(locked_plugin(plugin));
        }
        let installed = self.installations()?;
        let markets = self.catalog()?;
        let mut matches = installed
            .iter()
            .filter(|(id, _)| {
                id.as_str() == plugin || plugin_id(id).is_some_and(|(name, _)| name == plugin)
            })
            .filter_map(|(id, records)| {
                let applicable: Vec<_> = records
                    .as_array()?
                    .iter()
                    .filter_map(Installation::parse)
                    .filter(|record| record.applies(self.cwd, self.sources))
                    .filter(|record| record.managed_enabled(id, &policy, &markets) != Some(false))
                    .collect();
                (!applicable.is_empty()).then_some((id, applicable))
            });
        let Some((id, applicable)) = matches.next() else {
            if let Some((id, default)) = self.skills_dir_plugin_id(plugin)? {
                if policy.plugin_state(&id).is_some() {
                    return Err(locked_plugin(&id));
                }
                return self.toggle_skills_dir_plugin(id, default, requested, enabled);
            }
            return Err(format!("Plugin {plugin} is not installed in this project").into());
        };
        if matches.next().is_some() {
            return Err("Plugin is in more than one marketplace. Specify name@marketplace.".into());
        }
        if policy.plugin_state(id).is_some() {
            return Err(locked_plugin(id));
        }
        let selected = applicable
            .iter()
            .max_by_key(|record| record.scope)
            .expect("matched installation");
        let default_scope = WriteScope::from_record(selected.scope)
            .ok_or("Plugin is managed and cannot be changed")?;
        let scopes = WriteScope::ORDER
            .into_iter()
            .filter(|scope| {
                Some(*scope) == requested
                    || *scope == default_scope
                    || scope.selected_by(self.sources)
            })
            .map(|scope| self.read_scope(scope).map(|value| (scope, value)))
            .collect::<Result<Vec<_>, _>>()?;
        let states: Vec<_> = scopes
            .iter()
            .map(|(scope, value)| (*scope, value["enabledPlugins"][id].as_bool()))
            .collect();
        let declared = states
            .iter()
            .find(|(_, value)| value.is_some())
            .map_or(default_scope, |(scope, _)| *scope);
        let scope = requested.unwrap_or(declared);
        let at_scope = states
            .iter()
            .find(|(known, _)| *known == scope)
            .and_then(|(_, value)| *value);
        let name = plugin_id(id).map_or(plugin, |(name, _)| name);
        if scope.record_scope() < declared.record_scope()
            && !applicable
                .iter()
                .any(|record| record.scope == scope.record_scope())
            && at_scope.is_none()
        {
            let current = declared.record_scope().label();
            let requested = scope.record_scope().label();
            return Err(ToggleFailure {
                message: format!(
                    "Plugin {name:?} is installed at {current} scope, not {requested}. Use --scope {current} or omit --scope to auto-detect."
                ),
                details: json!({"failureCode":"not_installed_at_scope","installedScope":current}),
            });
        }
        if at_scope == Some(enabled) {
            let state = if enabled { "enabled" } else { "disabled" };
            return Err(ToggleFailure {
                message: format!("Plugin {plugin:?} is already {state}"),
                details: json!({"failureCode":"already_in_goal_state","alreadyInGoalState":true}),
            });
        }
        let shadowed = states
            .iter()
            .any(|(higher, value)| higher.record_scope() > scope.record_scope() && value.is_some());
        if !enabled
            && !shadowed
            && let Some(reverse) = reverse
        {
            check_disabled_dependents(id, name, reverse)?;
        }
        let dependencies = if enabled {
            self.plan_enable(id, selected, scope, &scopes, &installed)?
        } else {
            Vec::new()
        };
        self.change_setting(scope, "enabledPlugins", |entries| {
            let current = |id: &str| entries.get(id).and_then(Value::as_bool);
            if current(id) != at_scope
                || dependencies
                    .iter()
                    .any(|(id, before)| current(id) != *before)
            {
                return Err(io::Error::other("Plugin setting changed during update"));
            }
            for (dependency, _) in &dependencies {
                entries.insert(dependency.clone(), json!(true));
            }
            entries.insert(id.clone(), json!(enabled));
            Ok(())
        })?;
        let names = dependencies
            .into_iter()
            .map(|(id, _)| {
                plugin_id(&id)
                    .expect("validated dependency id")
                    .0
                    .to_owned()
            })
            .collect();
        Ok((id.clone(), scope, names))
    }

    pub(in crate::plugins) fn skills_locations(
        self,
        trust_project: bool,
    ) -> impl Iterator<Item = (PathBuf, Scope)> {
        skills_dir::locations(self.cwd, self.config, self.sources, trust_project)
    }

    pub(in crate::plugins) fn skills_dir_plugin_id(
        self,
        query: &str,
    ) -> Result<Option<(String, bool)>, String> {
        let name = match query.split_once('@') {
            None => query,
            Some((name, skills_dir::ORIGIN)) => name,
            _ => return Ok(None),
        };
        for (path, scope) in self.skills_locations(true) {
            let roots = skills_dir::directories(&path, scope, self.rules).map_err(|error| {
                format!(
                    "Cannot read the {} skills directory: {error}",
                    scope.label()
                )
            })?;
            if let Some(entry) = roots.into_iter().find_map(|root| {
                let (found, default) = LocalPlugin::manifest_activation(&root, self.rules).ok()?;
                found
                    .eq_ignore_ascii_case(name)
                    .then(|| (format!("{found}@{}", skills_dir::ORIGIN), default))
            }) {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    fn toggle_skills_dir_plugin(
        self,
        id: String,
        default: bool,
        requested: Option<WriteScope>,
        enabled: bool,
    ) -> Result<(String, WriteScope, Vec<String>), ToggleFailure> {
        let mut scope = WriteScope::User;
        if let Some(requested) = requested {
            scope = requested;
        } else {
            for candidate in WriteScope::ORDER {
                if candidate.selected_by(self.sources)
                    && self.read_scope(candidate)?["enabledPlugins"][&id].is_boolean()
                {
                    scope = candidate;
                    break;
                }
            }
        }
        self.change_setting(scope, "enabledPlugins", |entries| {
            if scope == WriteScope::User && enabled == default {
                entries.remove(&id);
            } else {
                entries.insert(id.clone(), json!(enabled));
            }
            Ok(())
        })?;
        Ok((id, scope, Vec::new()))
    }

    pub(in crate::plugins) fn disable_all(self, as_json: bool) -> Result<(), String> {
        let result = self.apply_disable_all().map(|count| match count {
            0 => "No enabled plugins to disable".into(),
            1 => "Disabled 1 plugin".into(),
            count => format!("Disabled {count} plugins"),
        });
        report("disable", as_json, &result, json!({"all":true}))
    }

    fn apply_disable_all(self) -> Result<usize, String> {
        let policy = self.marketplace_policy()?;
        let mut seen = BTreeSet::new();
        let mut plan = Vec::new();
        for scope in WriteScope::ORDER
            .into_iter()
            .filter(|scope| scope.selected_by(self.sources))
        {
            let settings = self.read_scope(scope)?;
            let Some(values) = settings["enabledPlugins"].as_object() else {
                continue;
            };
            let plugins: Vec<_> = values
                .iter()
                .filter_map(|(id, value)| {
                    let enabled = value.as_bool()?;
                    (seen.insert(id.clone()) && enabled && policy.plugin_state(id).is_none())
                        .then(|| id.clone())
                })
                .collect();
            if !plugins.is_empty() {
                plan.push((scope, plugins));
            }
        }
        for (index, (scope, plugins)) in plan.iter().enumerate() {
            if let Err(mut error) = self.flip_enabled(*scope, plugins, false) {
                for (scope, plugins) in plan[..index].iter().rev() {
                    if let Err(restore) = self.flip_enabled(*scope, plugins, true) {
                        error.push_str(&format!(
                            "; could not restore {} plugin settings: {restore}",
                            scope.record_scope().label(),
                        ));
                    }
                }
                return Err(error);
            }
        }
        Ok(plan.iter().map(|(_, plugins)| plugins.len()).sum())
    }

    fn flip_enabled(
        self,
        scope: WriteScope,
        plugins: &[String],
        enabled: bool,
    ) -> Result<(), String> {
        self.change_setting(scope, "enabledPlugins", |entries| {
            for id in plugins {
                let entry = entries
                    .get_mut(id)
                    .filter(|value| value.as_bool() == Some(!enabled))
                    .ok_or_else(|| {
                        io::Error::other(format!("Plugin {id} changed during update"))
                    })?;
                *entry = json!(enabled);
            }
            Ok(())
        })
    }
}

pub(super) fn check_disabled_dependents(
    id: &str,
    name: &str,
    reverse: &ReverseDependencies,
) -> Result<(), ToggleFailure> {
    let direct: Vec<_> = reverse
        .direct(id)
        .map(|id| id.split_once('@').map_or(id, |(name, _)| name))
        .collect();
    if direct.is_empty() {
        return Ok(());
    }
    let disable_first = reverse.disable_first(id);
    let commands = disable_first
        .iter()
        .map(String::as_str)
        .chain([id])
        .map(|id| format!("noa-code plugin disable {id}"))
        .collect::<Vec<_>>()
        .join(" && ");
    Err(ToggleFailure {
        message: format!(
            "{name} is still required by {}. Disable the dependent plugins first: {commands}",
            direct.join(", ")
        ),
        details: json!({"failureCode":"required_by_dependents","reverseDependents":direct,"disableFirst":disable_first}),
    })
}

pub(super) fn locked_plugin(id: &str) -> ToggleFailure {
    ToggleFailure {
        message: format!("Plugin {id:?} is locked by managed settings"),
        details: json!({"failureCode":"managed_policy"}),
    }
}
