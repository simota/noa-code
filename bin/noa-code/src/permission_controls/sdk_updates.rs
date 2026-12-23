use std::collections::BTreeMap;
use std::path::Path;

use noa_code_tools::{
    ClaudePermissionMode, PermissionDestination, PermissionOperation, PermissionRules,
    PermissionUpdate,
};
use serde_json::{Value, json};

use super::Controls;

impl Controls {
    pub fn apply_sdk_updates(&self, cwd: &Path, updates: &Value) -> Result<(), String> {
        let was_planning = self.planning();
        let result = self.commit_sdk_updates(cwd, updates);
        self.update_prompt();
        if result.is_ok() {
            self.note_model_switch(was_planning);
        }
        result
    }

    pub fn validate_sdk_updates(&self, cwd: &Path, updates: &Value) -> Result<(), String> {
        let entries = PermissionUpdate::parse(updates)?;
        self.files.check_destinations(&entries)?;
        PermissionRules::validate_permission_updates(cwd, updates)
    }

    fn commit_sdk_updates(&self, cwd: &Path, updates: &Value) -> Result<(), String> {
        let entries = PermissionUpdate::parse(updates)?;
        let mut stored: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let mut session = Vec::new();
        for (entry, raw) in entries
            .iter()
            .zip(updates.as_array().expect("decoded permission updates"))
        {
            if let PermissionOperation::SetMode { mode } = &entry.operation {
                let mode: ClaudePermissionMode = mode.parse()?;
                if mode == ClaudePermissionMode::BypassPermissions {
                    if self.validate(mode).is_ok() {
                        session.push(
                            json!({"type":"setMode","mode":mode.name(),"destination":"session"}),
                        );
                    }
                    continue;
                }
                self.validate(mode)?;
                session.push(json!({"type":"setMode","mode":mode.name(),"destination":"session"}));
            } else if entry.destination == PermissionDestination::Session {
                session.push(raw.clone());
                continue;
            }
            if entry.destination != PermissionDestination::Session {
                stored
                    .entry(entry.destination)
                    .or_default()
                    .push(&entry.operation);
            }
        }
        for (destination, operations) in stored {
            self.files
                .apply(&self.rules, cwd, destination, &operations)?;
        }
        self.rules
            .apply_session_updates(cwd, &json!(session), |mode, was_planning| {
                self.prepare_mode(mode, was_planning)?;
                Ok(true)
            })
    }
}
