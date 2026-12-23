use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;

use noa_code_core::instruction_markdown::InstructionLoad;
use noa_code_tools::ClaudePermissionMode;
use noa_code_tools::hooks::ShellEnvironmentScope;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::configured_hooks::ConfiguredHook;
use crate::sdk_hooks::{
    INSTRUCTIONS_LOADED, NOTIFICATION, PreparedDirectoryHook, StartSource, instruction_loaded_input,
};

use super::DirectorySettings;

impl DirectorySettings {
    pub(in crate::settings) fn notify_instruction_loaded(
        &self,
        cwd: &Path,
        mode: ClaudePermissionMode,
        load: InstructionLoad,
    ) {
        let sdk_enabled = !self.hooks_disabled();
        let mut commands = self
            .turn_hooks(INSTRUCTIONS_LOADED, load.reason.name())
            .peekable();
        let has_commands = commands.peek().is_some();
        let mut session = self.current.lock().expect("hook session");
        if !has_commands && (!sdk_enabled || session.observer_callback_input.is_none()) {
            return;
        }
        let input = instruction_loaded_input(session.hook_input(cwd), mode.name(), &load);
        let command_input = has_commands.then(|| Arc::<str>::from(format!("{input}\n")));
        if sdk_enabled && let Some(callback_input) = &session.observer_callback_input {
            let _ = callback_input.send(input);
        }
        let Some(input) = command_input else { return };
        while session.observer_hooks.try_join_next().is_some() {}
        for command in commands {
            let cwd = cwd.to_owned();
            let input = input.clone();
            session.observer_hooks.spawn(async move {
                let _ = command.run(&cwd, input.as_bytes()).await;
            });
        }
    }

    pub(crate) fn set_observer_callback_input(&self, sender: mpsc::UnboundedSender<Value>) {
        self.current
            .lock()
            .expect("hook session")
            .observer_callback_input = Some(sender);
    }

    pub fn change_shell_directory(&self, new: &Path) -> Vec<PreparedDirectoryHook> {
        let mut session = self.current.lock().expect("hook session");
        session.shell_directory = Some(new.to_owned());
        session.generation = session.generation.wrapping_add(1);
        session.watch.rebase();
        self.shell_environment.change_directory();
        self.matching_hooks(|hooks| &hooks.cwd_hooks, |_| true)
            .map(|hook| {
                let environment = hook
                    .environment_file(&self.shell_environment, ShellEnvironmentScope::Directory);
                (hook, environment)
            })
            .collect()
    }

    pub fn directory_notice(&self, notice: String) {
        let session = self.current.lock().expect("hook session");
        if !session.print {
            session.watch.add_notice(notice);
        }
    }

    pub fn watching_files(&self) -> bool {
        self.current.lock().expect("hook session").watch.active()
    }

    pub fn take_file_notices(&self) -> VecDeque<String> {
        self.current
            .lock()
            .expect("hook session")
            .watch
            .take_notices()
    }

    pub fn has_file_notices(&self) -> bool {
        self.current
            .lock()
            .expect("hook session")
            .watch
            .has_notices()
    }

    pub fn start_hooks(&self, source: StartSource) -> impl Iterator<Item = ConfiguredHook> {
        self.matching_hooks(|hooks| &hooks.start_hooks, |(event, _)| *event == source)
            .map(|(_, command)| command)
            .filter(ConfiguredHook::enabled)
    }

    pub fn start_input(&self, cwd: &Path) -> Value {
        self.current.lock().expect("hook session").hook_input(cwd)
    }

    pub(crate) fn notify_hook(&self, cwd: &Path, kind: &str, message: String) -> Option<String> {
        self.notify_hook_with_origin(
            cwd,
            kind,
            message,
            noa_code_tools::mcp::hook_request_active(),
        )
    }

    pub(crate) fn notify_hook_with_origin(
        &self,
        cwd: &Path,
        kind: &str,
        message: String,
        from_mcp_hook: bool,
    ) -> Option<String> {
        self.dispatch_notification(cwd, kind, message, from_mcp_hook, None)
    }

    pub(crate) fn notify_agent_view(
        &self,
        cwd: &Path,
        kind: &str,
        message: String,
        (session_id, session_cwd, transcript): (&str, &Path, &str),
    ) {
        self.dispatch_notification(
            cwd,
            kind,
            message,
            false,
            Some((session_id, session_cwd, transcript)),
        );
    }

    fn dispatch_notification(
        &self,
        cwd: &Path,
        kind: &str,
        message: String,
        from_mcp_hook: bool,
        background_session: Option<(&str, &Path, &str)>,
    ) -> Option<String> {
        if self.hooks_disabled() {
            return self.current_session_id();
        }
        let commands: Vec<_> = self
            .turn_hooks(NOTIFICATION, kind)
            .filter(|hook| hook.enabled() && !(from_mcp_hook && hook.is_mcp_tool()))
            .collect();
        let mut session = self.current.lock().expect("hook session");
        let id = background_session.map_or(session.id.as_str(), |(id, _, _)| id);
        if id.is_empty() {
            return None;
        }
        let id = Some(id.to_owned());
        if commands.is_empty() && session.observer_callback_input.is_none() {
            return id;
        }
        let mut input = match background_session {
            Some((id, session_cwd, path)) => {
                json!({"session_id":id,"transcript_path":path,"cwd":session_cwd})
            }
            None => session.hook_input(cwd),
        };
        input["hook_event_name"] = json!(NOTIFICATION);
        input["message"] = json!(message);
        input["notification_type"] = json!(kind);
        if let Some(callbacks) = &session.observer_callback_input {
            let _ = callbacks.send(input.clone());
        }
        if commands.is_empty() {
            return id;
        }
        let interactive = !session.print;
        let input: Arc<str> = format!("{input}\n").into();
        while session.observer_hooks.try_join_next().is_some() {}
        for hook in commands {
            let (cwd, input) = (cwd.to_owned(), input.clone());
            session.observer_hooks.spawn(async move {
                let _ = crate::sdk_hooks::configured_hook_output(
                    &cwd,
                    interactive,
                    &hook,
                    input,
                    NOTIFICATION,
                )
                .await;
            });
        }
        id
    }
}
