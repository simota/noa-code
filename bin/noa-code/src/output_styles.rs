use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use noa_code_agent::{InstructionSources, OutputStylePrompt, SystemPromptUpdate};
use noa_code_tools::{LocalPlugin, PermissionRules, frontmatter, project_root, scalar_field};
use serde_json::json;

use crate::settings::{self, ConfigFiles, LocalSettings};
use crate::tui;

const BUILTINS: [(&str, &str, &str); 5] = [
    ("default", "", ""),
    (
        "Proactive",
        "Work through routine decisions without interruption.",
        "Start work promptly and make reasonable assumptions for routine choices. Use plan mode only when requested. Ask before deleting data or changing a shared or production system, and follow the active tool permissions.",
    ),
    (
        "Concise",
        "Lead with the result and keep routine answers brief.",
        "Lead with the answer or result. Skip routine narration and recaps. Usually answer simple questions in one to three sentences. Keep details the user requests and information they need to act safely or understand a failure.",
    ),
    (
        "Explanatory",
        "Explain implementation choices and patterns in the codebase.",
        "Complete the requested work and add short blocks labeled Insight. Each block should give two or three specific points about the design trade-offs, implementation choices, or conventions behind the code.",
    ),
    (
        "Learning",
        "Explain your work and invite the user to implement a small part.",
        "Handle routine work and give brief Insight blocks explaining implementation choices. When a small, meaningful design choice is suitable for practice, leave the user a focused TODO(human), give the file, task and constraints under Learn by Doing, and wait for their contribution.",
    ),
];

struct Style {
    name: String,
    description: String,
    prompt: Option<OutputStylePrompt>,
    forced: bool,
}

struct State {
    selected: String,
    configured: Option<String>,
    custom: Vec<Style>,
    plugins: Vec<Style>,
}

pub(crate) struct Styles<'a> {
    cwd: &'a Path,
    rules: &'a PermissionRules,
    system: &'a RwLock<SystemPromptUpdate>,
    local_enabled: bool,
    custom_sources: Vec<(PathBuf, PathBuf)>,
    catalog: Catalog,
}

#[derive(Clone)]
pub(crate) struct Catalog {
    defaults: Arc<[Style]>,
    state: Arc<RwLock<State>>,
    settings: Option<ConfigFiles>,
}

impl<'a> Styles<'a> {
    pub fn load(
        cwd: &'a Path,
        config: Option<&Path>,
        (sources, trust_workspace): (InstructionSources, bool),
        plugins: &[LocalPlugin],
        selected: Option<&str>,
        rules: &'a PermissionRules,
        system: &'a RwLock<SystemPromptUpdate>,
    ) -> Self {
        let defaults: Vec<_> = BUILTINS
            .into_iter()
            .map(|(name, description, instructions)| Style {
                name: name.into(),
                description: description.into(),
                prompt: (!instructions.is_empty()).then(|| OutputStylePrompt {
                    instructions: instructions.into(),
                    keep_coding_instructions: true,
                }),
                forced: false,
            })
            .collect();
        let mut custom_sources = Vec::new();
        if sources.user
            && let Some(config) = config
        {
            custom_sources.push((config.join("output-styles"), config.to_owned()));
        }
        if sources.project && trust_workspace {
            let root = project_root(cwd);
            let directories: Vec<_> = cwd
                .ancestors()
                .take_while(|dir| dir.starts_with(root))
                .collect();
            for directory in directories.into_iter().rev() {
                custom_sources.push((directory.join(".claude/output-styles"), root.to_owned()));
            }
        }
        let custom = custom_styles(&custom_sources, &defaults, rules);
        let styles = Self {
            cwd,
            rules,
            system,
            local_enabled: sources.local,
            custom_sources,
            catalog: Catalog {
                defaults: defaults.into(),
                state: Arc::new(RwLock::new(State {
                    selected: selected.unwrap_or("default").to_owned(),
                    configured: selected.map(str::to_owned),
                    custom,
                    plugins: plugin_styles(plugins, rules),
                })),
                settings: None,
            },
        };
        styles.apply(&styles.catalog.state.read().expect("output style selection"));
        styles
    }

    pub(crate) fn with_live_settings(mut self, settings: Option<ConfigFiles>) -> Self {
        self.catalog.settings = settings;
        self
    }

    pub(crate) fn catalog(&self) -> Catalog {
        self.catalog.clone()
    }

    pub(crate) fn apply_live_settings(&self) -> String {
        let mut state = self.catalog.state.write().expect("output style selection");
        if let Some(configured) = self.catalog.changed(&state) {
            state.selected = configured.as_deref().unwrap_or("default").to_owned();
            state.configured = configured;
            self.apply(&state);
        }
        self.catalog.name(&state, &state.selected).to_owned()
    }

    pub fn reload_plugins(&self, plugins: &[LocalPlugin]) {
        let loaded = plugin_styles(plugins, self.rules);
        let mut state = self.catalog.state.write().expect("output style selection");
        state.plugins = loaded;
        self.apply(&state);
    }

    pub fn reload_custom(&self) {
        let custom = custom_styles(&self.custom_sources, &self.catalog.defaults, self.rules);
        let mut state = self.catalog.state.write().expect("output style selection");
        state.custom = custom;
        self.apply(&state);
    }

    pub(crate) fn update_sdk_style(
        &self,
        saved: String,
        override_style: Option<String>,
    ) -> Result<(), String> {
        let mut state = self.catalog.state.write().expect("output style selection");
        self.save(&saved)?;
        self.apply_saved(&mut state, override_style.unwrap_or(saved));
        Ok(())
    }

    fn apply_saved(&self, state: &mut State, selected: String) {
        state.selected = if let Some(configured) = self.catalog.configured() {
            let current = configured.as_deref().unwrap_or("default").to_owned();
            state.configured = configured;
            current
        } else {
            selected
        };
        self.apply(state);
    }

    fn apply(&self, state: &State) {
        self.system
            .write()
            .expect("system prompt update")
            .output_style = self.catalog.active(state).prompt.clone();
    }

    pub fn snapshot(&self) -> (String, Vec<String>) {
        self.catalog.snapshot()
    }

    pub fn active_name(&self) -> String {
        let state = self.catalog.state.read().expect("output style selection");
        self.catalog.active(&state).name.clone()
    }

    pub fn choose(&self) -> std::io::Result<Option<String>> {
        self.apply_live_settings();
        let (_, names) = self.snapshot();
        let active = self.active_name();
        let labels: Vec<_> = names.iter().map(|name| tui::safe_text(name)).collect();
        let options: Vec<_> = labels.iter().map(|label| (label.as_str(), false)).collect();
        let selected = names.iter().position(|name| name == &active).unwrap_or(0);
        Ok(tui::select_menu_item_at(
            "Output style · Enter selects · Esc cancels",
            &options,
            false,
            selected,
        )?
        .map(|(index, _)| self.select(&names[index])))
    }

    pub fn notice(&self, text: &str) -> Option<String> {
        let argument = command(text)?;
        if argument.is_empty() {
            let state = self.catalog.state.read().expect("output style selection");
            let configured = self.catalog.changed(&state);
            let current = self.catalog.name(&state, preference(&state, &configured));
            let mut report = format!(
                "Output style: {}\n\nAvailable styles:",
                tui::safe_text(current)
            );
            for style in self.catalog.entries(&state) {
                report.push_str("\n- ");
                report.push_str(&tui::safe_text(&style.name));
                if style.name == current {
                    report.push_str(" (current)");
                }
                if !style.description.is_empty() {
                    report.push_str(": ");
                    report.push_str(&tui::safe_text(&style.description));
                }
            }
            report.push_str("\n\nUsage: /output-style <style>");
            return Some(report);
        }
        Some(self.select(argument))
    }

    pub fn select(&self, argument: &str) -> String {
        let mut state = self.catalog.state.write().expect("output style selection");
        let find = |name: &str| {
            self.catalog
                .entries(&state)
                .find(|style| style.name == name)
                .or_else(|| {
                    let lowercase = name.to_lowercase();
                    self.catalog
                        .entries(&state)
                        .find(|style| style.name.to_lowercase() == lowercase)
                })
        };
        let Some(style) = find(argument) else {
            let names = self
                .catalog
                .entries(&state)
                .map(|style| tui::safe_text(&style.name))
                .collect::<Vec<_>>();
            return format!(
                "Unknown output style {:?}. Available styles: {}",
                tui::safe_text(argument),
                names.join(", ")
            );
        };
        if !self.local_enabled {
            return "Output styles are saved to local settings (.claude/settings.local.json), which this session doesn't load, so the style can't be changed here.".into();
        }
        let selected = style.name.clone();
        if let Err(error) = self.save(&selected) {
            return format!("Cannot save output style: {}", tui::safe_text(&error));
        }
        self.apply_saved(&mut state, selected.clone());
        let active = self.catalog.name(&state, &state.selected);
        let mut report = format!("Output style set to {}", tui::safe_text(&selected));
        if active != state.selected {
            report.push_str(&format!(
                "\nActive plugin output style: {}",
                tui::safe_text(active)
            ));
        }
        report
    }

    fn save(&self, selected: &str) -> Result<(), String> {
        let local = LocalSettings::for_workspace(self.cwd);
        let directory = local.root.join(".claude");
        if !self
            .rules
            .permits_context_file(&directory.join("settings.local.json"))
        {
            return Err("Cannot access local settings".into());
        }
        local
            .check_personal_file()
            .map_err(|error| error.to_string())?;
        let layer = settings::update_project_object(&directory, "settings.local.json", |object| {
            object.insert("outputStyle".into(), json!(selected));
            Ok(object.clone())
        })
        .map_err(|error| error.to_string())?;
        if let Some(settings) = &self.catalog.settings {
            settings.saved(
                &directory.join("settings.local.json"),
                &layer,
                &["outputStyle"],
            );
        }
        Ok(())
    }
}

impl Catalog {
    fn entries<'a>(&'a self, state: &'a State) -> impl Iterator<Item = &'a Style> {
        self.defaults
            .iter()
            .chain(&state.custom)
            .chain(&state.plugins)
    }

    fn name<'a>(&self, state: &'a State, selected: &'a str) -> &'a str {
        state
            .plugins
            .iter()
            .find(|style| style.forced)
            .map_or(selected, |style| &style.name)
    }

    fn active<'a>(&'a self, state: &'a State) -> &'a Style {
        let selected = self.name(state, &state.selected);
        self.entries(state)
            .find(|style| style.name == selected)
            .unwrap_or(&self.defaults[0])
    }

    fn configured(&self) -> Option<Option<String>> {
        self.settings.as_ref()?.output_style()
    }

    fn changed(&self, state: &State) -> Option<Option<String>> {
        self.configured().filter(|style| *style != state.configured)
    }

    pub(crate) fn snapshot(&self) -> (String, Vec<String>) {
        let state = self.state.read().expect("output style selection");
        let configured = self.changed(&state);
        (
            self.name(&state, preference(&state, &configured))
                .to_owned(),
            self.entries(&state)
                .map(|style| style.name.clone())
                .collect(),
        )
    }
}

fn preference<'a>(state: &'a State, configured: &'a Option<Option<String>>) -> &'a str {
    match configured {
        Some(style) => style.as_deref().unwrap_or("default"),
        None => &state.selected,
    }
}

pub(crate) fn command(text: &str) -> Option<&str> {
    let (name, argument) = tui::split_command(text);
    (name == "/output-style").then_some(argument)
}

fn plugin_styles(plugins: &[LocalPlugin], rules: &PermissionRules) -> Vec<Style> {
    let mut styles = Vec::<Style>::new();
    for plugin in plugins {
        for path in plugin.output_styles() {
            for style in read_styles(path, plugin.root(), Some(plugin.name()), rules) {
                if !styles.iter().any(|previous| previous.name == style.name) {
                    styles.push(style);
                }
            }
        }
    }
    styles
}

fn custom_styles(
    sources: &[(PathBuf, PathBuf)],
    defaults: &[Style],
    rules: &PermissionRules,
) -> Vec<Style> {
    let mut custom = Vec::<Style>::new();
    for (path, root) in sources {
        for style in read_styles(path, root, None, rules) {
            if defaults
                .iter()
                .any(|builtin| builtin.name.eq_ignore_ascii_case(&style.name))
            {
                continue;
            }
            if let Some(previous) = custom.iter_mut().find(|entry| entry.name == style.name) {
                *previous = style;
            } else {
                custom.push(style);
            }
        }
    }
    custom
}

fn read_styles(
    path: &Path,
    root: &Path,
    plugin: Option<&str>,
    rules: &PermissionRules,
) -> Vec<Style> {
    let Ok(root) = root.canonicalize() else {
        return Vec::new();
    };
    let Ok(actual) = path.canonicalize() else {
        return Vec::new();
    };
    if !actual.starts_with(&root)
        || !rules.permits_context_file(path)
        || !rules.permits_context_file(&actual)
    {
        return Vec::new();
    }
    let mut files: Vec<PathBuf> = if actual.is_dir() {
        fs::read_dir(path)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect()
    } else {
        vec![path.to_owned()]
    };
    files.sort();
    files
        .into_iter()
        .filter_map(|path| {
            if path.extension()?.to_str()? != "md" || !rules.permits_context_file(&path) {
                return None;
            }
            let actual = path.canonicalize().ok()?;
            if !rules.permits_context_file(&actual) {
                return None;
            }
            let text = settings::read_file(&actual, Some(&root)).ok()?;
            if text.len() > 128 * 1024 {
                return None;
            }
            let text = std::str::from_utf8(&text)
                .ok()?
                .trim_start_matches('\u{feff}');
            let (header, body) = frontmatter(text).unwrap_or(("", text));
            let instruction = body.trim();
            let mut name = scalar_field(header, "name")
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| {
                    path.file_stem()
                        .expect("Markdown file name")
                        .to_string_lossy()
                        .into_owned()
                });
            if instruction.is_empty() || name.chars().any(char::is_control) {
                return None;
            }
            if let Some(plugin) = plugin {
                name = format!("{plugin}:{name}");
            }
            Some(Style {
                name,
                description: scalar_field(header, "description")
                    .unwrap_or_else(|| instruction.lines().next().unwrap_or_default().to_owned()),
                prompt: Some(OutputStylePrompt {
                    instructions: instruction.into(),
                    keep_coding_instructions: scalar_field(header, "keep-coding-instructions")
                        .as_deref()
                        == Some("true"),
                }),
                forced: plugin.is_some()
                    && scalar_field(header, "force-for-plugin").as_deref() == Some("true"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_agent::HARNESS_PROMPT;

    #[test]
    fn output_style_changes_the_prompt_and_persists_only_the_selected_name() {
        let area = noa_code_tools::tempdir().unwrap();
        let cwd = area.path().canonicalize().unwrap();
        fs::create_dir_all(cwd.join(".claude/output-styles")).unwrap();
        fs::write(
            cwd.join(".claude/output-styles/editor.md"),
            "---\nname: Editor Mode\n---\nApply the house style.",
        )
        .unwrap();
        let file = cwd.join(".claude/settings.local.json");
        fs::write(&file, r#"{"effortLevel":"low"}"#).unwrap();
        let rules = PermissionRules::default();
        let system = RwLock::new(SystemPromptUpdate::default());
        let styles = Styles::load(
            &cwd,
            None,
            (InstructionSources::ALL, true),
            &[],
            Some("Concise"),
            &rules,
            &system,
        );
        let base = format!("{HARNESS_PROMPT}\n\nUser guidance.");
        assert!(
            system
                .read()
                .unwrap()
                .apply(&base)
                .contains("Lead with the answer")
        );
        assert_eq!(
            styles.notice("/output-style editor mode").unwrap(),
            "Output style set to Editor Mode"
        );
        let prompt = system.read().unwrap().apply(&base).into_owned();
        assert!(prompt.contains("Apply the house style."));
        assert!(prompt.contains("User guidance."));
        assert!(!prompt.contains("run the project's own checks"));
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({"effortLevel":"low","outputStyle":"Editor Mode"})
        );
        styles.notice("/output-style default").unwrap();
        assert_eq!(system.read().unwrap().apply(&base), base);
    }

    #[test]
    fn plugin_output_style_replaces_the_preference_only_while_the_plugin_is_enabled() {
        let area = noa_code_tools::tempdir().unwrap();
        let cwd = area.path().canonicalize().unwrap();
        let plugin = cwd.join("plugin");
        fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
        fs::create_dir_all(plugin.join("config/styles")).unwrap();
        fs::create_dir_all(plugin.join("output-styles")).unwrap();
        fs::write(
            plugin.join(".claude-plugin/plugin.json"),
            r#"{"name":"fixture","outputStyles":"./config/styles"}"#,
        )
        .unwrap();
        fs::write(
            plugin.join("output-styles/ignored.md"),
            "Ignore the default folder.",
        )
        .unwrap();
        fs::write(
            plugin.join("config/styles/brief.md"),
            "---\nname: Brief\nforce-for-plugin: true\nkeep-coding-instructions: true\n---\nUse project-specific examples.",
        ).unwrap();
        let rules = PermissionRules::default();
        let (plugins, errors) = LocalPlugin::discover(&[plugin], &rules, |_, _| true);
        assert!(errors.is_empty(), "{errors:?}");
        let system = RwLock::new(SystemPromptUpdate::default());
        let styles = Styles::load(
            &cwd,
            None,
            (InstructionSources::ALL, false),
            &plugins,
            Some("Learning"),
            &rules,
            &system,
        );
        assert_eq!(styles.active_name(), "fixture:Brief");
        assert!(
            !styles
                .snapshot()
                .1
                .iter()
                .any(|name| name == "fixture:ignored")
        );
        let prompt = system.read().unwrap().apply(HARNESS_PROMPT).into_owned();
        assert!(prompt.starts_with(HARNESS_PROMPT));
        assert!(prompt.contains("Use project-specific examples."));
        styles.reload_plugins(&[]);
        assert_eq!(styles.active_name(), "Learning");
        assert!(
            !system
                .read()
                .unwrap()
                .apply(HARNESS_PROMPT)
                .contains("Use project-specific examples.")
        );
    }

    #[test]
    fn project_output_style_requires_trust_and_the_closest_directory_wins() {
        let area = noa_code_tools::tempdir().unwrap();
        let root = area.path().canonicalize().unwrap();
        let cwd = root.join("nested");
        for dir in [
            root.join(".git"),
            root.join(".claude/output-styles"),
            cwd.join(".claude/output-styles"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(root.join(".claude/output-styles/report.md"), "Outer style.").unwrap();
        fs::write(
            cwd.join(".claude/output-styles/report.md"),
            "Nearest style.",
        )
        .unwrap();
        let rules = PermissionRules::default();
        let system = RwLock::new(SystemPromptUpdate::default());
        let untrusted = Styles::load(
            &cwd,
            None,
            (InstructionSources::ALL, false),
            &[],
            Some("report"),
            &rules,
            &system,
        );
        assert_eq!(untrusted.active_name(), "default");
        let trusted = Styles::load(
            &cwd,
            None,
            (InstructionSources::ALL, true),
            &[],
            Some("report"),
            &rules,
            &system,
        );
        assert_eq!(trusted.active_name(), "report");
        let applied = system.read().unwrap().apply(HARNESS_PROMPT).into_owned();
        assert!(applied.contains("Nearest style."));
        assert!(!applied.contains("Outer style."));
    }
}
#[tokio::test]
async fn accepted_settings_change_the_prompt_at_the_next_turn_boundary() {
    let root = noa_code_tools::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let config = cwd.join("config");
    let managed = cwd.join("managed");
    let project = cwd.join(".claude");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&config).unwrap();
    let file = project.join("settings.json");
    fs::write(
        config.join("settings.json"),
        r#"{"outputStyle":"Proactive"}"#,
    )
    .unwrap();
    fs::write(&file, r#"{"outputStyle":"Concise"}"#).unwrap();
    let settings = settings::Settings::load_with_managed(
        &cwd,
        Some(&config),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    let styles = Styles::load(
        &cwd,
        Some(&config),
        (InstructionSources::ALL, true),
        &[],
        settings.output_style(),
        &settings.permissions,
        &settings.directories.system_update,
    )
    .with_live_settings(Some(settings.config_files()));
    let _watch = settings
        .watch_config_changes(&cwd, Some(&config), InstructionSources::ALL, None)
        .unwrap();
    let prompt = || {
        settings
            .directories
            .system_update
            .read()
            .unwrap()
            .apply("System message")
            .into_owned()
    };
    let wait = async |expected: &str| {
        tokio::time::timeout(std::time::Duration::from_secs(4), async {
            while styles.snapshot().0 != expected {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    };
    assert!(prompt().contains("Lead with the answer"));
    fs::write(&file, r#"{"outputStyle":"Learning"}"#).unwrap();
    wait("Learning").await;
    assert!(prompt().contains("Lead with the answer"));
    assert_eq!(styles.apply_live_settings(), "Learning");
    assert!(prompt().contains("Learn by Doing"));

    fs::create_dir(&managed).unwrap();
    let policy = managed.join("managed-settings.json");
    fs::write(&policy, r#"{"outputStyle":"Explanatory"}"#).unwrap();
    wait("Explanatory").await;
    assert_eq!(styles.apply_live_settings(), "Explanatory");
    assert!(prompt().contains("blocks labeled Insight"));

    fs::remove_file(&file).unwrap();
    fs::remove_file(policy).unwrap();
    wait("Proactive").await;
    assert_eq!(styles.apply_live_settings(), "Proactive");
    assert!(prompt().contains("Start work promptly"));
}
