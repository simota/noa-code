use super::*;

#[derive(clap::Args, Default)]
pub(crate) struct Dispatch {
    /// Use this agent for new sessions
    #[arg(long)]
    pub(super) agent: Option<String>,
    /// Use this model for new sessions
    #[arg(long)]
    pub(super) model: Option<String>,
    /// Use this effort level for new sessions
    #[arg(long, value_parser = crate::settings::LAUNCH_EFFORTS)]
    pub(super) effort: Option<String>,
    /// Use this permission mode for new sessions
    #[arg(long, conflicts_with = "dangerously_skip_permissions")]
    pub(super) permission_mode: Option<ClaudePermissionMode>,
    /// Start new sessions in bypassPermissions mode
    #[arg(long)]
    pub(super) dangerously_skip_permissions: bool,
    /// Make bypassPermissions available in new sessions
    #[arg(long)]
    pub(super) allow_dangerously_skip_permissions: bool,
    /// Give new sessions access to an additional directory (repeatable)
    #[arg(long)]
    pub(super) add_dir: Vec<PathBuf>,
    /// Load MCP servers from a file or inline JSON (repeatable)
    #[arg(long)]
    pub(super) mcp_config: Vec<OsString>,
    /// Only load MCP servers provided through --mcp-config
    #[arg(long)]
    pub(super) strict_mcp_config: bool,
    /// Load plugins from a directory (repeatable)
    #[arg(long)]
    pub(super) plugin_dir: Vec<PathBuf>,
    /// Apply a settings file or inline JSON to new sessions
    #[arg(long)]
    pub(super) settings: Vec<OsString>,
    /// Use these settings sources for new sessions
    #[arg(long)]
    pub(super) setting_sources: Option<String>,
    /// Open background sessions with full tool details
    #[arg(long)]
    pub(super) verbose: bool,
    /// Trust the current workspace for sessions started here
    #[arg(long)]
    pub(super) trust_project_instructions: bool,
    #[arg(skip)]
    pub(super) overrides: DispatchOverrides,
}

#[derive(Default)]
pub(super) struct DispatchOverrides {
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) fast_mode: Option<bool>,
}

struct DispatchSources {
    pub(super) instructions: noa_code_agent::InstructionSources,
    pub(super) settings: crate::settings::Settings,
    plugins: Vec<noa_code_tools::LocalPlugin>,
    added: Vec<PathBuf>,
}

impl Dispatch {
    pub(crate) fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    pub(super) fn model(&self) -> Option<&str> {
        self.overrides.model.as_deref().or(self.model.as_deref())
    }

    pub(super) fn effort(&self) -> Option<&str> {
        self.overrides.effort.as_deref().or(self.effort.as_deref())
    }

    pub(super) fn settings(
        &self,
        target: &Path,
        config: Option<&Path>,
        mode: crate::settings::LaunchMode,
    ) -> Result<crate::settings::Settings, String> {
        let sources = crate::parse_setting_sources(self.setting_sources.as_deref())?;
        let explicit = self
            .settings
            .last()
            .map(|value| crate::settings::read_override(value))
            .transpose()?;
        let policy = crate::settings::managed::PluginPolicy::read(Path::new(
            crate::settings::managed::DIRECTORY,
        ))
        .map_err(|error| error.to_string())?;
        crate::settings::Settings::load_for_launch(target, config, sources, explicit, policy, mode)
    }

    pub(super) fn directory_mention<'a>(
        &self,
        cwd: &Path,
        target: &Path,
        prompt: &'a str,
        rows: &[Row],
        config: Option<&Path>,
        mode: crate::settings::LaunchMode,
    ) -> Result<Option<(&'a str, PathBuf)>, String> {
        let mut mentions = agent_profiles::dispatch_mentions(prompt).peekable();
        if mentions.peek().is_none() {
            return Ok(None);
        }
        let directories = targets::directories(cwd, rows.iter().map(Row::directory))
            .map_err(|error| error.to_string())?;
        let mut candidates = mentions
            .filter_map(|mention| {
                let paths = agent_profiles::mention_names(mention)
                    .find_map(|name| directories.get(name))?;
                Some((mention, paths))
            })
            .peekable();
        if candidates.peek().is_none() {
            return Ok(None);
        }
        let definitions = self.agent_definitions(target, config, mode)?;
        for (mention, paths) in candidates {
            if agent_profiles::mention_names(mention)
                .any(|name| agent_profiles::custom_dispatch_agent(name, &definitions).is_some())
            {
                continue;
            }
            if paths.len() > 1 {
                return Err(format!(
                    "More than one directory matches @{}.",
                    safe_text(mention)
                ));
            }
            return Ok(paths.first().map(|path| (mention, path.clone())));
        }
        Ok(None)
    }

    pub(super) fn agent_definitions(
        &self,
        target: &Path,
        config: Option<&Path>,
        mode: crate::settings::LaunchMode,
    ) -> Result<std::sync::Arc<agent_profiles::Definitions>, String> {
        if mode.safe {
            return Ok(Default::default());
        }
        let sources = self.sources(target, config, mode)?;
        let allow_plain = !mode.bare
            && !sources
                .settings
                .managed_plugins
                .locks(crate::settings::managed::Customization::Agents);
        let catalog = agent_profiles::Catalog::new(
            target.to_owned(),
            config
                .filter(|_| allow_plain && sources.instructions.user)
                .map(Path::to_owned),
            allow_plain && sources.instructions.project,
            Default::default(),
            false,
            false,
            sources.settings.permissions.clone(),
        )
        .with_plugins(&sources.plugins);
        Ok(catalog.refresh(&sources.added))
    }

    fn sources(
        &self,
        target: &Path,
        config: Option<&Path>,
        mode: crate::settings::LaunchMode,
    ) -> Result<DispatchSources, String> {
        let instructions = mode.setting_sources(crate::parse_setting_sources(
            self.setting_sources.as_deref(),
        )?);
        let settings = self.settings(
            target,
            config,
            crate::settings::LaunchMode {
                print: true,
                ..mode
            },
        )?;
        let mut plugin_dirs = self.plugin_dir.clone();
        if !mode.bare && !mode.restricted {
            plugin_dirs.extend(crate::plugins::environment_directories());
        }
        let plugins = crate::plugins::Catalog::discover(
            target,
            config,
            instructions,
            &plugin_dirs,
            &settings,
            &settings.permissions,
            true,
        );
        let added = settings
            .add_directories(target, self.add_dir.iter().map(PathBuf::as_path), false)
            .into_iter()
            .map(|(_, path)| path)
            .collect::<Vec<_>>();
        Ok(DispatchSources {
            instructions,
            settings,
            plugins: plugins.active,
            added,
        })
    }

    pub(super) fn command_inventory(
        &self,
        target: &Path,
        config: Option<&Path>,
        mode: crate::settings::LaunchMode,
        can_resume: bool,
    ) -> Result<completion::Inventory, String> {
        let mut commands = completion::command_inventory(can_resume);
        if mode.safe {
            return Ok(commands);
        }
        let sources = self.sources(target, config, mode)?;
        let rules = sources.settings.permissions.clone();
        let files = if mode.bare {
            noa_code_tools::ContextFiles::bare(target, rules, &sources.added)
        } else {
            noa_code_tools::ContextFiles::with_workspace_directories(
                target,
                &[],
                sources.instructions.project.then_some("skills"),
                config.filter(|_| sources.instructions.user),
                rules,
                &sources.added,
            )
        };
        let policy = &sources.settings.managed_plugins;
        files.replace_plugins(
            sources.plugins.into(),
            policy.adopted_skill_sources(sources.instructions, true),
            policy.locks(crate::settings::managed::Customization::Skills),
        );
        for (name, _) in files.skills() {
            if crate::tui::skill_command(&format!("/{name}")).is_some() {
                commands.entry(name).or_insert(completion::Kind::Skill);
            }
        }
        Ok(commands)
    }

    pub(super) fn browse_agent(
        &self,
        target: &Path,
        config: Option<&Path>,
        mode: crate::settings::LaunchMode,
    ) -> io::Result<Option<String>> {
        let definitions = self
            .agent_definitions(target, config, mode)
            .map_err(io::Error::other)?;
        let agents = completion::agents(&definitions).collect::<Vec<_>>();
        if agents.is_empty() {
            return Err(io::Error::other("No subagents available to dispatch."));
        }
        let labels = agents
            .iter()
            .map(|(name, definition)| {
                format!(
                    "{name}  ·  {}",
                    definition.description.lines().next().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>();
        let options = labels
            .iter()
            .map(|label| (label.as_str(), false))
            .collect::<Vec<_>>();
        read_menu_on(
            (|| io::stderr().lock(), None),
            ("Choose a dispatch agent", None),
            &options,
            false,
            0,
            false,
            MenuBindings::Select,
        )
        .map(|action| {
            action.map(|action| match action {
                MenuAction::Select(index, _) => format!("@{} ", agents[index].0),
                MenuAction::Stop(_) => unreachable!("no team actions in the dispatch picker"),
            })
        })
    }

    fn anthropic_model(&self, settings: &crate::settings::Settings) -> Option<String> {
        match self.model() {
            Some(model) => Some(settings.session_model_id(model)),
            None if self.agent.is_none() => settings
                .model()
                .ok()
                .map(|model| model.unwrap_or_else(|| settings.main_model_id("default"))),
            None => None,
        }
    }

    pub(super) fn fast_mode(&self, settings: Option<&crate::settings::Settings>) -> Option<bool> {
        self.overrides
            .fast_mode
            .or(settings.and_then(|settings| settings.flag_fast_mode))
    }

    pub(super) fn fast_hint(
        &self,
        settings: Option<&crate::settings::Settings>,
    ) -> Option<&'static str> {
        match self.fast_mode(settings) {
            Some(false) => return Some("Fast off"),
            None => return None,
            Some(true) => {}
        }
        if let Some(settings) = settings {
            if settings.fast_mode_disabled()
                || settings.managed_fast_setting("fastModePerSessionOptIn") == Some(true)
            {
                return Some("Fast disabled by settings");
            }
            if let Some(model) = self.anthropic_model(settings) {
                let model =
                    settings.request_model(crate::providers::Backend::Anthropic, &model, false);
                if !noa_code_anthropic::supports_fast_mode(
                    settings.model_behavior_reference(&model),
                ) {
                    return Some("Fast unavailable for selected model");
                }
            }
        }
        Some("Fast requested")
    }

    pub(super) fn arguments(&self) -> Vec<OsString> {
        let mut args = Vec::new();
        for (flag, enabled) in [
            (
                "--dangerously-skip-permissions",
                self.dangerously_skip_permissions,
            ),
            (
                "--allow-dangerously-skip-permissions",
                self.allow_dangerously_skip_permissions,
            ),
            ("--strict-mcp-config", self.strict_mcp_config),
        ] {
            if enabled {
                args.push(flag.into());
            }
        }
        for (flag, value) in [
            ("--agent", self.agent.as_deref()),
            ("--model", self.model()),
            ("--effort", self.effort()),
            (
                "--permission-mode",
                self.permission_mode.map(ClaudePermissionMode::name),
            ),
            ("--setting-sources", self.setting_sources.as_deref()),
        ] {
            if let Some(value) = value {
                args.push(option(flag, OsStr::new(value)));
            }
        }
        if let Some(enabled) = self.overrides.fast_mode {
            let value = if enabled { "true" } else { "false" };
            args.push(option("--agent-view-fast-mode", OsStr::new(value)));
        }
        for (flag, paths) in [
            ("--add-dir", &self.add_dir),
            ("--plugin-dir", &self.plugin_dir),
        ] {
            args.extend(paths.iter().map(|path| option(flag, path.as_os_str())));
        }
        for (flag, values) in [
            ("--mcp-config", &self.mcp_config),
            ("--settings", &self.settings),
        ] {
            args.extend(values.iter().map(|value| option(flag, value)));
        }
        args
    }
}

pub(super) fn option(flag: &str, value: &OsStr) -> OsString {
    let mut argument = OsString::from(flag);
    argument.push("=");
    argument.push(value);
    argument
}
pub(super) fn dispatch_setting(
    dispatch: &mut Dispatch,
    prompt: &str,
    settings: Option<&crate::settings::Settings>,
) -> io::Result<Option<String>> {
    let (command, argument) = split_command(prompt);
    let mut effort = ["default"; EFFORTS.len() + 1];
    effort[..EFFORTS.len()].copy_from_slice(&EFFORTS);
    let (title, values): (&str, &[&str]) = match command {
        "/model" => (
            "Model for new sessions",
            &["opus", "fable", "sonnet", "haiku", "default"],
        ),
        "/effort" => ("Effort for new sessions", &effort),
        "/fast" => ("Fast mode for new sessions", &["on", "off", "default"]),
        _ => return Ok(None),
    };
    let value = if argument.is_empty() {
        let options: Vec<_> = values.iter().map(|&value| (value, false)).collect();
        let model = settings.and_then(|settings| dispatch.anthropic_model(settings));
        let position = match command {
            "/model" => settings
                .zip(model.as_deref())
                .and_then(|(settings, model)| {
                    values
                        .iter()
                        .position(|value| settings.session_model_id(value) == model)
                }),
            "/effort" => {
                let active = settings.zip(model.as_deref()).map(|(settings, model)| {
                    settings.effort(
                        model,
                        dispatch.effort(),
                        &settings.default_model_effort(model, "high"),
                    )
                });
                let active = active.as_deref().or(dispatch.effort()).unwrap_or("medium");
                values.iter().position(|&value| value == active)
            }
            "/fast" => Some(usize::from(dispatch.fast_mode(settings) != Some(true))),
            _ => unreachable!("dispatch setting matched above"),
        };
        match read_menu_on(
            (|| io::stderr().lock(), None),
            (title, None),
            &options,
            true,
            position.unwrap_or(0),
            false,
            MenuBindings::Select,
        )? {
            Some(MenuAction::Select(index, _)) => values[index],
            Some(MenuAction::Stop(_)) => unreachable!("no team actions in a dispatch picker"),
            None => return Ok(Some(String::new())),
        }
    } else {
        argument
    };
    match command {
        "/model" => dispatch.overrides.model = (value != "default").then(|| value.to_owned()),
        "/effort" => {
            if !values.contains(&value) {
                return Ok(Some(format!("Use /effort <{}>", values.join("|"))));
            }
            dispatch.overrides.effort = (value != "default").then(|| value.to_owned());
        }
        "/fast" => {
            dispatch.overrides.fast_mode = match value {
                "on" => Some(true),
                "off" => Some(false),
                "default" => None,
                _ => return Ok(Some("Use /fast <on|off|default>".into())),
            };
        }
        _ => unreachable!("dispatch setting matched above"),
    }
    Ok(Some(format!(
        "{} for new sessions · {value}",
        &command[1..]
    )))
}
