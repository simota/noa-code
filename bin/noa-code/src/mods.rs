use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use noa_code_mods::{ModSpec, Runtime, Tier};
use noa_code_tools::LocalPlugin;
use serde_json::{Value, json};

use crate::model_diagnostics::{LogLevel, ModelDiagnostics};
use crate::settings::Settings;

pub(crate) const PREPEND_PLUGINS: &str = "prependPlugins";
pub(crate) const APPEND_PLUGINS: &str = "appendPlugins";
const BUILT_IN_GUARD: &str = "sec-default@builtin";
const RENDER_WAIT: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModOrder {
    pub(crate) managed: bool,
    pub(crate) prepend: Vec<String>,
    pub(crate) append: Vec<String>,
}

impl ModOrder {
    pub(crate) fn lists(layer: &serde_json::Map<String, Value>, key: &str) -> Option<Vec<String>> {
        Some(
            layer
                .get(key)?
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        )
    }

    fn lists_id(&self, id: &str) -> bool {
        self.prepend
            .iter()
            .chain(&self.append)
            .any(|listed| listed == id)
    }
}

pub(crate) struct Candidate {
    pub(crate) id: String,
    pub(crate) organization: bool,
}

pub(crate) fn arrange(
    candidates: &[Candidate],
    order: &ModOrder,
) -> (Vec<(usize, Tier)>, Vec<String>) {
    let eligible = |candidate: &Candidate| !order.managed || candidate.organization;
    let mut notes = Vec::new();
    let mut find = |key: &str, id: &String| {
        let found = candidates
            .iter()
            .position(|candidate| &candidate.id == id && eligible(candidate));
        if found.is_none() {
            let owner = if order.managed {
                "managed plugin"
            } else {
                "plugin"
            };
            notes.push(format!(
                "{key} names {id}, which is not an enabled {owner} with a hooks module; skipped"
            ));
        }
        found
    };
    let prepended: Vec<usize> = order
        .prepend
        .iter()
        .filter(|id| *id != BUILT_IN_GUARD)
        .filter_map(|id| find(PREPEND_PLUGINS, id))
        .collect();
    let appended: Vec<usize> = order
        .append
        .iter()
        .filter_map(|id| find(APPEND_PLUGINS, id))
        .filter(|index| !prepended.contains(index))
        .collect();
    let mut sequence: Vec<(usize, Tier)> = Vec::new();
    let mut place = |index: usize, tier: Tier| {
        if !sequence.iter().any(|(placed, _)| *placed == index) {
            sequence.push((index, tier));
        }
    };
    for &index in &prepended {
        place(index, Tier::Prepend);
    }
    for (index, candidate) in candidates.iter().enumerate() {
        if candidate.organization && !appended.contains(&index) {
            place(index, Tier::Prepend);
        }
    }
    for index in 0..candidates.len() {
        if !appended.contains(&index) {
            place(index, Tier::User);
        }
    }
    for index in appended {
        place(index, Tier::Append);
    }
    (sequence, notes)
}

#[derive(Default)]
struct ModLog {
    pending: Mutex<Vec<String>>,
    diagnostics: OnceLock<ModelDiagnostics>,
}

impl ModLog {
    fn write(&self, line: &str) {
        match self.diagnostics.get() {
            Some(diagnostics) => diagnostics.log(LogLevel::Debug, "mods", || line.to_owned()),
            None => self.pending.lock().expect("mod log").push(line.to_owned()),
        }
    }
}

struct ModHost {
    log: Arc<ModLog>,
    stale: Arc<AtomicBool>,
}

impl noa_code_mods::Host for ModHost {
    fn call(&mut self, _plugin: &str, method: &str, arguments: Value) -> Result<Value, String> {
        match method {
            "ui.invalidate" => {
                if arguments["event"] == "ui.render" {
                    self.stale.store(true, Ordering::Relaxed);
                }
                Ok(Value::Null)
            }
            _ => Err("this mods API method is not available in noa-code".into()),
        }
    }

    fn debug(&mut self, line: &str) {
        self.log.write(line);
    }
}

pub(crate) enum Submitted {
    Kept(String),
    Dropped(String),
}

pub(crate) struct Mods {
    runtime: Runtime,
    log: Arc<ModLog>,
    renderers: Vec<String>,
    stale: Arc<AtomicBool>,
    band: Mutex<Option<(usize, bool, Vec<Value>)>>,
}

impl Default for Mods {
    fn default() -> Self {
        Self {
            runtime: Runtime::empty(),
            log: Arc::default(),
            renderers: Vec::new(),
            stale: Arc::default(),
            band: Mutex::new(None),
        }
    }
}

impl Mods {
    pub(crate) fn start(plugins: &[LocalPlugin], settings: &Settings) -> (Self, Vec<String>) {
        let log = Arc::new(ModLog::default());
        let order = settings.mod_order();
        let installed_stopped = settings.bare()
            || settings.safe_mode()
            || settings.directories.managed_hooks_disabled();
        let mods: Vec<&LocalPlugin> = plugins
            .iter()
            .filter(|plugin| !installed_stopped && !plugin.mod_modules().is_empty())
            .collect();
        let candidates: Vec<Candidate> = mods
            .iter()
            .map(|plugin| {
                let id = plugin.id().unwrap_or_else(|| plugin.name()).to_owned();
                let organization = organization(plugin, &id, settings, &order);
                if !organization && settings.managed_plugins.plugin_state(&id) == Some(true) {
                    log.write(&format!(
                        "{id} is enabled by managed settings, but its marketplace is not a managed directory marketplace that loads it in place and no ordering key lists it; it runs among users' mods"
                    ));
                }
                Candidate { id, organization }
            })
            .collect();
        let (sequence, notes) = arrange(&candidates, &order);
        for note in &notes {
            log.write(note);
        }
        let specs: Vec<ModSpec> = sequence
            .into_iter()
            .map(|(index, tier)| {
                let plugin = mods[index];
                ModSpec {
                    id: candidates[index].id.clone(),
                    name: plugin.name().to_owned(),
                    tier,
                    root: plugin.root().to_owned(),
                    module: plugin.mod_modules()[0].clone(),
                    source: None,
                    options: Value::Object(plugin.user_config_values().clone()),
                }
            })
            .collect();
        let stale = Arc::new(AtomicBool::new(false));
        let names: Vec<(String, String)> = specs
            .iter()
            .map(|spec| (spec.id.clone(), spec.name.clone()))
            .collect();
        let (runtime, report) = Runtime::start(
            specs,
            Box::new(ModHost {
                log: log.clone(),
                stale: stale.clone(),
            }),
        );
        let renderers = report
            .loaded
            .iter()
            .filter(|loaded| loaded.events.iter().any(|event| event == "ui.render"))
            .filter_map(|loaded| {
                names
                    .iter()
                    .find(|(id, _)| *id == loaded.id)
                    .map(|(_, name)| name.clone())
            })
            .collect();
        let errors = report
            .failures
            .into_iter()
            .map(|failure| format!("{}: hooks module: {}", failure.id, failure.error))
            .collect();
        (
            Self {
                runtime,
                log,
                renderers,
                stale,
                band: Mutex::new(None),
            },
            errors,
        )
    }

    pub(crate) fn attach_diagnostics(&self, diagnostics: &ModelDiagnostics) {
        if self.log.diagnostics.set(diagnostics.clone()).is_ok() {
            for line in std::mem::take(&mut *self.log.pending.lock().expect("mod log")) {
                diagnostics.log(LogLevel::Debug, "mods", || line);
            }
        }
    }

    pub(crate) fn handles(&self, event: &str) -> bool {
        self.runtime.handles(event)
    }

    pub(crate) fn band(&self, columns: usize, rows: usize, working: bool) -> Vec<Value> {
        if self.renderers.is_empty() {
            return Vec::new();
        }
        let mut band = self.band.lock().expect("mod band");
        if !self.stale.swap(false, Ordering::Relaxed)
            && let Some((width, was_working, trees)) = band.as_ref()
            && *width == columns
            && *was_working == working
        {
            return trees.clone();
        }
        let mut trees = Vec::new();
        for name in &self.renderers {
            let event = json!({
                "component": "AbovePrompt",
                "surface": "terminal",
                "requestId": format!("{name}:AbovePrompt"),
                "props": {
                    "plugin": name,
                    "hasSurvey": false,
                    "isCollapsed": false,
                    "isWorking": working,
                    "maxRows": rows,
                    "bodyColumns": columns,
                },
            });
            let pending =
                self.runtime
                    .emit_to(name, "ui.render", event, json!({ "type": "engine" }));
            let Some(outcome) = pending.wait_for(RENDER_WAIT) else {
                self.log.write(&format!(
                    "{name}: ui.render (AbovePrompt) took longer than {} ms; drew nothing",
                    RENDER_WAIT.as_millis()
                ));
                continue;
            };
            if !outcome.result.is_null() && outcome.result["type"] != "engine" {
                trees.push(outcome.result);
            }
        }
        *band = Some((columns, working, trees.clone()));
        trees
    }

    pub(crate) async fn submit_prompt(&self, text: &str) -> Submitted {
        let pending = self
            .runtime
            .emit("prompt.submit", json!({ "text": text }), json!({}));
        let outcome = tokio::task::spawn_blocking(move || pending.wait())
            .await
            .expect("the mod dispatch task");
        match outcome.passed {
            Some(event) => Submitted::Kept(
                event["text"]
                    .as_str()
                    .map_or_else(|| text.to_owned(), str::to_owned),
            ),
            None => Submitted::Dropped(
                outcome.result["drop"]
                    .as_str()
                    .unwrap_or("a mod answered the prompt")
                    .to_owned(),
            ),
        }
    }
}

fn organization(plugin: &LocalPlugin, id: &str, settings: &Settings, order: &ModOrder) -> bool {
    if !order.managed || settings.managed_plugins.plugin_state(id) != Some(true) {
        return false;
    }
    let Some(declared) = id
        .split_once('@')
        .and_then(|(_, market)| settings.managed_plugins.declared_marketplaces().get(market))
    else {
        return false;
    };
    let in_place = declared.source["source"] == "directory"
        && declared.source["path"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .and_then(|path| path.canonicalize().ok())
            .is_some_and(|directory| plugin.root().starts_with(directory));
    in_place || order.lists_id(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates(entries: &[(&str, bool)]) -> Vec<Candidate> {
        entries
            .iter()
            .map(|(id, organization)| Candidate {
                id: (*id).into(),
                organization: *organization,
            })
            .collect()
    }

    fn tiers(candidates: &[Candidate], order: &ModOrder) -> Vec<(String, Tier)> {
        arrange(candidates, order)
            .0
            .into_iter()
            .map(|(index, tier)| (candidates[index].id.clone(), tier))
            .collect()
    }

    #[test]
    fn managed_lists_order_organization_mods_around_users_mods() {
        let candidates = candidates(&[
            ("user-one@market", false),
            ("audit@acme", true),
            ("guard@acme", true),
            ("other@acme", true),
            ("user-two@market", false),
        ]);
        let order = ModOrder {
            managed: true,
            prepend: vec!["guard@acme".into(), BUILT_IN_GUARD.into()],
            append: vec!["audit@acme".into(), "guard@acme".into()],
        };
        assert_eq!(
            tiers(&candidates, &order),
            [
                ("guard@acme".into(), Tier::Prepend),
                ("other@acme".into(), Tier::Prepend),
                ("user-one@market".into(), Tier::User),
                ("user-two@market".into(), Tier::User),
                ("audit@acme".into(), Tier::Append),
            ]
        );
    }

    #[test]
    fn managed_lists_skip_users_mods_and_unknown_ids() {
        let candidates = candidates(&[("mine@market", false), ("team@acme", true)]);
        let order = ModOrder {
            managed: true,
            prepend: vec!["mine@market".into()],
            append: vec!["missing@acme".into()],
        };
        let (_, notes) = arrange(&candidates, &order);
        assert_eq!(
            tiers(&candidates, &order),
            [
                ("team@acme".into(), Tier::Prepend),
                ("mine@market".into(), Tier::User),
            ]
        );
        assert_eq!(
            notes,
            [
                "prependPlugins names mine@market, which is not an enabled managed plugin with a hooks module; skipped",
                "appendPlugins names missing@acme, which is not an enabled managed plugin with a hooks module; skipped",
            ]
        );
    }

    fn tagging_mod(root: &Path, name: &str) {
        std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(root.join("hooks")).unwrap();
        std::fs::write(
            root.join(".claude-plugin/plugin.json"),
            json!({ "name": name }).to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join("hooks/hooks.json"),
            json!({ "modules": ["./register.js"] }).to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join("hooks/register.js"),
            format!(
                "export function register(on) {{\n  on('prompt.submit', async ($, e, next) => next({{ ...e, text: e.text + ' {name}' }}))\n}}\n"
            ),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn managed_ordering_keys_place_organization_mods_around_users_mods() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let config = cwd.join("config");
        let managed = cwd.join("managed");
        let market = cwd.join("market");
        let mine = cwd.join("mine");
        for name in ["guard", "audit", "extra"] {
            tagging_mod(&market.join(name), name);
        }
        tagging_mod(&mine, "mine");
        std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(
            market.join(".claude-plugin/marketplace.json"),
            json!({"name":"acme","plugins":[
                {"name":"guard","source":"./guard"},
                {"name":"audit","source":"./audit"},
                {"name":"extra","source":"./extra"},
            ]})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            config.join("settings.json"),
            json!({"prependPlugins":["mine@inline"]}).to_string(),
        )
        .unwrap();
        std::fs::write(
            managed.join("managed-settings.json"),
            json!({
                "extraKnownMarketplaces":{"acme":{"source":{"source":"directory","path":market}}},
                "enabledPlugins":{"guard@acme":true,"audit@acme":true,"extra@acme":true},
                "prependPlugins":["guard@acme","sec-default@builtin"],
                "appendPlugins":["audit@acme"],
            })
            .to_string(),
        )
        .unwrap();
        let policy = crate::settings::managed::PluginPolicy::read(&managed).unwrap();
        let sources = noa_code_agent::InstructionSources::ALL;
        let settings = Settings::load_for_launch(
            cwd,
            Some(&config),
            sources,
            None,
            policy,
            crate::settings::LaunchMode::default(),
        )
        .unwrap();
        let installed = crate::plugins::Catalog::reconcile_managed_plugins(
            cwd,
            Some(&config),
            sources,
            &settings,
            &settings.permissions,
        )
        .await;
        assert!(installed.errors.is_empty(), "{:?}", installed.errors);
        let catalog = crate::plugins::Catalog::discover(
            cwd,
            Some(&config),
            sources,
            std::slice::from_ref(&mine),
            &settings,
            &settings.permissions,
            false,
        );
        assert!(catalog.errors.is_empty(), "{:?}", catalog.errors);
        let (mods, errors) = Mods::start(&catalog.active, &settings);
        assert!(errors.is_empty(), "{errors:?}");
        let Submitted::Kept(text) = mods.submit_prompt("go").await else {
            panic!("the prompt was dropped");
        };
        assert_eq!(text, "go guard extra mine audit");
    }

    #[test]
    fn user_lists_order_the_users_own_mods() {
        let candidates = candidates(&[
            ("a@inline", false),
            ("b@inline", false),
            ("c@inline", false),
        ]);
        let order = ModOrder {
            managed: false,
            prepend: vec!["c@inline".into()],
            append: vec!["a@inline".into()],
        };
        assert_eq!(
            tiers(&candidates, &order),
            [
                ("c@inline".into(), Tier::Prepend),
                ("b@inline".into(), Tier::User),
                ("a@inline".into(), Tier::Append),
            ]
        );
    }
}
