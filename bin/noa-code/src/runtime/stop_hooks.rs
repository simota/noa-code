use super::*;

impl Terminal {
    pub(super) fn run_stop_hooks<'a>(
        &'a mut self,
        check: StopCheck<'a>,
        interrupt: Option<&'a Interrupt>,
        journal: Option<&'a mut dyn MessageLog>,
    ) -> BoxFuture<'a, std::io::Result<HookFeedback>> {
        Box::pin(async move {
            let check = StopCheck {
                last_assistant_message: if check.last_assistant_message.trim().is_empty() {
                    self.last_user_message
                        .as_deref()
                        .unwrap_or(check.last_assistant_message)
                } else {
                    check.last_assistant_message
                },
                ..check
            };
            let mut feedback =
                crate::sdk_hooks::before_stop(self.tool_hooks.as_ref(), check, interrupt).await;
            if feedback.stop_after.is_none()
                && feedback.context.is_empty()
                && !self.goal.clear_requested()
            {
                let evaluate = async {
                    if self.background.has_running_tasks() {
                        self.goal.defer_for_background(
                            Instant::now(),
                            &self.background,
                            &mut feedback,
                        );
                    } else {
                        self.goal.before_stop(check, &mut feedback, interrupt).await;
                    }
                };
                tokio::select! {
                    biased;
                    () = self.wait_for_queued_goal_input() => {},
                    () = evaluate => {},
                }
            }
            self.clear_running_goal(journal)?;
            Ok(feedback)
        })
    }

    pub(super) fn report_stop_failure<'a>(
        &'a mut self,
        failure: StopFailure<'a>,
        interrupt: Option<&'a Interrupt>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let input = self.goal_worker_input.as_deref();
            if !self.goal.clear_requested()
                && !interrupt.is_some_and(Interrupt::requested)
                && let Some(notice) = self.goal.on_failure(&failure, Instant::now(), || {
                    input.is_none_or(|input| {
                        match crate::background_sessions::has_attachment(input) {
                            Ok(attached) => attached,
                            Err(error) => {
                                eprintln!("Cannot check the goal's terminal attachment: {error}");
                                false
                            }
                        }
                    })
                })
            {
                self.on_tool_notice(notice);
            }
            if (self.display_turn.is_some() || self.structured_output.is_some())
                && let StopFailure::Request(request) = &failure
                && !matches!(request.error, ModelError::ContextOverflow(_))
            {
                let kind = crate::sdk_hooks::failure_kind(&request.error);
                if let Some(output) = &mut self.structured_output {
                    output.set_api_error_kind(kind);
                }
                if self.display_turn.is_some()
                    && let Ok(mut message) = DisplayMessage::new()
                {
                    let original = format!("API Error: {request}");
                    let display = self
                        .display_batch(&mut message, &original, true, interrupt)
                        .await
                        .filter(|_| !self.verbose_display)
                        .unwrap_or(original);
                    if let Some(output) = &mut self.structured_output {
                        output.api_error(&display, kind);
                    } else if !self.final_only {
                        self.end_response();
                        self.render_text(&display);
                        self.failure_shown = true;
                    }
                    if let Some(turn) = &mut self.display_turn {
                        turn.failure = Some(display);
                    }
                }
            }
            crate::sdk_hooks::stop_failure(self.tool_hooks.as_ref(), failure, interrupt).await;
        })
    }
}
