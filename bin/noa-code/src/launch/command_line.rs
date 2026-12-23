use std::path::{Path, PathBuf};
use std::process::ExitCode;

use noa_code_tools::{ClaudePermissionMode, PermissionMode};

use super::flags::{self, LaunchFlags};
use super::options::{self, LaunchCli};
use super::subcommands;
use crate::cli::{Arguments, Cli, Sideloads};
use crate::run_exit::fail;
use crate::usage_view::Pricing;
use crate::{background_sessions, background_tasks, mcp, plugins, print_input, settings};

pub(super) struct CommandLine {
    pub(super) flags: LaunchFlags,
    pub(super) cli: LaunchCli,
    pub(super) interactive: bool,
    pub(super) arguments: Arguments,
    pub(super) managed_plugins: settings::managed::PluginPolicy,
    pub(super) pricing: Pricing,
    pub(super) plugin_dirs: Vec<PathBuf>,
    pub(super) checked_mcp: Option<mcp::ExplicitServers>,
}

pub(super) async fn read_command_line(
    mut cli: Cli,
    managed_dir: &Path,
    background: &background_tasks::Tasks,
    stream: &mut Option<print_input::Stream>,
    plugin_archives: &mut Vec<plugins::archives::Archive>,
) -> Result<CommandLine, ExitCode> {
    let flags = flags::read_launch_flags(&mut cli, stream).await?;
    let LaunchFlags {
        mode,
        print,
        parent_settings,
        bare,
        safe_mode,
        restricted,
        ..
    } = &flags;
    let (command, arguments, mut cli) = options::split(cli);
    let (interactive, arguments) = subcommands::dispatch(
        subcommands::Invocation {
            command,
            arguments,
            verbose: cli.verbose,
            debug: cli.debug.as_deref(),
            debug_file: &mut cli.debug_file,
        },
        *print,
        *mode,
        managed_dir,
        *restricted,
    )
    .await?;
    let managed_plugins = match settings::managed::PluginPolicy::read_with_parent(
        managed_dir,
        parent_settings.clone(),
    ) {
        Ok(policy) => policy,
        Err(error) => return Err(fail(&format!("Cannot read managed settings: {error}"))),
    };
    let pricing = managed_plugins.model_pricing();
    background.spend().configure_pricing(pricing.clone());
    if *restricted
        && (arguments.dangerously_skip_permissions
            || arguments.allow_dangerously_skip_permissions
            || arguments.permission_mode == Some(ClaudePermissionMode::BypassPermissions)
            || arguments.permissions == Some(PermissionMode::Full))
    {
        return Err(fail(
            noa_code_tools::PermissionRules::RESTRICTED_BYPASS_ERROR,
        ));
    }
    let environment_plugins =
        if arguments.explorer || *bare || *safe_mode || *restricted || cli.carried_plugin_dirs {
            Vec::new()
        } else {
            plugins::environment_directories()
        };
    let Sideloads {
        plugins: plugin_dirs,
        archives,
        checked_mcp,
    } = if *safe_mode {
        Sideloads {
            plugins: Vec::new(),
            archives: Vec::new(),
            checked_mcp: None,
        }
    } else {
        match Box::pin(arguments.prepare_sideloads(&managed_plugins, environment_plugins)).await {
            Ok(sideloads) => sideloads,
            Err(error) => return Err(fail(&error)),
        }
    };
    *plugin_archives = archives;
    if let Some(input) = &cli.background_input
        && let Err(error) = background_sessions::idle::clear_plugin_snapshot(input)
    {
        return Err(fail(&format!(
            "Cannot remove the idle plugin snapshot: {error}"
        )));
    }
    Ok(CommandLine {
        flags,
        cli,
        interactive,
        arguments,
        managed_plugins,
        pricing,
        plugin_dirs,
        checked_mcp,
    })
}
