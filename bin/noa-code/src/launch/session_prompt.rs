use std::io::{self, IsTerminal};
use std::ops::Range;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use noa_code_agent::system_prompt;

use super::arguments::{LaunchArguments, LaunchOptions};
use super::session_opening::{SessionIdentity, SessionOpening};
use crate::prompt_options::{PromptOptions, conversation_prompt};
use crate::run_exit::fail;
use crate::session_start::{SessionStart, check_relocated_system_contexts};
use crate::settings::InstructionSettings;
use crate::{profile, settings, workers, workspace_move, worktree};

pub(super) struct SessionPrompt {
    pub(super) sdk_agent_default_prompt: Option<String>,
    pub(super) use_git_snapshot: bool,
    pub(super) prompt_options: Arc<PromptOptions>,
    pub(super) unrecorded_new_prompt: bool,
    pub(super) system: String,
    pub(super) instruction_range: Range<usize>,
    pub(super) file_instructions: Option<Arc<noa_code_agent::FileInstructionLookup>>,
    pub(super) recorded_system: String,
}

pub(super) struct PromptContext<'a, 'b> {
    pub(super) options: &'a LaunchOptions,
    pub(super) arguments: &'a mut LaunchArguments,
    pub(super) identity: &'a SessionIdentity,
    pub(super) opening: &'a SessionOpening,
    pub(super) name: &'a Option<String>,
    pub(super) start: &'a mut SessionStart<'b>,
    pub(super) settings: &'a mut settings::Settings,
    pub(super) workspace_approved: bool,
    pub(super) profile: &'a Option<profile::Profile>,
    pub(super) profile_memory: Option<noa_code_tools::memory::MemoryDirectory>,
    pub(super) anthropic_model: bool,
    pub(super) session_model_selection: &'a Arc<RwLock<(String, String)>>,
    pub(super) active_agent: &'a Option<noa_code_tools::AgentDefinition>,
    pub(super) added_directories: &'a [PathBuf],
    pub(super) custom_worktree: &'a Option<worktree::hooks::Launch>,
}

pub(super) fn build_session_prompt(
    context: PromptContext<'_, '_>,
) -> Result<SessionPrompt, ExitCode> {
    let PromptContext {
        options,
        arguments,
        identity,
        opening,
        name,
        start,
        settings,
        workspace_approved,
        profile,
        profile_memory,
        anthropic_model,
        session_model_selection,
        active_agent,
        added_directories,
        custom_worktree,
    } = context;
    let LaunchOptions {
        instruction_sources,
        trust_project_instructions,
        interactive_terminal,
        rich,
        bare,
        explorer,
        ref system_prompt_snapshot,
        exclude_dynamic_system_prompt_sections,
        print,
        safe_mode,
        restricted,
        handoff,
        move_session,
        streamed_input,
        ..
    } = *options;
    let foreground_copy = identity.foreground_copy;
    let SessionOpening {
        ref cwd,
        custom_rebind,
        relocated_copy,
        recover_workspace,
        ..
    } = *opening;
    let saved_config = opening.original_config.as_ref();
    let system_prompt_arg = arguments.system_prompt.take();
    let system_prompt_file = arguments.system_prompt_file.take();
    let append_system_prompt = arguments.append_system_prompt.take();
    let append_system_prompt_file = arguments.append_system_prompt_file.take();
    let instruction_loader = match InstructionSettings::new(
        cwd,
        profile.as_ref().map(|profile| profile.always.as_slice()),
        settings,
        instruction_sources,
        trust_project_instructions || workspace_approved,
        (interactive_terminal && io::stderr().is_terminal()).then_some(rich),
    ) {
        Ok(loader) => loader.with_profile_memory(profile_memory),
        Err(error) => return Err(fail(&error)),
    };
    let initial_model = {
        let current = session_model_selection
            .read()
            .expect("session model")
            .0
            .clone();
        if current.is_empty() && anthropic_model {
            settings
                .model()
                .ok()
                .flatten()
                .unwrap_or_else(|| noa_code_anthropic::DEFAULT_MODEL.to_owned())
        } else {
            current
        }
    };
    let default_base_prompt = if bare {
        "You are a coding assistant.".to_owned()
    } else if settings.simple_system_prompt(&initial_model) {
        noa_code_agent::SIMPLE_HARNESS_PROMPT.to_owned()
    } else {
        system_prompt(cwd)
    };
    let sdk_agent_default_prompt =
        (!explorer && system_prompt_arg.is_none() && system_prompt_file.is_none())
            .then(|| default_base_prompt.clone());
    let use_git_snapshot = !print
        || sdk_agent_default_prompt.is_some()
            && active_agent
                .as_ref()
                .is_none_or(|agent| agent.prompt.trim().is_empty());
    let prompt_options = Arc::new(PromptOptions {
        replacement: (system_prompt_arg, system_prompt_file),
        appendix: (append_system_prompt, append_system_prompt_file),
        default: active_agent
            .as_ref()
            .map(|agent| agent.prompt.as_str())
            .filter(|prompt| !prompt.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or(default_base_prompt),
        snapshot: system_prompt_snapshot
            .as_deref()
            .map_or(!bare, |mode| mode == "on"),
        exclude_dynamic_sections: exclude_dynamic_system_prompt_sections,
    });
    let unrecorded_new_prompt = !explorer && !prompt_options.snapshot;
    let saved_dynamic_context = match start
        .continuing_snapshot()
        .map(|saved| check_relocated_system_contexts(&saved.messages, &instruction_loader))
        .transpose()
    {
        Ok(saved) => saved.unwrap_or(false),
        Err(error) => return Err(fail(&error)),
    };
    let (system, instruction_range) = if explorer {
        (workers::exploration_prompt(), 0..0)
    } else {
        let snapshot = saved_config.filter(|_| !handoff);
        let recorded = prompt_options.snapshot
            && !safe_mode
            && !restricted
            && start
                .continuing_snapshot()
                .is_none_or(|saved| !saved.context.system_prompt_unrecorded);
        let prompt =
            if recorded && (move_session || custom_rebind || relocated_copy || recover_workspace) {
                instruction_loader.primary().map(|primary| {
                    workspace_move::replace_project_instructions(
                        &snapshot.expect("moving an existing session").system,
                        &primary,
                        cwd,
                    )
                })
            } else {
                let saved_range = start
                    .continuing_snapshot()
                    .and_then(|saved| saved.context.instruction_range.clone());
                conversation_prompt(
                    snapshot.filter(|_| recorded),
                    saved_range,
                    &prompt_options,
                    &instruction_loader,
                )
            };
        match prompt {
            Ok(system) => system,
            Err(error) => return Err(fail(&error)),
        }
    };
    let file_instructions = (!explorer)
        .then(|| instruction_loader.file_instructions())
        .flatten();
    let recorded_system = if prompt_options.snapshot || explorer {
        system.clone()
    } else {
        saved_config
            .filter(|_| {
                !handoff && !move_session && !custom_rebind && !relocated_copy && !recover_workspace
            })
            .map_or_else(|| system_prompt(cwd), |config| config.system.clone())
    };
    if foreground_copy
        && let Err(error) = start.prepare_background_copy(
            name.as_deref().expect("foreground copy name"),
            (relocated_copy && !custom_rebind).then_some((cwd.as_path(), recorded_system.as_str())),
        )
    {
        return Err(fail(&error));
    }
    if let Some(custom) = custom_worktree.as_ref()
        && let Err(error) = start.bind_worktree(
            &custom.worktree,
            custom_rebind.then_some((cwd.as_path(), recorded_system.as_str())),
        )
    {
        return Err(fail(&error));
    }
    if !explorer {
        settings
            .directories
            .configure_prompt(Arc::clone(&prompt_options), &system);
        settings
            .directories
            .configure_dynamic_sections(&system, saved_dynamic_context);
    }
    if !explorer
        && let Err(error) = settings.directories.configure_instructions(
            instruction_loader,
            instruction_range.clone(),
            added_directories,
        )
    {
        return Err(fail(&error));
    }
    let directories = &settings.directories;
    {
        let mut update = directories
            .system_update
            .write()
            .expect("system prompt update");
        update.defer_main_agent_prefix = streamed_input && saved_config.is_some() && !handoff;
        if !explorer {
            update.response_language = settings.response_language().map(Arc::from);
        }
    }
    Ok(SessionPrompt {
        sdk_agent_default_prompt,
        use_git_snapshot,
        prompt_options,
        unrecorded_new_prompt,
        system,
        instruction_range,
        file_instructions,
        recorded_system,
    })
}
