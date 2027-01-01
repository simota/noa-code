use std::io::{self, IsTerminal};
use std::path::Path;

use noa_code_agent::Session;

use crate::conversation::Conversation;
use crate::launch_model::handoff_brief;
use crate::runtime::{Review, Terminal, TurnInterrupt};
use crate::{sessions, tui};

impl Conversation<'_, '_> {
    pub(crate) async fn review(&mut self, terminal: &mut Terminal, security: bool) {
        if !self.runtime.review_allowed {
            eprintln!("Review unavailable with the active Claude Code file permissions.");
            return;
        }
        let built;
        let reviewer = match &self.runtime.reviewer {
            Some(reviewer) => reviewer.as_ref(),
            None => {
                let (provider, model) = self.reviewer;
                let session = if provider == self.provider {
                    &self.config.model
                } else {
                    ""
                };
                match provider.reviewer(model, self.model_controls.settings, session) {
                    Ok(client) => {
                        built = client;
                        built.as_ref()
                    }
                    Err(error) => {
                        eprintln!("Cannot start the reviewer: {error}");
                        return;
                    }
                }
            }
        };
        let interrupt = if io::stdin().is_terminal() {
            match TurnInterrupt::start() {
                Ok(interrupt) => Some(interrupt),
                Err(error) => {
                    eprintln!("Cannot listen for an interrupt: {error}");
                    return;
                }
            }
        } else {
            None
        };
        let result = if security {
            Box::pin(self.runtime.security_review_branch(reviewer, terminal)).await
        } else {
            let task =
                sessions::user_tasks(&self.state.history.0, self.state.journal.task_inputs())
                    .pop()
                    .unwrap_or_else(|| "Review the workspace changes".into());
            Box::pin(self.runtime.review_workspace(reviewer, &task, terminal)).await
        };
        drop(interrupt);
        match result {
            Ok(Review::Findings(findings)) => {
                let text = serde_json::to_string_pretty(&findings).expect("serializable findings");
                terminal.show_findings(&text);
                if findings.is_empty() {
                    *self.findings = None;
                    if security {
                        println!("The security reviewer found no vulnerabilities.");
                    } else {
                        println!("The reviewer found no problems.");
                    }
                } else {
                    *self.findings = Some(text);
                    println!("These findings will be attached to your next prompt.");
                }
            }
            Ok(Review::NoChanges) => {
                if security {
                    println!("No changes against origin/HEAD to review");
                } else {
                    println!("No changes against HEAD to review");
                }
            }
            Ok(Review::Interrupted) => {
                if security {
                    println!("Security review interrupted");
                } else {
                    println!("Review interrupted");
                }
            }
            Err(error) => {
                if security {
                    eprintln!("Cannot run security review: {error}");
                } else {
                    eprintln!("Cannot review: {error}");
                }
            }
        }
    }

    pub(crate) async fn handoff(&mut self, path: Option<&Path>, terminal: &mut Terminal) {
        if path.is_some()
            && let Err(error) = self.state.check_persistence()
        {
            eprintln!("Cannot save handoff: {error}");
            return;
        }
        let next = match path {
            Some(path) => match Session::create(path, self.config.clone()) {
                Ok(created) => Some(created),
                Err(error) => {
                    eprintln!("Cannot create session {}: {error}", path.display());
                    return;
                }
            },
            None => None,
        };
        let mut state = sessions::ConversationState::new(next);
        if let Some(worktree) = self.state.journal.context().worktree.clone()
            && let Err(error) = state.journal.bind_worktree(worktree, None)
        {
            eprintln!("Cannot save session worktree: {error}");
            return;
        }
        if self.handoff.is_none() {
            *self.handoff = Some(handoff_brief(
                &self.state.history.0,
                self.state.history.1.as_ref(),
                self.state.journal.task_inputs(),
            ));
        }
        let previous = self.state.journal.is_saved();
        self.background.reset().await;
        self.state.switch_conversation(state);
        self.api.advisor_availability.reset_pairing();
        *self.save_next = path.is_none() && self.automatic_storage;
        self.switch_hook_session(path, None, *self.save_next);
        self.side_thread.clear();
        self.subagent_followups.clear();
        terminal.file_read_state.clear();
        terminal.clear_context_usage();
        println!("The next prompt starts a fresh context with a summary of this conversation.");
        match path {
            Some(path) => println!(
                "Later turns are logged to {}.",
                tui::safe_text(&path.display().to_string())
            ),
            None if *self.save_next => {
                println!("Later turns are saved automatically as a new session.");
            }
            None if previous => {
                println!("Later turns are not saved; use /save <path> to keep them.");
            }
            None => {}
        }
        if previous {
            println!("The previous session file keeps the earlier history unchanged.");
        }
    }
}
