use super::*;

impl Terminal {
    pub fn emit_background_events(&mut self) {
        for event in self.background.events() {
            let sdk = match event {
                background_tasks::Event::Started(started) => {
                    if self.live_background
                        && let Some(session) = started["tmux_session"].as_str()
                    {
                        let attach = format!("tmux attach-session -t {}", tui::safe_text(session));
                        if self.rich {
                            self.announce("View teammates", &attach, tui::transcript::Tone::Info);
                        } else {
                            eprintln!("View teammates  {attach}");
                        }
                    }
                    started
                }
                background_tasks::Event::MonitorActivity
                | background_tasks::Event::HookRewake
                | background_tasks::Event::TeamMail
                | background_tasks::Event::PluginInstallReady => continue,
                background_tasks::Event::Progress(event) => event,
                background_tasks::Event::PluginNotice(message) => {
                    if self.rich {
                        self.announce("Plugins", &message, tui::transcript::Tone::Info);
                    } else {
                        eprintln!("\n{}", tui::safe_text(&message));
                    }
                    continue;
                }
                background_tasks::Event::Finished { sdk } => {
                    if self.live_background
                        && let Some(summary) = sdk["summary"].as_str()
                    {
                        if self.rich {
                            self.announce("Background task", summary, tui::transcript::Tone::Info);
                        } else {
                            eprintln!("\nBackground task  {}", tui::safe_text(summary));
                        }
                    }
                    sdk
                }
            };
            if let Some(output) = &mut self.structured_output {
                output.event(sdk);
            }
        }
    }

    pub async fn finish_background(&mut self) {
        self.background.exit_and_wait().await;
        self.emit_background_events();
        if let Some(hooks) = &self.model_switch_hooks {
            hooks
                .directories
                .take_post_model_switch(crate::model_switch_hooks::POST_WAIT)
                .await;
        }
    }

    pub(super) async fn wait_for_background(&self) -> bool {
        let wait = async {
            tokio::select! {
                biased;
                () = self.wait_for_queued_goal_input() => false,
                ready = self.background.wait_for_report() => ready,
            }
        };
        if let Some(interrupt) = self.interrupt() {
            interrupt.until(wait).await.unwrap_or(false)
        } else {
            wait.await
        }
    }

    pub(super) async fn wait_for_queued_goal_input(&self) {
        let Some(control) = self.goal.turn_control() else {
            return std::future::pending().await;
        };
        control
            .wait_for_input(|| match self.worker_turn_queue.as_ref() {
                Some(queue) => queue.has_goal_follow_up(),
                None => self
                    .pending_inputs
                    .as_ref()
                    .is_some_and(|(queue, ..)| queue.has_goal_follow_up()),
            })
            .await;
    }

    pub(super) fn take_background_model_context(&self) -> Vec<String> {
        let mut context = self.background.take_monitor_context();
        context.extend(self.background.take_hook_reminders());
        context
    }
}
