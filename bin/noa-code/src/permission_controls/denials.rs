use std::io::{self, IsTerminal, Write};

use noa_code_tools::ClaudePermissionMode;

use super::Controls;
use super::dialog::{print_json, select_item};
use crate::auto_permission::{Denial, FallbackSession, ReviewedAction};
use crate::tui;

impl Controls {
    pub(crate) fn record_auto_denial(
        &self,
        session: &str,
        id: &str,
        tool: &str,
        reason: &str,
        action: ReviewedAction,
    ) {
        if let Some(auto) = &self.auto_mode {
            auto.for_session(session, |denials| {
                denials.record(session, id, tool, reason, action)
            });
        }
    }

    pub(crate) fn take_auto_approval(&self, session: &str, action: &ReviewedAction) -> bool {
        self.auto_mode
            .as_ref()
            .and_then(|auto| {
                auto.for_session(session, |denials| denials.take_approval(session, action))
            })
            .unwrap_or_default()
    }

    pub(crate) fn clear_auto_denials(&self) {
        *self.auto_fallback.lock().expect("auto mode session") = FallbackSession::default();
        self.git_commits
            .lock()
            .expect("Git commit sessions")
            .clear();
        if let Some(auto) = &self.auto_mode {
            auto.denials.lock().expect("recent denials").clear();
            auto.read_denials
                .lock()
                .expect("read denials")
                .entries
                .clear();
        }
    }

    pub(crate) fn recent_auto_denials(&self) -> Option<(String, Vec<Denial>)> {
        let auto = self.auto_mode.as_deref()?;
        let session = auto.settings.directories.current_session_id()?;
        let entries = auto.for_session(&session, |denials| denials.entries(&session))?;
        Some((session, entries))
    }

    pub(crate) fn approve_auto_retry(&self, session: &str, number: u64) -> bool {
        self.active_mode() == Some(ClaudePermissionMode::Auto)
            && self
                .auto_mode
                .as_ref()
                .and_then(|auto| {
                    auto.for_session(session, |denials| denials.approve(session, number))
                })
                .unwrap_or_default()
    }

    pub(super) fn recently_blocked(&self, rich: bool) -> io::Result<Option<String>> {
        let Some((session, entries)) = self
            .recent_auto_denials()
            .filter(|(_, entries)| !entries.is_empty())
        else {
            println!("No recently blocked operations.");
            return Ok(None);
        };
        let labels: Vec<_> = entries
            .iter()
            .map(|entry| {
                format!(
                    "{} · {}",
                    entry.tool_name,
                    entry.reason.replace(['\n', '\r', '\t'], " "),
                )
            })
            .collect();
        if !io::stdin().is_terminal() {
            for label in labels {
                println!("{}", tui::safe_text(&label));
            }
            return Ok(None);
        }
        let labels: Vec<_> = labels.iter().map(String::as_str).collect();
        let Some(index) = select_item(
            "Recently blocked · Choose an operation to view its input",
            &labels,
            rich,
        )?
        else {
            return Ok(None);
        };
        self.inspect_denial(&session, &entries[index], rich)
    }

    pub(super) fn inspect_denial(
        &self,
        session: &str,
        entry: &Denial,
        rich: bool,
    ) -> io::Result<Option<String>> {
        println!("{}", tui::safe_text(&entry.tool_name));
        let Some(action) = &entry.action else {
            println!(
                "This operation cannot be displayed in full. Describe the action in your next message to authorize a retry."
            );
            return Ok(None);
        };
        print_json(&action.details());
        if self.active_mode() != Some(ClaudePermissionMode::Auto) {
            println!("Switch to auto mode to approve this retry.");
            return Ok(None);
        }
        print!("r retry now · a approve for the next message · Enter cancels: ");
        io::stdout().flush()?;
        let reply = crate::terminal_reply(&io::stdin(), rich)?;
        let reply = reply.as_deref().map(str::trim);
        if !matches!(reply, Some("r" | "a")) {
            return Ok(None);
        }
        if !self.approve_auto_retry(session, entry.number) {
            println!("That operation is no longer available.");
            return Ok(None);
        }
        if reply == Some("a") {
            println!("Approved for retry when you send a message.");
            return Ok(None);
        }
        let id = &entry.tool_use_id;
        let reference = if !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            format!(" (previous tool use ID {id})")
        } else {
            String::new()
        };
        Ok(Some(format!(
            "Retry only the operation I just approved in /permissions{reference}. Use its exact previous input."
        )))
    }
}
