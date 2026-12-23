use std::ffi::OsString;
use std::process::ExitCode;

use clap::ValueEnum;
use noa_code_tools::{ClaudePermissionMode, PermissionMode};

use super::arguments::{LaunchArguments, LaunchOptions};
use super::options::LaunchCli;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::{settings, tool_selection};

pub(super) fn collect_resume_options(
    options: &LaunchOptions,
    arguments: &LaunchArguments,
    cli: &LaunchCli,
    tool_selection: &tool_selection::Selection,
) -> Result<Vec<OsString>, ExitCode> {
    let LaunchOptions {
        allow_dangerously_skip_permissions,
        ref allowed_tools,
        auto_route,
        bare,
        claude_mode,
        exclude_dynamic_system_prompt_sections,
        ref explicit_settings,
        explore_provider,
        ref fallback_model,
        interactive,
        max_thinking_tokens,
        max_turns,
        ref mcp_config,
        ref parent_settings,
        permissions,
        plain,
        restricted,
        review,
        review_provider,
        safe_mode,
        ref setting_sources,
        slash_commands,
        strict_mcp_config,
        ref system_prompt_snapshot,
        trust_project_instructions,
        usage,
        ..
    } = *options;
    let LaunchArguments {
        ref advisor,
        ref autocompact,
        ref explore_model,
        ref flag_betas,
        ref review_model,
        ref thinking,
        ref thinking_display,
        ..
    } = *arguments;
    let fallback_model = fallback_model.as_deref();
    let setting_sources = setting_sources.as_deref();
    let mut resume_options = Vec::new();
    if interactive {
        resume_options.extend(tool_selection.arguments().into_iter().map(OsString::from));
        if let Some(filter) = &cli.debug {
            resume_options.push(format!("--debug={filter}").into());
        }
        if let Some(path) = &cli.debug_file {
            let path = match std::path::absolute(path) {
                Ok(path) => path,
                Err(error) => return Err(fail(&format!("cannot resolve the debug file: {error}"))),
            };
            resume_options.extend(["--debug-file".into(), path.into_os_string()]);
        }
        resume_options.extend(
            flag_betas
                .iter()
                .map(|beta| format!("--betas={beta}").into()),
        );
        if let Some(mode) = cli.teammate_mode {
            resume_options.extend(["--teammate-mode".into(), mode.name().into()]);
        }
        if bare {
            resume_options.push("--bare".into());
        }
        if safe_mode {
            resume_options.push("--safe-mode".into());
        }
        if restricted {
            resume_options.push("--restricted".into());
        }
        if let Some(snapshot) = &system_prompt_snapshot {
            resume_options.extend(["--system-prompt-snapshot".into(), snapshot.into()]);
        }
        if exclude_dynamic_system_prompt_sections {
            resume_options.push("--exclude-dynamic-system-prompt-sections".into());
        }
        if auto_route {
            resume_options.push("--auto-route".into());
        }
        if cli.verbose {
            resume_options.push("--verbose".into());
        }
        resume_options.extend(
            allowed_tools
                .iter()
                .map(|rule| OsString::from(format!("--allowedTools={rule}"))),
        );
        if let Some((settings, _)) = &explicit_settings {
            resume_options.extend(["--settings".into(), settings.clone()]);
        }
        if let Some(parent) = &parent_settings {
            resume_options.push(parent.argument().into());
        }
        for config in mcp_config {
            let mut argument = OsString::from("--mcp-config=");
            argument.push(config);
            resume_options.push(argument);
        }
        if strict_mcp_config {
            resume_options.push("--strict-mcp-config".into());
        }
        if plain {
            resume_options.push("--plain".into());
        }
        if cli.ax_screen_reader {
            resume_options.push("--ax-screen-reader".into());
        }
        if !slash_commands {
            resume_options.push("--disable-slash-commands".into());
        }
        if allow_dangerously_skip_permissions {
            resume_options.push("--allow-dangerously-skip-permissions".into());
        }
        if trust_project_instructions {
            resume_options.push("--trust-project-instructions".into());
        }
        if let Some(window) = autocompact {
            let argument = match window {
                settings::CompactionWindow::Auto => "auto".into(),
                settings::CompactionWindow::Tokens(tokens) => tokens.to_string(),
            };
            resume_options.extend(["--autocompact".into(), OsString::from(argument)]);
        }
        if usage {
            resume_options.push("--usage".into());
        }
        if review {
            resume_options.push("--review".into());
            if options.review_fix {
                resume_options.push("--review-fix".into());
            }
        }
        resume_options.extend(["--review-provider".into(), review_provider.name().into()]);
        for (flag, value) in [
            ("--setting-sources", setting_sources),
            ("--fallback-model", fallback_model),
            ("--advisor", advisor.as_deref()),
            ("--review-model", review_model.as_deref()),
            ("--explore-provider", explore_provider.map(Backend::name)),
            ("--explore-model", explore_model.as_deref()),
            ("--permissions", permissions.map(PermissionMode::name)),
            (
                "--permission-mode",
                claude_mode.map(ClaudePermissionMode::name),
            ),
            (
                "--max-turns",
                max_turns.map(|turns| turns.to_string()).as_deref(),
            ),
            (
                "--thinking",
                thinking
                    .and_then(|mode| mode.to_possible_value())
                    .as_ref()
                    .map(|mode| mode.get_name()),
            ),
            (
                "--thinking-display",
                thinking_display
                    .and_then(|display| display.to_possible_value())
                    .as_ref()
                    .map(|display| display.get_name()),
            ),
            (
                "--max-thinking-tokens",
                max_thinking_tokens
                    .map(|tokens| tokens.to_string())
                    .as_deref(),
            ),
        ] {
            if let Some(value) = value {
                resume_options.extend([flag.into(), OsString::from(value)]);
            }
        }
    }
    Ok(resume_options)
}
