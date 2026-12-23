use super::{
    BASH_EDIT_DIFF_ENABLED, BASH_MAX_OUTPUT_LENGTH, BASH_OUTPUT_MAX_CHARS,
    CLAUDE_CODE_BASH_EDIT_DIFF, CLAUDE_CODE_PROCESS_WRAPPER, DEFAULT_SHELL,
    DISABLE_BG_SHELL_PRESSURE_REAP, RESPOND_TO_BASH_COMMANDS, Settings, USE_POWERSHELL_TOOL,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultShell {
    Bash,
    PowerShell,
}

impl Settings {
    pub fn respond_to_bash_commands(&self) -> bool {
        self.boolean_preference(RESPOND_TO_BASH_COMMANDS).0
    }

    pub(super) fn bash_edit_diff_enabled(&self) -> Option<bool> {
        match self.configured_environment(CLAUDE_CODE_BASH_EDIT_DIFF) {
            Some("1") => return Some(true),
            Some("0") => return Some(false),
            _ => {}
        }
        self.layers
            .iter()
            .rev()
            .filter_map(|layer| layer.get(BASH_EDIT_DIFF_ENABLED)?.as_bool())
            .next()
    }

    pub fn process_wrapper(&self) -> Option<String> {
        if let Some(managed) = self
            .process_wrapper
            .as_deref()
            .and_then(|(_, managed)| managed.as_ref())
        {
            return Some(managed.clone());
        }
        if let Ok(env_value) = std::env::var(CLAUDE_CODE_PROCESS_WRAPPER)
            && !env_value.trim().is_empty()
        {
            return Some(env_value);
        }
        self.process_wrapper
            .as_deref()
            .and_then(|(user, _)| user.clone())
    }

    pub fn bg_shell_pressure_reap_disabled(&self) -> bool {
        self.model_environment(DISABLE_BG_SHELL_PRESSURE_REAP)
            .as_deref()
            == Some("1")
    }

    pub fn powershell_tool_enabled(&self) -> bool {
        self.powershell_tool_enabled_with_binary(noa_code_tools::find_pwsh().is_some())
    }

    pub(super) fn powershell_tool_enabled_with_binary(&self, has_pwsh: bool) -> bool {
        has_pwsh && self.model_environment(USE_POWERSHELL_TOOL).as_deref() == Some("1")
    }

    pub fn default_shell(&self) -> DefaultShell {
        self.default_shell_with_availability(self.powershell_tool_enabled())
    }

    pub(super) fn default_shell_with_availability(&self, powershell_enabled: bool) -> DefaultShell {
        let configured = self
            .layers
            .iter()
            .rev()
            .filter_map(|layer| layer.get(DEFAULT_SHELL)?.as_str())
            .next();
        match configured {
            Some("powershell") if powershell_enabled => DefaultShell::PowerShell,
            _ => DefaultShell::Bash,
        }
    }

    pub(super) fn bash_output_max_chars(&self) -> Option<usize> {
        if let Some(limit) = self
            .layers
            .iter()
            .rev()
            .filter_map(|layer| layer.get(BASH_OUTPUT_MAX_CHARS))
            .find_map(|value| {
                value
                    .as_u64()
                    .and_then(noa_code_tools::clamp_bash_output_max_chars)
            })
        {
            return Some(limit);
        }
        self.configured_environment(BASH_MAX_OUTPUT_LENGTH)
            .and_then(noa_code_tools::parse_bash_max_output_length)
    }
}
