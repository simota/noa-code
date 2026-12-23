use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::InstructionSources;
use noa_code_tools::{PermissionMode, ProtectedPaths};

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use super::permission_setup::PermissionSetup;
use crate::paths::claude_config_dir;
use crate::run_exit::fail;
use crate::session_start::SessionStart;
use crate::settings::managed::Customization;
use crate::{
    background_tasks, lsp, model_switch_hooks, output_styles, permission_controls, plugins,
    print_output, profile, settings, shell_mode, tool_selection, tui,
};

pub(super) struct SessionControls<'a> {
    pub(super) context_files: noa_code_tools::ContextFiles,
    pub(super) language_servers: lsp::Servers,
    pub(super) load_skills: bool,
    pub(super) plan_tool_context: bool,
    pub(super) styles: output_styles::Styles<'a>,
    pub(super) themes: Option<Box<tui::theme::Themes<'a>>>,
    pub(super) verification_plan: Option<noa_code_tools::VerificationPlan>,
}

pub(super) struct ControlHandles {
    pub(super) monitors: Option<Arc<shell_mode::PluginMonitors>>,
    pub(super) permission_controls: permission_controls::Controls,
    pub(super) switch_hooks: model_switch_hooks::ModelSwitchHooks,
    pub(super) plan_file: Option<Arc<noa_code_tools::PlanFile>>,
}

pub(super) struct ControlsContext<'a, 'b> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cwd: &'a PathBuf,
    pub(super) settings: &'a settings::Settings,
    pub(super) cli: &'b mut LaunchCli,
    pub(super) print_id: &'b Option<String>,
    pub(super) start: &'b SessionStart<'b>,
    pub(super) plugins: &'b Arc<[noa_code_tools::LocalPlugin]>,
    pub(super) profile: &'b Option<profile::Profile>,
    pub(super) protected: &'b ProtectedPaths,
    pub(super) access: &'b PermissionSetup,
    pub(super) bypass_available: bool,
    pub(super) tool_selection: &'b tool_selection::Selection,
    pub(super) added_directories: &'b [PathBuf],
    pub(super) structured_output: &'b mut Option<print_output::Output>,
    pub(super) background: &'b background_tasks::Tasks,
}

pub(super) async fn prepare_controls<'a>(
    context: ControlsContext<'a, '_>,
) -> Result<(ControlHandles, SessionControls<'a>), ExitCode> {
    let ControlsContext {
        options,
        cwd,
        settings,
        cli,
        print_id,
        start,
        plugins,
        profile,
        protected,
        access,
        bypass_available,
        tool_selection,
        added_directories,
        structured_output,
        background,
    } = context;
    let LaunchOptions {
        explorer,
        bare,
        safe_mode,
        restricted,
        interactive,
        instruction_sources,
        ref claude_config,
        trust_project_instructions,
        hosted_plan_review,
        interactive_terminal,
        print,
        streamed_input,
        slash_commands,
        approve,
        ..
    } = *options;
    let PermissionSetup {
        permissions,
        permissions_label,
        ..
    } = *access;
    let directories = &settings.directories;
    let permission_rules = &settings.permissions;
    let can_verify = !explorer
        && !bare
        && !safe_mode
        && (!restricted || tool_selection.permits("verify"))
        && permissions != PermissionMode::ReadOnly
        && tool_selection.requires_verification();
    let verification_plan = if !can_verify {
        None
    } else if let Some(profile) = profile {
        Some(profile.verify.clone())
    } else if instruction_sources.user && !restricted {
        profile::personal_verification(cwd).map_err(|error| fail(&error))?
    } else {
        None
    };
    let themes = interactive.then(|| {
        let personal = (!bare && !explorer && !safe_mode && instruction_sources.user)
            .then_some(claude_config.as_deref())
            .flatten();
        tui::theme::Themes::load(
            personal,
            plugins,
            settings.theme_preference(),
            permission_rules,
        )
    });
    let styles = output_styles::Styles::load(
        cwd,
        claude_config.as_deref().filter(|_| !bare && !safe_mode),
        (
            if explorer || bare || safe_mode {
                InstructionSources::default()
            } else {
                instruction_sources
            },
            trust_project_instructions && !bare && !safe_mode,
        ),
        plugins,
        (!explorer && !bare && !safe_mode)
            .then(|| settings.output_style())
            .flatten(),
        permission_rules,
        &directories.system_update,
    )
    .with_live_settings((!explorer && !bare && !safe_mode).then(|| settings.config_files()));
    if let Some(output) = structured_output.as_mut() {
        output.set_output_style(styles.apply_live_settings());
    }
    let plan_tool_context = (hosted_plan_review
        || interactive_terminal && io::stderr().is_terminal())
        && permissions != PermissionMode::ReadOnly;
    let editable_plan = plan_tool_context
        && tool_selection.permits("ExitPlanMode")
        && permission_rules.permits_tool("ExitPlanMode")
        && (hosted_plan_review
            || tool_selection.permits("write") && permission_rules.permits_tool("write"));
    let saved_plan = start.continuing_snapshot().map(|session| &session.context);
    let approved = saved_plan
        .filter(|_| !permission_rules.planning())
        .and_then(|context| context.approved_plan.as_deref());
    let plan_file = if editable_plan || approved.is_some() {
        let plan = if cli.no_session_persistence {
            noa_code_tools::PlanFile::default()
        } else {
            noa_code_tools::PlanFile::with_directories(
                settings.plans_directory(cwd),
                claude_config.as_ref().map(|root| root.join("plans")),
            )
        };
        let restored = if permission_rules.planning() {
            plan.start(saved_plan.and_then(|context| context.plan_draft.as_deref()))
        } else if let Some(approved) = approved {
            plan.restore_approved(approved)
        } else {
            Ok(())
        };
        if let Err(error) = restored {
            return Err(fail(&format!("cannot prepare the session plan: {error}")));
        }
        Some(Arc::new(plan))
    } else {
        None
    };
    let switch_hooks = model_switch_hooks::ModelSwitchHooks::new(
        directories.clone(),
        cwd.clone(),
        background.spend().clone(),
        start
            .continuing_snapshot()
            .and_then(|saved| saved.context.usage.clone()),
    );
    let mut permission_controls = permission_controls::Controls::new(
        permission_rules.clone(),
        permissions,
        permissions_label,
        bypass_available,
        (
            verification_plan.is_some(),
            tool_selection.permits("verify"),
        ),
        directories.system_update.clone(),
        settings.permission_rules_summary.clone(),
    )
    .with_sandbox_protection(protected.clone())
    .with_permission_files(
        settings.permission_files.clone(),
        tool_selection
            .arguments()
            .iter()
            .map(|rule| tui::safe_text(rule))
            .collect(),
    )
    .with_model_switch(switch_hooks.clone(), settings);
    if let (Some(id), Some(commits)) = (print_id, cli.background_git_history.take()) {
        permission_controls.bind_git_history(id, commits);
    }
    if interactive && !print {
        permission_controls = permission_controls.with_auto_mode(
            settings,
            claude_config
                .as_deref()
                .filter(|_| instruction_sources.user && !restricted),
        );
    }
    if let Some(plan) = &plan_file {
        permission_controls = if editable_plan {
            permission_controls
                .with_plan_file(plan.clone(), settings.show_clear_context_on_plan_accept())
        } else {
            permission_controls.with_read_only_plan(plan.clone())
        };
    }
    let default_guides = noa_code_agent::INSTRUCTION_FILES.map(str::to_owned);
    let (guides, skills_dir) = profile
        .as_ref()
        .map_or((default_guides.as_slice(), "skills"), |profile| {
            (profile.available.as_slice(), profile.skills_dir.as_str())
        });
    let load_skills = !safe_mode && slash_commands;
    let personal_config = (load_skills && instruction_sources.user)
        .then(claude_config_dir)
        .flatten();
    let language_servers = lsp::Servers::default();
    let (_, errors) = language_servers.replace_plugins(plugins, cwd).await;
    for error in errors {
        eprintln!(
            "Cannot configure language server: {}",
            tui::safe_text(&error)
        );
    }
    let monitors = (interactive_terminal
        && !print
        && !streamed_input
        && !explorer
        && settings.background_tasks_enabled()
        && tool_selection.permits("Monitor")
        && !tool_selection.denies("bash"))
    .then(|| {
        Arc::new(shell_mode::PluginMonitors::new(
            background.clone(),
            cwd,
            directories,
            plugins::registry_root(claude_config.as_deref()),
            plugins,
        ))
    });
    let mut context_files = if safe_mode {
        noa_code_tools::ContextFiles::with_permission_rules(
            cwd,
            &[],
            None,
            None,
            permission_rules.clone(),
        )
    } else if bare {
        noa_code_tools::ContextFiles::bare(
            cwd,
            permission_rules.clone(),
            if load_skills { added_directories } else { &[] },
        )
    } else {
        noa_code_tools::ContextFiles::with_workspace_directories(
            cwd,
            if instruction_sources.project {
                guides
            } else {
                &[]
            },
            (load_skills && instruction_sources.project).then_some(skills_dir),
            personal_config.as_deref(),
            permission_rules.clone(),
            if explorer { &[] } else { added_directories },
        )
    }
    .with_policy_skills_dir(
        (load_skills && !bare && !safe_mode && !settings.policy_skills_disabled())
            .then(|| settings.managed_plugins.directory().join(".claude/skills")),
    )
    .with_skill_approval(approve);
    context_files.set_skill_listing_limits(
        settings.skill_listing_max_desc_chars(),
        Some(settings.skill_listing_char_budget(None)),
    );
    if let Some(monitors) = &monitors {
        let monitors = monitors.clone();
        context_files.set_skill_observer(move |name| {
            let monitors = monitors.clone();
            Box::pin(async move { monitors.skill_invoked(&name).await })
        });
    }
    if load_skills {
        context_files.replace_plugins(
            plugins.clone(),
            settings
                .managed_plugins
                .adopted_skill_sources(instruction_sources, trust_project_instructions),
            settings.managed_plugins.locks(Customization::Skills),
        );
    }
    Ok((
        ControlHandles {
            monitors,
            permission_controls,
            switch_hooks,
            plan_file,
        },
        SessionControls {
            context_files,
            language_servers,
            load_skills,
            plan_tool_context,
            styles,
            themes,
            verification_plan,
        },
    ))
}
