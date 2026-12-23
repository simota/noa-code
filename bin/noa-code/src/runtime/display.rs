use super::*;

pub(super) struct DisplayTurn {
    pub(super) id: String,
    pub(super) message: Option<DisplayMessage>,
    pub(super) report: Option<(String, String)>,
    pub(super) failure: Option<String>,
}

pub(super) struct DisplayMessage {
    pub(super) id: String,
    pub(super) index: usize,
    pub(super) pending: String,
}

impl DisplayMessage {
    pub(super) fn new() -> std::io::Result<Self> {
        Ok(Self {
            id: crate::managed_sessions::random_session_id()?,
            index: 0,
            pending: String::new(),
        })
    }

    pub(super) fn complete_lines(&mut self) -> Option<String> {
        let end = self.pending.rfind('\n')? + 1;
        Some(self.pending.drain(..end).collect())
    }
}

impl Terminal {
    pub(super) fn display_hooks(&self) -> Option<&crate::sdk_hooks::ToolHooks> {
        self.tool_hooks
            .as_ref()
            .filter(|hooks| hooks.has_message_display())
    }

    pub(super) fn begin_display_turn(&mut self) {
        self.display_turn = self
            .display_hooks()
            .and_then(|_| crate::managed_sessions::random_session_id().ok())
            .map(|id| DisplayTurn {
                id,
                message: None,
                report: None,
                failure: None,
            });
    }

    pub(crate) fn display_report(&mut self, outcome: &mut Outcome) -> bool {
        let Some(turn) = self.display_turn.take() else {
            return false;
        };
        if matches!(outcome.stop, StopReason::Failed(_)) {
            if let Some(display) = turn.failure {
                outcome.final_text = display;
                return true;
            }
        } else if let Some((original, display)) = turn.report
            && outcome
                .final_text
                .strip_prefix(&original)
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with("\n\n"))
        {
            outcome.final_text.replace_range(..original.len(), &display);
        }
        false
    }

    pub(super) fn display_batch<'a>(
        &'a self,
        message: &'a mut DisplayMessage,
        delta: &'a str,
        final_batch: bool,
        interrupt: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, Option<String>> {
        let turn = self.display_turn.as_ref();
        let hooks = self.display_hooks();
        Box::pin(async move {
            let index = message.index;
            message.index += 1;
            hooks?
                .message_display(
                    &turn?.id,
                    &message.id,
                    (index, final_batch, delta),
                    interrupt,
                )
                .await
        })
    }

    pub(super) async fn display_assistant(
        &mut self,
        message: &Message,
        interrupt: Option<&Interrupt>,
    ) -> Option<String> {
        self.display_hooks()?;
        let batch = self.display_turn.as_mut()?.message.take();
        let original = noa_code_agent::response_text(&message.blocks);
        if original.is_empty() {
            return None;
        }
        if self.final_only {
            let mut message = DisplayMessage::new().ok()?;
            let display = self
                .display_batch(&mut message, &original, true, interrupt)
                .await?;
            self.display_turn.as_mut().expect("display turn").report =
                Some((original, display.clone()));
            return Some(display);
        }
        let mut message = match batch {
            Some(batch) => batch,
            None => {
                self.on_stream_text(&original).await;
                self.display_turn.as_mut()?.message.take()?
            }
        };
        let tail = std::mem::take(&mut message.pending);
        let display = self
            .display_batch(&mut message, &tail, true, interrupt)
            .await;
        self.render_text(if self.verbose_display {
            &tail
        } else {
            display.as_deref().unwrap_or(&tail)
        });
        None
    }

    pub(super) fn record_text(&mut self, text: &str) {
        if let Some(transcript) = &self.transcript {
            transcript.text(text);
        }
        if let Some(output) = &mut self.structured_output {
            output.partial_text(text);
        }
    }

    pub(super) fn render_text(&mut self, text: &str) {
        if self.final_only || text.is_empty() {
            return;
        }
        let mut out = std::io::stdout();
        if self.rich {
            let text = tui::safe_text(text);
            let fullscreen = self.fullscreen();
            if !self.response_open {
                if !fullscreen {
                    let _ = write!(out, "\r\n");
                    if tui::render::color_enabled() {
                        self.response_line.begin_reply();
                    } else {
                        let _ = write!(out, "● Assistant\r\n");
                    }
                }
                tui::set_activity("Writing the reply");
                self.response_open = true;
                self.last_line = LastLine::Response;
            }
            if fullscreen {
                return;
            }
            let _ = self.response_line.append(&mut out, &text);
            if !text.contains('\n') {
                return;
            }
        } else if tui::screen_reader::enabled() {
            if !self.response_open {
                tui::screen_reader::prepark();
                let _ = out.write_all(b"assistant: ");
                self.response_open = true;
            }
            let text = tui::safe_text(text);
            if self.response_line.buffered() {
                let _ = self.response_line.append(&mut out, &text);
            } else {
                let _ = out.write_all(text.as_bytes());
            }
        } else if out.is_terminal() {
            let text = tui::safe_text(text);
            if self.response_line.buffered() {
                let _ = self.response_line.append(&mut out, &text);
            } else {
                let _ = out.write_all(text.as_bytes());
            }
        } else {
            let _ = out.write_all(text.as_bytes());
        }
        let _ = out.flush();
    }

    pub(super) fn record_message(
        &mut self,
        message: &Message,
        stop: Option<&StopReason>,
        display: Option<&str>,
    ) {
        if let Some(links) = &self.footer_links {
            links.observe(message, display);
        }
        if stop == Some(&StopReason::EndTurn)
            && message.role == noa_code_core::Role::Assistant
            && let Some(request) = &mut self.idle_request
        {
            request.finished = true;
            request.messages.push(message.clone());
        }
        if let Some(transcript) = &self.transcript {
            transcript.message(message);
        }
        if let Some(context) = &self.live_context {
            context.write().expect("live context").append(message);
        }
        if let Some(context) = &self.side_context {
            context.append(message);
        }
        if let Some(output) = &mut self.structured_output {
            output.message(message, stop, display);
        }
        if message.role == noa_code_core::Role::User {
            self.show_incoming_peers(message);
        }
    }
}

impl Terminal {
    pub(super) fn note_user_input(&mut self, message: &Message) {
        let peer_messages = message
            .blocks
            .iter()
            .filter(|block| {
                matches!(block, Block::ModelContext(context) if context.starts_with(peer_messaging::MESSAGE_PREFIX))
            })
            .count();
        self.peer_batch_remaining = peer_messaging::MAX_ACCEPTED.saturating_sub(peer_messages);
        if let Some((workspace, _)) = &self.diff_workspace {
            workspace.begin_turn();
        }
        if let Some(transcript) = &self.transcript {
            transcript.message(message);
        }
        if !self.final_only {
            for block in &message.blocks {
                if let Block::ModelContext(context) = block {
                    let Some((label, notice)) = crate::ide::context_notice(context)
                        .map(|notice| ("IDE", notice))
                        .or_else(|| {
                            crate::mcp::channels::notice(context)
                                .map(|notice| ("MCP channel", notice))
                        })
                    else {
                        continue;
                    };
                    if self.rich {
                        self.notice(label, &notice, Color::Cyan);
                    } else {
                        self.end_response();
                        println!("{label} · {}", tui::safe_text(&notice));
                    }
                }
            }
        }
        self.show_incoming_peers(message);
        if let Some(checkpoint) = self.pending_checkpoint.take()
            && let Some(history) = &self.file_rewind
        {
            history.append(checkpoint);
        }
        if let Some(context) = &self.side_context {
            context.append(message);
        }
        if let Some(context) = &self.live_context {
            context.write().expect("live context").append(message);
        }
    }
}
