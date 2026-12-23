use std::path::Path;

use serde_json::json;

use super::Controls;

impl Controls {
    pub(crate) fn record_read_denial(&self, session: &str, id: &str, cwd: &Path, command: &str) {
        if let Some(auto) = &self.auto_mode
            && auto.settings.doctor_enabled()
            && auto.settings.directories.current_session_id().as_deref() == Some(session)
            && self.rules.can_preapprove_read_command(command)
        {
            auto.read_denials
                .lock()
                .expect("read denials")
                .record(session, id, cwd, command);
        }
    }

    pub(crate) fn doctor_read_suggestions(&self, cwd: &Path) -> Vec<(String, usize)> {
        let Some(auto) = &self.auto_mode else {
            return Vec::new();
        };
        let Some(session) = auto.settings.directories.current_session_id() else {
            return Vec::new();
        };
        auto.read_denials
            .lock()
            .expect("read denials")
            .repeated(&session, cwd)
            .into_iter()
            .filter(|(command, _)| self.rules.can_preapprove_read_command(command))
            .collect()
    }

    pub(crate) fn local_permission_path(&self) -> Option<&Path> {
        self.files.local_path()
    }

    pub(crate) fn approve_doctor_read_command(
        &self,
        cwd: &Path,
        command: &str,
    ) -> Result<(), String> {
        if !self.rules.can_preapprove_read_command(command) {
            return Err("The command no longer qualifies for pre-approval.".into());
        }
        let updates = json!([{
            "type": "addRules", "destination": "localSettings", "behavior": "allow",
            "rules": [{"toolName": "Bash", "ruleContent": command}]
        }]);
        self.validate_sdk_updates(cwd, &updates)?;
        self.apply_sdk_updates(cwd, &updates)?;
        if self
            .rules
            .shell_allow_patterns()
            .iter()
            .any(|pattern| pattern == command)
        {
            Ok(())
        } else {
            Err("The permission rule was not activated.".into())
        }
    }
}
