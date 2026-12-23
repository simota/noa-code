use super::*;

impl Terminal {
    pub(crate) fn show_peer_notice(&mut self, notice: &str) {
        if self.structured_output.is_none()
            && let Some(transcript) = &self.transcript
        {
            transcript.notice("Peer", notice, tui::transcript::Tone::Info);
        }
        self.print_peer_notice(notice);
    }

    fn print_peer_notice(&mut self, notice: &str) {
        if let Some(output) = &mut self.structured_output {
            output.event(serde_json::json!({
                "type": "system", "subtype": "peer_notification", "content": notice,
            }));
        } else if self.rich && !self.final_only {
            self.notice("Peer", notice, Color::Cyan);
        } else {
            eprintln!("Peer · {}", tui::safe_text(notice));
        }
    }

    pub(crate) fn show_peer_notices(
        &mut self,
        notices: Vec<peer_messaging::PeerNotice>,
        after: usize,
        mut log: Option<&mut dyn MessageLog>,
    ) -> io::Result<()> {
        for notice in notices {
            match notice {
                peer_messaging::PeerNotice::HeldIdle(text) => {
                    if let Some(log) = log.as_deref_mut() {
                        log.record_peer_idle_notice(after, &text)?;
                    }
                    if let Some(transcript) = &self.transcript {
                        transcript.peer_idle_notice(&text);
                    }
                    self.print_peer_notice(&text);
                }
                peer_messaging::PeerNotice::Display(text) => self.show_peer_notice(&text),
            }
        }
        Ok(())
    }

    pub(crate) async fn review_peer_messages(&mut self, review: bool, limit: usize) -> Vec<Block> {
        let Some(peers) = self.mcp.as_ref().and_then(|mcp| mcp.peers.clone()) else {
            return Vec::new();
        };
        let mut approved = Vec::new();
        loop {
            let (notices, held) = match peers.held_activity(review && approved.len() < limit) {
                Ok(activity) => activity,
                Err(error) => {
                    self.show_peer_notice(&format!("Cannot read held peer messages: {error}"));
                    break;
                }
            };
            for notice in notices {
                self.show_peer_notice(&notice);
            }
            let Some(held) = held else { break };
            self.end_response();
            let decision = tokio::select! {
                _ = peers.wait_for_review_change(&held) => continue,
                answer = tui::confirm_peer_delivery(&held.preview, self.rich, held.deadline) => match answer {
                    Ok(decision) => decision,
                    Err(error) => {
                        self.show_peer_notice(&format!("Cannot review the peer message: {error}"));
                        Some(false)
                    }
                },
            };
            match peers.resolve_held(&held.id, decision) {
                Ok(block) => approved.extend(block),
                Err(error) => {
                    self.show_peer_notice(&format!("Cannot record the peer decision: {error}"));
                    break;
                }
            }
            if decision.is_none() {
                self.show_peer_notice("Peer message expired.");
            }
            if active_interrupt().is_some_and(|interrupt| interrupt.requested()) {
                break;
            }
        }
        approved
    }

    pub(super) fn show_incoming_peers(&mut self, message: &Message) {
        if self.final_only && self.structured_output.is_none() {
            return;
        }
        for block in &message.blocks {
            let Block::ModelContext(context) = block else {
                continue;
            };
            let Some((sender, body)) = peer_messaging::message(context) else {
                continue;
            };
            if let Some(output) = &mut self.structured_output {
                output.peer_message(&sender, &body);
            } else {
                let title = format!(
                    "Message from {}",
                    tui::safe_text(&sender).replace(['\n', '\t'], " ")
                );
                let body = tui::safe_text(&body);
                let verbose = self.verbose_output.enabled();
                let text = if verbose {
                    format!("{title}: {body}")
                } else {
                    let width = usize::from(tui::prompt_size().0).saturating_sub(1);
                    peer_messaging::conversation_preview(&title, &body, width).0
                };
                self.end_response();
                if self.rich {
                    let mut out = io::stdout().lock();
                    let _ = write!(out, "\r");
                    let text = text.replace('\n', "\r\n");
                    let color = if verbose {
                        Color::Grey
                    } else {
                        Color::DarkGrey
                    };
                    let _ = tui::label(&mut out, &text, color);
                    let _ = write!(out, "\r\n");
                    let _ = out.flush();
                } else {
                    println!("{text}");
                }
            }
        }
    }
}
