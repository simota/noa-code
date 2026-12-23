use super::Transcript;
use super::edit_reviews::{EDIT_REVIEWS, EditReviews};
use super::focus::FocusContent;
use super::fullscreen::{FullscreenRows, FullscreenScroll};
use super::section::Kind;
use super::view::{Action, View};
use crate::sessions;
use crate::side_questions::{Exchange, WorkingContext};
use crate::tui::{InputMode, issue_links, safe_text, terminal_events as event};
use crate::wall_clock::TimeFormat;
use crossterm::event::{Event, KeyCode, KeyEventKind};
use noa_code_agent::{GoalEvaluation, RecordedUsage};
use noa_code_core::{FileLineChanges, Message, Role};
use std::io;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::watch;

#[derive(Clone, Default)]
pub(crate) struct Live(pub(super) Arc<Mutex<Transcript>>, Option<SubagentContext>);

#[derive(Clone)]
pub(crate) struct LiveShell(Weak<Mutex<Transcript>>);

impl LiveShell {
    pub(crate) fn append(&self, chunk: &str) {
        const LIMIT: usize = 240_000;
        const OMITTED: &str = "… earlier shell output omitted\n";
        let Some(transcript) = self.0.upgrade() else {
            return;
        };
        let mut transcript = transcript.lock().expect("live shell transcript");
        let output = transcript.sections.last_mut().expect("live shell output");
        output.body.push_str(&safe_text(chunk));
        if output.body.len() > LIMIT {
            let start = output
                .body
                .ceil_char_boundary(output.body.len() - LIMIT + OMITTED.len());
            output.body.drain(..start);
            output.body.insert_str(0, OMITTED);
        }
        let end = transcript.sections.len() - 1;
        transcript.register_disclosure(end - 1, end);
    }

    pub(crate) fn output(&self) -> String {
        self.0.upgrade().map_or_else(String::new, |transcript| {
            transcript
                .lock()
                .expect("live shell transcript")
                .sections
                .last()
                .expect("live shell output")
                .body
                .clone()
        })
    }
}

#[derive(Clone)]
struct SubagentContext {
    pub(super) messages: WorkingContext,
    pub(super) changed: watch::Sender<()>,
}

pub(in crate::tui) enum AgentViewExit {
    Close,
    FollowUp,
    Fork(Exchange),
}

impl Live {
    pub(in crate::tui) fn help(topic: &str, advisor_enabled: bool) -> Self {
        Self(
            Arc::new(Mutex::new(Transcript::help(topic, advisor_enabled))),
            None,
        )
    }

    pub(in crate::tui) fn report(body: &str) -> Self {
        Self(Arc::new(Mutex::new(Transcript::report(body))), None)
    }

    pub(in crate::tui) fn update_report(&self, body: &str) {
        self.0.lock().expect("live report").sections[0].body = safe_text(body);
    }

    pub(crate) fn from_saved(saved: &noa_code_agent::SavedSession) -> Self {
        Self(
            Arc::new(Mutex::new(Transcript::from_saved(saved))),
            Some(SubagentContext {
                messages: WorkingContext::new(&saved.messages, saved.context.compaction.as_ref()),
                changed: Default::default(),
            }),
        )
    }

    pub(crate) fn subagent() -> Self {
        Self(
            Default::default(),
            Some(SubagentContext {
                messages: WorkingContext::new(&[], None),
                changed: Default::default(),
            }),
        )
    }

    pub(crate) fn side_context(&self) -> &WorkingContext {
        &self
            .1
            .as_ref()
            .expect("subagent side question context")
            .messages
    }

    pub(crate) fn subagent_changes(&self) -> watch::Receiver<()> {
        self.1
            .as_ref()
            .expect("subagent side question context")
            .changed
            .subscribe()
    }

    pub(crate) fn attached_text(&self) -> String {
        self.0
            .lock()
            .expect("live transcript")
            .plain_text_with_format(&TimeFormat::Auto)
    }

    pub(crate) fn seed_history(&self, history: &[Message]) {
        let mut transcript = self.0.lock().expect("live transcript");
        let presentation = std::mem::take(&mut transcript.presentation);
        *transcript = Transcript::from_messages(history, &[], &[], &[], &[], Default::default());
        transcript.presentation = presentation;
        self.side_context().replace(history);
        self.notify_change();
    }

    pub(crate) fn set_issue_host(&self, host: Option<issue_links::Host>) {
        self.0
            .lock()
            .expect("live transcript")
            .presentation
            .issue_host = host;
    }

    pub(in crate::tui) fn with_pr_url_template(self, template: Option<Arc<str>>) -> Self {
        self.0
            .lock()
            .expect("live transcript")
            .presentation
            .pr_url_template = template;
        self
    }

    pub(in crate::tui) fn with_max_prose_width(self, width: Option<usize>) -> Self {
        self.0
            .lock()
            .expect("live transcript")
            .presentation
            .max_prose_width = width;
        self
    }

    pub(in crate::tui) fn with_time_format(self, format: TimeFormat) -> Self {
        self.0
            .lock()
            .expect("live transcript")
            .presentation
            .time_format = format;
        self
    }

    pub(crate) async fn open_teammate(
        &self,
        mut ask: impl AsyncFnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        self.open_agent(None, true, async |question| {
            ask(question).await?;
            Ok(None)
        })
        .await?;
        Ok(())
    }

    pub(in crate::tui) async fn open_agent(
        &self,
        subagent: Option<&str>,
        can_ask: bool,
        mut ask: impl AsyncFnMut(&str) -> io::Result<Option<Exchange>>,
    ) -> io::Result<AgentViewExit> {
        let mut mode = Some(InputMode::enter()?);
        let mut view = View {
            subagent_label: subagent.map(|label| safe_text(label).replace(['\n', '\t'], " ")),
            side_questions: can_ask,
            ..View::default()
        };
        let mut redraw = true;
        let mut previous = None;
        loop {
            let snapshot = {
                let transcript = self.0.lock().expect("live transcript");
                let change = (
                    transcript.sections.len(),
                    transcript.partial.len(),
                    transcript.advisor_activity.clone(),
                );
                if redraw || previous.as_ref() != Some(&change) {
                    previous = Some(change);
                    redraw = false;
                    Some(transcript.clone())
                } else {
                    None
                }
            };
            if let Some(snapshot) = snapshot {
                view.draw(&snapshot)?;
            }
            if !event::poll(std::time::Duration::from_millis(150))? {
                continue;
            }
            let input = event::read()?;
            if let Event::Key(key) = input
                && key.kind == KeyEventKind::Press
                && key.modifiers.is_empty()
            {
                match key.code {
                    KeyCode::Enter if subagent.is_some() => return Ok(AgentViewExit::FollowUp),
                    KeyCode::Char('/') if can_ask => {
                        view.suspend();
                        drop(mode.take());
                        view.notice = None;
                        if let Some(command) = crate::tui::read_prefilled_reply("/").await? {
                            if let Some(question) = crate::tui::side_question(&command) {
                                if let Some(exchange) = ask(question).await? {
                                    return Ok(AgentViewExit::Fork(exchange));
                                }
                            } else {
                                view.notice =
                                    Some("Use /btw to ask about the conversation.".into());
                            }
                        }
                        mode = Some(InputMode::enter()?);
                        redraw = true;
                        continue;
                    }
                    _ => (),
                }
            }
            if let Some(action) = view.event(input)? {
                let snapshot = self.0.lock().expect("live transcript").clone();
                if !view.apply(&snapshot, action)? {
                    return Ok(AgentViewExit::Close);
                }
                redraw = true;
            }
        }
    }

    pub(crate) fn new(
        state: &sessions::ConversationState,
        input: Option<&crate::tui::Task>,
    ) -> Self {
        let mut transcript = Transcript::from_state(state);
        transcript.next_task = input
            .filter(|input| {
                !input.is_channel() && crate::tui::compact_command(&input.text).is_none()
            })
            .map(|input| (input.text.clone(), input.findings.clone()));
        transcript.scrollback.next = transcript.sections.len();
        Self(Arc::new(Mutex::new(transcript)), None)
    }

    pub(in crate::tui) fn start_shell(&self, prompt: &str) -> LiveShell {
        let mut transcript = self.0.lock().expect("live shell transcript");
        let first = transcript.sections.len();
        transcript.push(Kind::ShellPrompt, "You", prompt);
        transcript.push(Kind::ShellRunning, "Shell running", "");
        transcript.visible_messages += 1;
        transcript.register_disclosure(first, first + 1);
        LiveShell(Arc::downgrade(&self.0))
    }

    pub(in crate::tui) fn with_fullscreen_edit_reviews(self, fullscreen: bool) -> Self {
        self.0
            .lock()
            .expect("live transcript")
            .presentation
            .fullscreen_edit_reviews = fullscreen;
        self
    }

    pub(crate) fn edit_reviews(&self) -> EditReviews {
        let transcript = self.0.lock().expect("live transcript");
        EditReviews {
            edits: transcript.rejected_edits.clone(),
            fullscreen: transcript.presentation.fullscreen_edit_reviews,
            pending: Mutex::default(),
        }
    }

    pub(crate) fn text(&self, text: &str) {
        self.0
            .lock()
            .expect("live transcript")
            .partial
            .push_str(text);
        self.notify_change();
    }

    pub(crate) fn message(&self, message: &Message) {
        let mut transcript = self.0.lock().expect("live transcript");
        let _ = EDIT_REVIEWS.try_with(|reviews| {
            if let Some(reviews) = reviews {
                reviews.finish_message(&transcript, message);
            }
        });
        if let Some(context) = &self.1 {
            context.messages.append(message);
        }
        let input = message
            .has_user_input()
            .then(|| transcript.next_task.take())
            .flatten();
        if input.is_some() {
            transcript.scrollback.opening_prompt = Some(transcript.sections.len());
        }
        let metadata = (message.role == Role::Assistant)
            .then(|| transcript.next_reply.take())
            .flatten();
        transcript.append(
            message,
            input
                .as_ref()
                .map(|(text, findings)| (text.as_str(), findings.as_deref())),
            metadata.as_ref(),
        );
        self.notify_change();
    }

    pub(super) fn notify_change(&self) {
        if let Some(context) = &self.1 {
            context.changed.send_replace(());
        }
    }

    pub(crate) fn metered_reply(&self, usage: &RecordedUsage) {
        self.0.lock().expect("live transcript").next_reply = Some(usage.into());
    }

    pub(crate) fn goal_evaluation(&self, evaluation: &GoalEvaluation) {
        self.0
            .lock()
            .expect("live transcript")
            .goal_evaluation(evaluation);
        self.notify_change();
    }

    pub(crate) fn peer_idle_notice(&self, notice: &str) {
        self.0
            .lock()
            .expect("live transcript")
            .peer_idle_notice(notice);
        self.notify_change();
    }

    pub(crate) fn background(&self, notifications: &[String]) {
        if notifications.is_empty() {
            return;
        }
        let mut transcript = self.0.lock().expect("live transcript");
        for text in notifications {
            if let Some((heading, body)) = sessions::agent_message(text) {
                transcript.push_agent_message(&heading, &body);
            } else {
                transcript.push(Kind::Attachment, "Background task result", text);
            }
        }
        transcript.visible_messages += 1;
        transcript.message_index += 1;
        self.notify_change();
    }

    pub(crate) fn reset_partial(&self) {
        self.0.lock().expect("live transcript").partial.clear();
        self.notify_change();
    }

    pub(crate) fn advisor_activity(&self, status: Option<&str>) {
        self.0.lock().expect("live transcript").advisor_activity = status.map(safe_text);
        self.notify_change();
    }

    pub(crate) fn tool_line_changes(&self, changes: FileLineChanges) {
        if changes != FileLineChanges::default() {
            self.0
                .lock()
                .expect("live transcript")
                .line_changes
                .accumulate(changes);
        }
    }

    pub(in crate::tui) fn focus_content(&self) -> FocusContent {
        self.0.lock().expect("live transcript").focus_content()
    }

    pub(in crate::tui) fn fullscreen_rows(
        &self,
        size: (usize, usize),
        full: bool,
        auto_scroll: bool,
        scroll: &mut FullscreenScroll,
    ) -> FullscreenRows {
        self.0
            .lock()
            .expect("live transcript")
            .fullscreen_rows(size, full, auto_scroll, scroll)
    }

    pub(in crate::tui) fn open_snapshot(&self, view: View) -> io::Result<()> {
        let snapshot = self.0.lock().expect("live transcript").clone();
        snapshot.open_view(view)
    }

    pub(in crate::tui) fn latest_reply(&self) -> Option<String> {
        let transcript = self.0.lock().expect("live transcript");
        transcript
            .sections
            .iter()
            .rfind(|section| section.kind == Kind::Reply)
            .and_then(|section| section.body.lines().find(|line| !line.trim().is_empty()))
            .map(|line| line.chars().take(240).collect())
    }

    pub(in crate::tui) fn read(&self, view: &mut View, redraw: bool) -> io::Result<bool> {
        let expired = view.expire_shortcut();
        {
            let transcript = self.0.lock().expect("live transcript");
            let peers_changed = view.refresh_peer_inbox(transcript.message_index);
            if redraw || expired || peers_changed {
                view.draw(&transcript)?;
            }
        }
        while event::poll(std::time::Duration::ZERO)? {
            if let Some(action) = view.event(event::read()?)? {
                if matches!(action, Action::Editor) {
                    let text = view.plain_text(&self.0.lock().expect("live transcript"));
                    view.edit_transcript(&text);
                    view.draw(&self.0.lock().expect("live transcript"))?;
                    continue;
                }
                let transcript = self.0.lock().expect("live transcript");
                if !view.apply(&transcript, action)? {
                    return Ok(false);
                }
                view.draw(&transcript)?;
            }
        }
        Ok(true)
    }
}
