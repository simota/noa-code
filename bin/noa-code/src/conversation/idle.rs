use std::io::{self, IsTerminal};

use noa_code_agent::{Observer, is_conversation_ended};
use noa_code_noa::AgentState;

use crate::approval_dialog::{approve_action, approve_action_tui};
use crate::conversation::{Conversation, idle_background};
use crate::runtime::{Compaction, IdleModel, Terminal, TurnInterrupt};
use crate::sdk_hooks::CompactTrigger;
use crate::startup_input::session_start_input;
use crate::{scheduled_tasks, sdk_hooks, tui};

impl Conversation<'_, '_> {
    fn goal_idle_allowed(&self, terminal: &Terminal) -> bool {
        scheduled_tasks::can_fire(self.state.history.1.as_ref())
            && terminal.goal_idle_allowed(self.model_controls.settings)
    }

    pub(crate) fn idle_deadline(&self, terminal: &Terminal) -> Option<std::time::Instant> {
        self.idle_compaction_deadline(terminal)
            .into_iter()
            .chain(
                terminal
                    .goal
                    .idle_deadline()
                    .filter(|_| self.goal_idle_allowed(terminal)),
            )
            .min()
    }

    pub(crate) async fn run_idle_work(
        &mut self,
        terminal: &mut Terminal,
        composer: Option<&mut tui::Composer>,
    ) -> io::Result<bool> {
        let approve = if composer.is_some() {
            approve_action_tui
        } else {
            approve_action
        };
        if idle_background(terminal, self.state, approve)? {
            return Ok(true);
        }
        if self.goal_idle_allowed(terminal)
            && let Some(notice) = terminal
                .goal
                .queue_idle_wakeup(std::time::Instant::now(), &terminal.background)
        {
            terminal.on_tool_notice(notice);
            return Ok(true);
        }
        self.compact_while_idle(terminal, composer).await?;
        Ok(false)
    }

    fn idle_compaction_deadline(&self, terminal: &Terminal) -> Option<std::time::Instant> {
        if self
            .state
            .history
            .1
            .as_ref()
            .is_some_and(is_conversation_ended)
        {
            return None;
        }
        let minimum = self.config_controls.idle_compaction_threshold()?;
        let model = IdleModel::new(
            &self.runtime.agent,
            self.config,
            self.model_controls.thinking(),
        );
        if self
            .model_controls
            .compact_only_on_overflow(self.provider, &model.name)
        {
            return None;
        }
        terminal.idle_compaction_deadline(&model, &self.state.history, minimum)
    }

    async fn compact_while_idle(
        &mut self,
        terminal: &mut Terminal,
        mut composer: Option<&mut tui::Composer>,
    ) -> io::Result<()> {
        let due = self
            .idle_compaction_deadline(terminal)
            .is_some_and(|deadline| deadline <= std::time::Instant::now());
        let request = terminal.take_idle_request();
        let Some(request) = request.filter(|_| due) else {
            return Ok(());
        };
        let interrupt = TurnInterrupt::start()?;
        terminal.compaction_hooks = (self.directories.has_compaction_prompt()
            || self.directories.has_compaction_hooks()
            || self
                .directories
                .has_start_hooks(sdk_hooks::StartSource::Compact))
        .then(|| {
            let id = self.directories.session_id().unwrap_or_default();
            sdk_hooks::CompactionHooks {
                input: session_start_input(
                    &id,
                    &self.config.cwd,
                    &self.state.journal,
                    &self.runtime.permissions,
                    self.config,
                ),
                sdk: None,
                directories: self.directories.clone(),
                cwd: self.config.cwd.clone(),
                files: self.context_files.clone(),
                prompt_id: None,
            }
        });
        let approve = if composer.is_some() {
            approve_action_tui
        } else {
            approve_action
        };
        let transcript = composer
            .as_ref()
            .map(|composer| composer.live_transcript(self.state, None));
        terminal.working_status = composer.as_deref_mut().and_then(|composer| {
            composer.prepare_working_status(self.state, terminal.latest_usage())
        });
        let work = async {
            match self
                .runtime
                .compact_while_idle(request, &mut self.state.journal, terminal)
                .await
            {
                Ok(Compaction::Summary(summary)) => {
                    self.state.compact(summary)?;
                    terminal.clear_context_usage();
                    self.side_thread.clear();
                    let summary = self
                        .state
                        .journal
                        .compaction()
                        .expect("recorded idle compaction")
                        .summary()
                        .to_owned();
                    terminal
                        .after_compaction(
                            CompactTrigger::Auto,
                            &summary,
                            Some(interrupt.token()),
                            Some(&mut self.state.journal),
                        )
                        .await;
                    println!("Compacted while idle.");
                }
                Ok(_) => (),
                Err(error) => eprintln!(
                    "Cannot compact idle conversation: {}",
                    tui::safe_text(&error.to_string())
                ),
            }
            Ok::<(), io::Error>(())
        };
        let work = self
            .background
            .serve(approve, io::stderr().is_terminal(), true, work);
        let result = tui::while_working(composer, transcript.as_ref(), work).await;
        terminal.working_status = None;
        terminal.compaction_hooks = None;
        terminal.reporter.report(AgentState::Idle);
        result?
    }
}
