use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::dialog::{print_json, select_item};
use super::read_denials::ReadDenials;
use crate::auto_permission::{Denials, EDITABLE_FIELDS, validate_auto_mode_field};
use crate::tui;

pub(super) struct AutoModeSettings {
    pub(super) settings: crate::settings::Settings,
    pub(super) user: Option<PathBuf>,
    pub(super) denials: Arc<Mutex<Denials>>,
    pub(super) read_denials: Mutex<ReadDenials>,
}

impl AutoModeSettings {
    pub(super) fn for_session<T>(
        &self,
        session: &str,
        f: impl FnOnce(&mut Denials) -> T,
    ) -> Option<T> {
        let mut denials = self.denials.lock().expect("recent denials");
        (self.settings.directories.current_session_id().as_deref() == Some(session))
            .then(|| f(&mut denials))
    }

    pub(super) fn show(&self) {
        let policy = self.settings.auto_mode_policy(None);
        println!("Auto mode · Effective rules");
        print_json(&json!(policy.rules()));
        println!("Classify all shell commands  {}", policy.classify_all_shell);
        for (source, configured) in self.settings.auto_mode_sources(None) {
            let visibility = if source == "Personal" && self.user.is_some() {
                ""
            } else {
                " (read-only)"
            };
            println!("{source}{visibility}");
            print_json(&configured);
        }
    }

    pub(super) fn save(&self, field: &str, input: &str) -> Result<(), String> {
        let user = self
            .user
            .as_ref()
            .ok_or("Personal settings are unavailable in this session.")?;
        let value: Value = serde_json::from_str(input)
            .map_err(|error| format!("Invalid JSON for auto mode: {error}"))?;
        if !value.is_null() || !EDITABLE_FIELDS.contains(&field) {
            validate_auto_mode_field(field, &value)?;
        }
        self.settings
            .save_auto_mode_field(user, field, value)
            .map_err(|error| error.to_string())?;
        println!("Saved personal auto mode settings.");
        Ok(())
    }

    pub(super) fn dialog(&self, argument: &str, rich: bool) -> io::Result<()> {
        let (command, argument) = tui::split_command(argument);
        let edit = match command {
            "show" => {
                self.show();
                return Ok(());
            }
            "set" => {
                let (field, json) = tui::split_command(argument);
                if let Err(error) = self.save(field, json) {
                    eprintln!("{}", tui::safe_text(&error));
                }
                return Ok(());
            }
            "" => self.user.is_some() && io::stdin().is_terminal(),
            _ => {
                println!("Use /permissions auto-mode [show | set <field> <JSON>].");
                return Ok(());
            }
        };
        self.show();
        if edit && let Some(index) = select_item("Edit personal auto mode", &EDITABLE_FIELDS, rich)?
        {
            let field = EDITABLE_FIELDS[index];
            if let Some(current) = self
                .settings
                .auto_mode_sources(None)
                .into_iter()
                .find(|(source, _)| *source == "Personal")
                .and_then(|(_, settings)| settings.get(field).cloned())
            {
                println!("Personal {field}  {}", tui::safe_text(&current.to_string()));
            }
            print!("Enter JSON for {field} (null removes the personal value, Enter cancels): ");
            io::stdout().flush()?;
            if let Some(input) = crate::terminal_reply(&io::stdin(), rich)?
                && !input.trim().is_empty()
                && let Err(error) = self.save(field, &input)
            {
                eprintln!("{}", tui::safe_text(&error));
            }
        }
        Ok(())
    }
}
