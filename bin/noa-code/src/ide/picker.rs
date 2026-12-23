use std::path::Path;

use super::{Session, try_install_ide_extension};
use crate::tui;

impl Session {
    pub(crate) async fn show(&self, cwd: &Path, rich: bool, interactive: bool) -> String {
        let active = self.active_editor();
        let active_port = active.as_ref().map(|(port, _)| *port);
        let mut candidates = match self.candidates(cwd) {
            Ok(candidates) => candidates,
            Err(_) => return "Unable to read IDE connection information.".into(),
        };
        match (active.as_ref(), candidates.as_slice()) {
            (None, []) => {
                if interactive
                    && self.auto_install_extension
                    && let Some(installed) = try_install_ide_extension()
                {
                    return installed;
                }
                return "No available IDEs detected.".into();
            }
            (Some((_, name)), _) if !interactive => return connected_message(name),
            (None, many) if many.len() > 1 && !interactive => {
                return format!(
                    "Multiple IDEs detected. Run /ide in an interactive terminal to select one.\n{}",
                    many.iter()
                        .map(|ide| ide.name.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                );
            }
            _ => {}
        }
        let index = if active_port.is_none() && candidates.len() == 1 {
            Some(0)
        } else {
            let mut items = candidates
                .iter()
                .map(|candidate| {
                    if active_port == Some(candidate.port) {
                        format!("{} (connected)", candidate.name)
                    } else {
                        candidate.name.clone()
                    }
                })
                .collect::<Vec<_>>();
            if active_port.is_some() {
                items.push("Disconnect".into());
            }
            let options = items
                .iter()
                .map(|name| (name.as_str(), true))
                .collect::<Vec<_>>();
            match tui::select_menu_item("Connect to an IDE", &options, !rich) {
                Ok(choice) => choice.map(|(index, _)| index),
                Err(_) => return "Unable to select an IDE.".into(),
            }
        };
        let Some(index) = index else {
            return String::new();
        };
        if index == candidates.len() {
            self.active.write().expect("IDE connection").take();
            return "Disconnected from the IDE.".into();
        }
        let candidate = candidates.swap_remove(index);
        if active_port == Some(candidate.port) {
            return connected_message(&candidate.name);
        }
        let connected = self
            .connect(candidate, cwd)
            .await
            .ok()
            .and_then(|connection| self.activate(connection));
        match connected {
            Some(name) => connected_message(&name),
            None => "Could not connect to the selected IDE.".into(),
        }
    }
}

fn connected_message(name: &str) -> String {
    format!("Connected to {name}.")
}
