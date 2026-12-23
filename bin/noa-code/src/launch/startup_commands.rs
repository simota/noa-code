use std::path::PathBuf;
use std::process::ExitCode;

use noa_code_agent::SessionConfig;

use super::arguments::LaunchOptions;
use crate::launch_model::configure_initial_model;
use crate::plugin_reload::PluginReload;
use crate::print_notices::reload_skills_notice;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::session_start::SessionStart;
use crate::settings::DirectorySettings;
use crate::{
    auto_permission, config_controls, model_controls, output_styles, permission_controls, settings,
    setup_wizards, statusline_setup, tui,
};

pub(super) struct StartupCommandContext<'a, 'b> {
    pub(super) options: &'a LaunchOptions,
    pub(super) command_model: &'a mut Option<String>,
    pub(super) config_controls: &'a mut config_controls::Controls<'b>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) model: &'a Option<String>,
    pub(super) model_controls: &'a mut model_controls::Controls<'b>,
    pub(super) model_menu: &'a model_controls::Environment,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) saved_config: Option<&'a SessionConfig>,
    pub(super) settings: &'a settings::Settings,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) styles: &'a output_styles::Styles<'a>,
    pub(super) task: &'a mut Option<tui::Task>,
}

pub(super) async fn run_startup_commands(
    context: StartupCommandContext<'_, '_>,
) -> Result<bool, ExitCode> {
    let StartupCommandContext {
        options,
        command_model,
        config_controls,
        context_files,
        cwd,
        directories,
        model,
        model_controls,
        model_menu,
        permission_controls,
        plugin_reload,
        saved_config,
        settings,
        start,
        styles,
        task,
    } = context;
    let LaunchOptions {
        ref claude_config,
        interactive,
        provider,
        rich,
        slash_commands,
        ..
    } = *options;
    let mut initial_local_command = false;
    if interactive
        && slash_commands
        && task
            .as_ref()
            .is_some_and(|task| !task.has_attachments() && tui::terminal_setup::command(&task.text))
    {
        tui::terminal_setup::run();
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && let Some(text) = task
            .as_ref()
            .filter(|task| !task.has_attachments())
            .map(|task| task.text.as_str())
        && let Some(report) = plugin_reload
            .notice(
                text,
                start
                    .continuing_snapshot()
                    .is_some_and(|snapshot| !snapshot.messages.is_empty()),
            )
            .await
    {
        println!("{report}");
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && let Some(task_text) = task
            .as_ref()
            .filter(|task| !task.has_attachments())
            .map(|task| task.text.as_str())
    {
        let notice = match reload_skills_notice(task_text, context_files)
            .or_else(|| styles.notice(task_text))
        {
            Some(report) => Some(report),
            None => {
                plugin_reload
                    .slash_notice(
                        task_text,
                        rich,
                        start
                            .continuing_snapshot()
                            .is_some_and(|snapshot| !snapshot.messages.is_empty()),
                        false,
                    )
                    .await
            }
        };
        if let Some(report) = notice {
            if !report.is_empty() {
                println!("{report}");
            }
            *task = None;
            initial_local_command = true;
        }
    }
    if interactive
        && slash_commands
        && let Some(argument) = task
            .as_ref()
            .and_then(|task| config_controls::command(&task.text))
    {
        let shown_model = model
            .as_deref()
            .or_else(|| saved_config.map(|config| config.model.as_str()));
        let shown_provider = provider.unwrap_or_else(|| match saved_config {
            Some(config) if config.provider == "openai" => Backend::Openai,
            _ => Backend::Anthropic,
        });
        let thinking_lock = model_controls.thinking_lock(shown_provider, shown_model);
        let has_history = start
            .continuing_snapshot()
            .is_some_and(|snapshot| !snapshot.messages.is_empty());
        config_controls.set_fullscreen(rich && settings.terminal_renderer().fullscreen());
        if let Err(error) = plugin_reload
            .show_config(
                config_controls,
                argument,
                (rich, has_history),
                (shown_model.unwrap_or("Auto"), thinking_lock),
                async |name| {
                    configure_initial_model(
                        model_controls,
                        (saved_config, provider, model.as_deref()),
                        command_model,
                        *model_menu,
                        name,
                    )
                    .await
                    .0
                },
            )
            .await
        {
            return Err(fail(&error.to_string()));
        }
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && let Some(notice) = task
            .as_ref()
            .and_then(|task| tui::agents_notice(&task.text))
    {
        println!("{notice}");
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && task
            .as_ref()
            .is_some_and(|task| tui::hook_browser::command(&task.text))
    {
        if let Err(error) = tui::hook_browser::open(directories, rich) {
            return Err(fail(&error.to_string()));
        }
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && task
            .as_ref()
            .is_some_and(|task| tui::memory::command(&task.text))
    {
        tui::memory::run(
            directories,
            &context_files.explicit_workspace_directories(),
            rich,
        );
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && task
            .as_ref()
            .is_some_and(|task| tui::keybindings::command(&task.text))
    {
        tui::keybindings::open_config();
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && let Some(argument) = task
            .as_ref()
            .filter(|task| !task.has_attachments())
            .and_then(|task| statusline_setup::command(&task.text))
    {
        let backend = provider.unwrap_or_else(|| {
            if saved_config.is_some_and(|config| config.provider == "openai") {
                Backend::Openai
            } else {
                Backend::Anthropic
            }
        });
        let requested = model
            .as_deref()
            .or_else(|| saved_config.map(|config| config.model.as_str()));
        statusline_setup::run(argument, claude_config.as_deref(), rich, || {
            auto_permission::policy_client(settings, backend, requested, None)
        })
        .await;
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && let Some(platform) = task
            .as_ref()
            .filter(|task| !task.has_attachments())
            .and_then(|task| setup_wizards::command(&task.text))
    {
        setup_wizards::run(platform, settings, claude_config.as_deref(), rich).await;
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && task
            .as_ref()
            .is_some_and(|task| auto_permission::setup::command(&task.text))
    {
        let history = start
            .continuing_snapshot()
            .map_or(&[][..], |snapshot| snapshot.messages.as_slice());
        let selected = provider.unwrap_or_else(|| {
            if saved_config.is_some_and(|config| config.provider == "openai") {
                Backend::Openai
            } else {
                Backend::Anthropic
            }
        });
        let requested = model
            .as_deref()
            .or_else(|| saved_config.map(|config| config.model.as_str()));
        permission_controls
            .setup_auto_mode(cwd, history, (selected, requested, None), rich)
            .await;
        *task = None;
        initial_local_command = true;
    }
    if interactive
        && slash_commands
        && let Some(command) = task
            .as_ref()
            .and_then(|task| permission_controls::Command::parse(&task.text))
    {
        *task = match command.run(
            permission_controls,
            cwd,
            (context_files, directories),
            rich,
            &settings.wheel_preferences(),
        ) {
            Ok(description) => description.map(|value| tui::Task::new(value.into_owned())),
            Err(error) => return Err(fail(&error.to_string())),
        };
        initial_local_command = task.is_none();
    }
    if interactive
        && slash_commands
        && let Some(path) = task
            .as_ref()
            .and_then(|task| tui::add_dir_command(&task.text))
    {
        if let Err(error) = tui::add_directory(cwd, context_files, directories, path, rich) {
            return Err(fail(&error.to_string()));
        }
        *task = None;
    }
    Ok(initial_local_command)
}
