use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, IsTerminal, Write};
use std::path::Path;

use serde_json::{Value, json};

use super::remove::{optional_map, plugin_records};
use super::{
    INSTALLED, Installation, Store, WriteScope, marketplace_document, marketplace_entry, plugin_id,
    tui, update_settings_file,
};
use crate::plugins::{dependencies::Dependency, installed_plugin};

struct ScopedRecord<'a> {
    install: Installation,
    record: &'a Value,
    index: usize,
}

#[derive(PartialEq)]
struct Orphan {
    id: String,
    version: String,
    record: Value,
    index: usize,
}

struct PrunePlan {
    orphans: Vec<Orphan>,
    auto_installed: usize,
}

impl Store<'_> {
    pub(super) fn orphan_notice(self, scope: WriteScope) -> Option<String> {
        let plan = self.prune_plan(scope).ok()?;
        let count = plan.orphans.len();
        if count == 0 {
            return None;
        }
        let noun = if count == 1 {
            "dependency"
        } else {
            "dependencies"
        };
        let names = plan
            .orphans
            .iter()
            .map(|orphan| plugin_id(&orphan.id).expect("validated orphan ID").0)
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "{count} auto-installed {noun} no longer needed: {names}. Run `noa-code plugin prune{}` to remove.",
            scope_flag(scope),
        ))
    }

    pub(in crate::plugins) fn prune(
        self,
        scope: WriteScope,
        dry_run: bool,
        yes: bool,
    ) -> Result<(), String> {
        if yes && !dry_run {
            let _lock = self.lock_mutations()?;
            let plan = self.prune_plan(scope)?;
            return self.remove_orphans(scope, plan);
        }
        let plan = self.prune_plan(scope)?;
        if plan.orphans.is_empty() {
            plan.show_empty(scope);
            return Ok(());
        }
        let count = plan.orphans.len();
        let noun = plugin_noun(count);
        println!(
            "{count} auto-installed {noun} no longer needed at {} scope:",
            scope.record_scope().label()
        );
        for orphan in &plan.orphans {
            println!(
                "  {} ({})",
                tui::safe_text(&orphan.id),
                tui::safe_text(&orphan.version)
            );
        }
        if dry_run {
            println!("(dry run — nothing removed)");
            return Ok(());
        }
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            println!(
                "Not a TTY — run `noa-code plugin prune{} -y` to remove.",
                scope_flag(scope)
            );
            return Ok(());
        }
        print!("Remove? [y/N] ");
        io::stdout().flush().map_err(|error| error.to_string())?;
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .map_err(|error| error.to_string())?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Ok(());
        }
        let _lock = self.lock_mutations()?;
        let current = self.prune_plan(scope)?;
        if plan.orphans != current.orphans {
            return Err(
                "Installed plugins changed while waiting for confirmation. Run plugin prune again."
                    .into(),
            );
        }
        self.remove_orphans(scope, current)
    }

    fn prune_plan(self, scope: WriteScope) -> Result<PrunePlan, String> {
        let installed = self.installations()?;
        let mut scoped = BTreeMap::new();
        for (id, records) in &installed {
            let records = records
                .as_array()
                .ok_or("Expected an array of plugin installations")?;
            for (index, record) in records.iter().enumerate() {
                if record["scope"] != scope.record_scope().label() {
                    continue;
                }
                let install = Installation::parse(record)
                    .ok_or_else(|| format!("Cannot read the installed plugin record for {id}"))?;
                if install.applies(self.cwd, self.sources)
                    && scoped
                        .insert(
                            id.as_str(),
                            ScopedRecord {
                                install,
                                record,
                                index,
                            },
                        )
                        .is_some()
                {
                    return Err(format!(
                        "Multiple installations of {id} at the requested scope"
                    ));
                }
            }
        }
        let auto_installed = scoped
            .values()
            .filter(|node| node.record["auto"] == true)
            .count();
        if auto_installed == 0 {
            return Ok(PrunePlan {
                orphans: Vec::new(),
                auto_installed,
            });
        }
        let root = self
            .registry_root()?
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let markets = self.catalog()?;
        let policy = self.marketplace_policy()?;
        let mut manifests = BTreeMap::new();
        let mut required = BTreeSet::new();
        let mut pending: Vec<_> = scoped
            .iter()
            .filter(|(id, node)| {
                node.record["auto"] != true || policy.plugin_state(id) == Some(true)
            })
            .map(|(id, _)| *id)
            .collect();
        while let Some(id) = pending.pop() {
            if !required.insert(id) {
                continue;
            }
            let (name, market) =
                plugin_id(id).ok_or_else(|| format!("Invalid installed plugin ID {id}"))?;
            let registration = markets
                .get(market)
                .ok_or_else(|| format!("Marketplace {market} not found"))?;
            let (plugin, _) = installed_plugin(
                (&root, self.cwd),
                id,
                &scoped[id].install,
                &markets,
                self.rules,
            )
            .map_err(|error| format!("Cannot check dependencies of {id}: {error}"))?;
            if !manifests.contains_key(market) {
                let document = marketplace_document(&root, registration, self.rules)?;
                manifests.insert(market, document);
            }
            let entry = manifests
                .get(market)
                .and_then(Option::as_ref)
                .and_then(|document| marketplace_entry(&document.manifest, name).ok())
                .and_then(|entry| entry.get("dependencies"));
            let dependencies = Dependency::declared(entry, plugin.dependencies(), market)
                .map_err(|error| format!("Cannot check dependencies of {id}: {error}"))?;
            pending.extend(dependencies.iter().filter_map(|dependency| {
                scoped
                    .get_key_value(dependency.id.as_str())
                    .map(|(id, _)| *id)
            }));
        }
        let orphans = scoped
            .into_iter()
            .filter(|(id, node)| node.record["auto"] == true && !required.contains(id))
            .map(|(id, node)| {
                plugin_id(id).ok_or_else(|| format!("Invalid installed plugin ID {id}"))?;
                Ok(Orphan {
                    id: id.into(),
                    version: node.install.version,
                    record: node.record.clone(),
                    index: node.index,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(PrunePlan {
            orphans,
            auto_installed,
        })
    }

    fn remove_orphans(self, scope: WriteScope, plan: PrunePlan) -> Result<(), String> {
        if plan.orphans.is_empty() {
            plan.show_empty(scope);
            return Ok(());
        }
        let root = self.registry_root()?;
        edit_records(&root, &plan.orphans, false)
            .map_err(|error| format!("Cannot remove dependency registrations: {error}"))?;
        if let Err(error) = self.change_scope(scope, |settings| {
            if let Some(enabled) = optional_map(settings, "enabledPlugins")? {
                for orphan in &plan.orphans {
                    enabled.remove(&orphan.id);
                }
            }
            Ok(())
        }) {
            return match edit_records(&root, &plan.orphans, true) {
                Ok(()) => Err(error),
                Err(rollback) => Err(format!(
                    "{error}. Cannot restore dependency registrations: {rollback}"
                )),
            };
        }
        let mut names = Vec::new();
        let mut notices = Vec::new();
        for orphan in &plan.orphans {
            let name = plugin_id(&orphan.id).expect("validated orphan ID").0;
            names.push(name);
            notices.extend(self.cleanup_plugin(&root, &orphan.id, false).notices);
        }
        println!(
            "Removed {} auto-installed {}: {}",
            names.len(),
            plugin_noun(names.len()),
            names.join(", ")
        );
        for notice in notices {
            eprintln!("{}", tui::safe_text(&notice));
        }
        Ok(())
    }
}

impl PrunePlan {
    fn show_empty(&self, scope: WriteScope) {
        let label = scope.record_scope().label();
        if self.auto_installed == 0 {
            println!("Nothing to prune (no auto-installed plugins at {label} scope).");
        } else {
            println!(
                "Nothing to prune ({} auto-installed {} at {label} scope, all still needed).",
                self.auto_installed,
                plugin_noun(self.auto_installed)
            );
        }
    }
}

fn edit_records(root: &Path, orphans: &[Orphan], restore: bool) -> io::Result<()> {
    update_settings_file(root, INSTALLED, |registry| {
        let installs = plugin_records(registry)?;
        for orphan in orphans {
            if restore {
                let records = installs
                    .entry(orphan.id.clone())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .ok_or_else(|| io::Error::other("Expected an array of installations"))?;
                if records.iter().any(|record| {
                    record["scope"] == orphan.record["scope"]
                        && record["projectPath"] == orphan.record["projectPath"]
                }) {
                    return Err(io::Error::other("Plugin registration changed during prune"));
                }
                records.insert(orphan.index.min(records.len()), orphan.record.clone());
            } else {
                let records = installs
                    .get_mut(&orphan.id)
                    .and_then(Value::as_array_mut)
                    .ok_or_else(|| io::Error::other("Plugin registration changed during prune"))?;
                let index = records
                    .iter()
                    .position(|record| record == &orphan.record)
                    .ok_or_else(|| io::Error::other("Plugin registration changed during prune"))?;
                records.remove(index);
                if records.is_empty() {
                    installs.remove(&orphan.id);
                }
            }
        }
        Ok(())
    })
}

fn plugin_noun(count: usize) -> &'static str {
    if count == 1 { "plugin" } else { "plugins" }
}

fn scope_flag(scope: WriteScope) -> String {
    if scope == WriteScope::User {
        String::new()
    } else {
        format!(" --scope {}", scope.record_scope().label())
    }
}
