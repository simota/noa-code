use std::collections::BTreeMap;
use std::sync::Arc;

use noa_code_agent::InstructionSources;
use noa_code_tools::SkillMarketplacePolicy;
use serde_json::{Map, Value};

use super::marketplaces::{MarketplacePolicy, canonical_local_path};
use super::{MarketplaceDeclaration, PluginPolicy};

fn same_marketplace_source(declared: &Value, registered: &Value) -> bool {
    if declared == registered {
        return true;
    }
    if matches!(declared["source"].as_str(), Some("directory" | "file"))
        && declared["source"] == registered["source"]
    {
        return canonical_local_path(declared)
            .zip(canonical_local_path(registered))
            .is_some_and(|(left, right)| left == right);
    }
    false
}

pub(super) fn collect_marketplace_declarations(
    target: &mut BTreeMap<String, MarketplaceDeclaration>,
    layer: &Map<String, Value>,
) {
    if let Some(entries) = layer
        .get("extraKnownMarketplaces")
        .or_else(|| layer.get("additionalMarketplaces"))
        .and_then(Value::as_object)
    {
        target.extend(entries.iter().filter_map(|(name, entry)| {
            let source = entry.get("source")?;
            source.get("source")?.as_str()?;
            Some((
                name.clone(),
                MarketplaceDeclaration {
                    source: source.clone(),
                    auto_update: entry.get("autoUpdate").and_then(Value::as_bool),
                },
            ))
        }));
    }
}

impl PluginPolicy {
    pub(super) fn skill_marketplace_policy(&self) -> Arc<SkillMarketplacePolicy> {
        let mut policy = MarketplacePolicy::default();
        let mut declarations = BTreeMap::new();
        for layer in self.admin_layers() {
            policy.add(layer);
            collect_marketplace_declarations(&mut declarations, layer);
        }
        let declarations: BTreeMap<_, _> = declarations
            .into_iter()
            .map(|(name, declaration)| {
                let canonical = canonical_local_path(&declaration.source);
                (name, (declaration.source, canonical))
            })
            .collect();
        Arc::new(move |name, source, canonical| {
            policy.source_restriction(source, canonical).is_none()
                && (declarations.get(name).is_some_and(|(expected, path)| {
                    expected == source
                        && path.as_deref() == canonical
                        && (!matches!(source["source"].as_str(), Some("file" | "directory"))
                            || canonical.is_some())
                }) || policy.explicitly_allows_skill_grants(source, canonical)
                    || crate::plugins::official_skill_marketplace(name, source))
        })
    }

    pub(crate) fn plugin_state(&self, id: &str) -> Option<bool> {
        self.enabled_plugins.get(id).copied()
    }

    pub(crate) fn plugin_options(&self, id: &str) -> Option<&Map<String, Value>> {
        self.plugin_configs.get(id)
    }

    pub(crate) fn declared_marketplaces(&self) -> &BTreeMap<String, MarketplaceDeclaration> {
        &self.declared_marketplaces
    }

    pub(crate) fn allows_plugin_suggestions(
        &self,
        marketplace: &str,
        registration: &Value,
    ) -> bool {
        if !self.suggestion_marketplaces.contains(marketplace) {
            return false;
        }
        if self
            .check_marketplace(marketplace, Some(registration))
            .is_err()
        {
            return false;
        }
        let source = &registration["source"];
        if crate::plugins::is_official_anthropic_marketplace(marketplace, source) {
            return true;
        }
        if let Some(declared) = self.declared_marketplaces.get(marketplace)
            && same_marketplace_source(&declared.source, source)
        {
            return true;
        }
        self.marketplaces.matches_strict_allowlist(source)
    }

    pub(crate) fn sideload_flags_disabled(&self) -> bool {
        self.disable_sideload_flags
    }

    pub(crate) fn plugin_states(&self) -> impl Iterator<Item = (&str, bool)> {
        self.enabled_plugins
            .iter()
            .map(|(id, enabled)| (id.as_str(), *enabled))
    }

    pub(crate) fn renamed_plugins(&self) -> &BTreeMap<String, Option<String>> {
        &self.renamed_plugins
    }

    pub(crate) fn with_plugin_renames(&self, renames: BTreeMap<String, Option<String>>) -> Self {
        let mut resolved = self.clone();
        let mut inherited = BTreeMap::new();
        for (old, new) in &renames {
            let Some(enabled) = self.plugin_state(old) else {
                continue;
            };
            resolved.enabled_plugins.insert(old.clone(), false);
            if let Some(new) = new
                && self.plugin_state(new).is_none()
            {
                inherited
                    .entry(new.clone())
                    .and_modify(|value| *value &= enabled)
                    .or_insert(enabled);
            }
        }
        resolved.enabled_plugins.extend(inherited);
        for (old, new) in &renames {
            if let Some(new) = new
                && self.plugin_state(old) == Some(true)
                && resolved.plugin_state(new) == Some(true)
                && let Some(options) = self.plugin_options(old)
            {
                let target = resolved.plugin_configs.entry(new.clone()).or_default();
                for (key, value) in options {
                    target.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
        }
        resolved.renamed_plugins = renames;
        resolved
    }

    pub(crate) fn locks_plugin_name(&self, name: &str) -> bool {
        let prefix = format!("{name}@");
        self.enabled_plugins
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(id, _)| id.starts_with(&prefix))
    }

    pub(crate) fn allows_skills_directory(&self) -> bool {
        self.marketplace_restriction(Some(&serde_json::json!({"source":"skills-dir"})))
            .is_none()
            && !self.global_customization_lock
            && self.locked_customization.is_empty()
    }

    pub(crate) fn marketplace_restriction(&self, source: Option<&Value>) -> Option<&'static str> {
        self.marketplaces.restriction(source)
    }

    pub(crate) fn check_marketplace(
        &self,
        name: &str,
        registration: Option<&Value>,
    ) -> Result<(), String> {
        let declared = self.declared_marketplaces.get(name);
        if let Some(reason) = self.marketplace_restriction(
            declared
                .map(|entry| &entry.source)
                .or_else(|| registration.and_then(|record| record.get("source"))),
        ) {
            return Err(format!("Marketplace {name:?} {reason}"));
        }
        if declared.is_some() && registration.is_none() {
            return Err(format!(
                "Marketplace {name:?} has not been registered from its managed settings source"
            ));
        }
        Ok(())
    }

    pub(crate) fn adopted_skill_sources(
        &self,
        sources: InstructionSources,
        trust_project: bool,
    ) -> (bool, bool) {
        let allowed = self.allows_skills_directory();
        (
            allowed && sources.user,
            allowed && sources.project && trust_project,
        )
    }
}
