use super::{Action, View, link_notice};
use crate::tui::keybindings::{ChatKey, KeyContext, ScrollKey, TranscriptKey, WAITING_FOR_KEY};
use crate::tui::transcript::fullscreen::ScrollAction;
use crate::tui::transcript::{Transcript, search, shortcut};
use crate::tui::{mouse, safe_text};
use crate::{managed_sessions, sessions};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

impl View {
    pub(in crate::tui::transcript) fn scroll_binding(
        &mut self,
        binding: ScrollKey,
    ) -> io::Result<Option<Action>> {
        if let Some(action) = binding.movement(self.shown.len()) {
            return Ok(Some(match action {
                ScrollAction::Move(delta) => Action::Move(delta),
                ScrollAction::Start => Action::Start,
                ScrollAction::End => Action::End,
                ScrollAction::Stay => Action::Resize,
            }));
        }
        if binding == ScrollKey::Unbound {
            return Ok(Some(Action::Resize));
        }
        let selection = self
            .selection
            .as_mut()
            .expect("fullscreen transcript selection");
        Ok(
            match selection.binding(binding, &mut io::stdout().lock())? {
                mouse::SelectionKey::Ignored => None,
                mouse::SelectionKey::Handled => Some(Action::Resize),
                mouse::SelectionKey::Scroll(delta) => Some(Action::Move(delta)),
            },
        )
    }

    pub(in crate::tui::transcript) fn event(&mut self, event: Event) -> io::Result<Option<Action>> {
        if self.native_scrollback {
            let Event::Key(key) = event else {
                return Ok(None);
            };
            if key.kind != KeyEventKind::Press {
                return Ok(None);
            }
            let (binding, _) = self.keys.accept_in(key, KeyContext::TranscriptAndScroll);
            return Ok(
                (shortcut(key) || binding == ChatKey::Transcript(TranscriptKey::Exit))
                    .then_some(Action::Close),
            );
        }
        let editing = self.search.as_ref().is_some_and(search::Search::editing);
        if let Event::Mouse(pointer) = event {
            let enabled = self.search.is_some()
                && !editing
                && self
                    .mouse
                    .as_ref()
                    .is_some_and(mouse::Capture::clicks_enabled);
            if let Some(target) = self.link_mouse.pointer(pointer, enabled) {
                return Ok(Some(Action::KeyNotice(link_notice(
                    self.open_link(&target),
                ))));
            }
        } else {
            self.link_mouse.cancel();
        }
        if self.message_hover.event(self.mouse.as_ref(), &event) {
            return Ok(Some(Action::Resize));
        }
        let scroll = self.search.is_some() && !editing;
        let mut key_action = None;
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
        {
            if self.help_report
                && let Some(action) = self.help_key(key)
            {
                return Ok(Some(action));
            }
            let context = if editing || self.report_title.is_some() || self.scroll_speed.is_some() {
                KeyContext::Redraw
            } else if scroll {
                KeyContext::TranscriptAndScroll
            } else {
                KeyContext::Transcript
            };
            if let Some(action) = self.bound_key(key, context)? {
                if matches!(action, Action::Close)
                    && key.code == KeyCode::Char('c')
                    && key.modifiers == KeyModifiers::CONTROL
                {
                    key_action = Some(action);
                } else {
                    return Ok(Some(action));
                }
            }
        }
        if editing {
            return Ok(self.action(event, self.mouse.as_ref()));
        }
        if let Event::Mouse(event) = event
            && let Some((column, row)) = self.mouse.as_ref().and_then(|mouse| mouse.click(event))
            && column < 3
            && let Some(&(_, group, section)) = self.disclosures.iter().find(|entry| entry.0 == row)
        {
            if !self.expanded.remove(&group) {
                self.expanded.insert(group);
            }
            self.reveal = Some(section);
            self.selection = Some(mouse::Selection::default());
            return Ok(Some(Action::Resize));
        }
        if let Event::Mouse(mouse) = event
            && scroll
            && self.mouse.is_some()
            && let Some(binding) = self.keys.scroll_wheel(mouse)
            && let Some(action) = self.scroll_binding(binding)?
        {
            return Ok(Some(action));
        }
        let key_action = key_action.or_else(|| match &event {
            Event::Key(key) => self.action(Event::Key(*key), None),
            _ => None,
        });
        if let Some(selection) = &mut self.selection {
            let mut out = io::stdout().lock();
            let selected = match (&event, &self.mouse) {
                (Event::Mouse(event), Some(capture)) => {
                    selection
                        .mouse(capture, *event, &mut out, self.copy_on_select)?
                        .changed
                }
                (Event::Key(key), _) if key.kind != KeyEventKind::Release => {
                    let navigating = matches!(
                        key_action,
                        Some(
                            Action::Move(_)
                                | Action::Page(_)
                                | Action::HalfPage(_)
                                | Action::Prompt(_)
                                | Action::Start
                                | Action::End
                        )
                    );
                    match selection.key(*key, &mut out, navigating)? {
                        mouse::SelectionKey::Ignored => false,
                        mouse::SelectionKey::Handled => true,
                        mouse::SelectionKey::Scroll(delta) => return Ok(Some(Action::Move(delta))),
                    }
                }
                _ => false,
            };
            if selected {
                return Ok(Some(Action::Resize));
            }
        }
        if matches!(event, Event::Key(_)) {
            Ok(key_action)
        } else {
            Ok(self.action(event, self.mouse.as_ref()))
        }
    }

    fn help_key(&mut self, key: KeyEvent) -> Option<Action> {
        if let Some(action) = self
            .help_browser
            .as_ref()
            .filter(|_| key.code == KeyCode::Esc)
            .and_then(|browser| browser.filter_key(key))
        {
            return Some(action);
        }
        if let Some(action) = Self::help_binding(self.keys.try_accept_in(key, KeyContext::Help)) {
            return Some(action);
        }
        let browser = self.help_browser.as_ref()?;
        if let Some(action) = Self::help_binding(self.keys.try_accept_in(key, KeyContext::Tabs)) {
            return Some(action);
        }
        browser
            .filter_key(key)
            .or_else(|| browser.focus_key(key))
            .or_else(|| {
                if browser.list_focused() {
                    Self::help_binding(
                        self.keys
                            .try_accept_in(key, KeyContext::Select { text_field: true }),
                    )
                } else {
                    None
                }
            })
    }

    fn help_binding((binding, notice): (ChatKey, Option<String>)) -> Option<Action> {
        if let Some(notice) = notice {
            return Some(Action::KeyNotice(Some(notice)));
        }
        match binding {
            ChatKey::DismissHelp => Some(Action::Close),
            ChatKey::Waiting => Some(Action::KeyNotice(Some(WAITING_FOR_KEY.into()))),
            ChatKey::Canceled => Some(Action::KeyNotice(None)),
            ChatKey::Tab(key) => Some(Action::HelpTab(key)),
            ChatKey::Select(key) => Some(Action::HelpSelect(key)),
            _ => None,
        }
    }

    pub(super) fn bound_key(
        &mut self,
        key: KeyEvent,
        context: KeyContext,
    ) -> io::Result<Option<Action>> {
        let (binding, notice) = self.keys.accept_in(key, context);
        if let Some(notice) = notice {
            return Ok(Some(Action::KeyNotice(Some(notice))));
        }
        Ok(match binding {
            ChatKey::Redraw => Some(Action::Resize),
            ChatKey::Waiting => Some(Action::KeyNotice(Some(WAITING_FOR_KEY.into()))),
            ChatKey::Canceled => Some(Action::KeyNotice(None)),
            ChatKey::Scroll(binding) => return self.scroll_binding(binding),
            ChatKey::Transcript(TranscriptKey::Exit) => Some(Action::Close),
            ChatKey::Transcript(TranscriptKey::ToggleShowAll) => Some(Action::ToggleFull),
            _ => None,
        })
    }

    pub(in crate::tui::transcript) fn action(
        &self,
        event: Event,
        mouse: Option<&mouse::Capture>,
    ) -> Option<Action> {
        let searching = self.search.as_ref().is_some_and(search::Search::editing);
        let key = match event {
            Event::Mouse(event) => {
                let mouse = mouse?;
                let delta = if let Some(dialog) = &self.scroll_speed {
                    mouse.scroll_at_speed(event, dialog.lines(&self.wheel))
                } else {
                    mouse.scroll(event)
                };
                return delta.filter(|&delta| delta != 0).map(Action::Move);
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            Event::Resize(..) => return Some(Action::Resize),
            Event::Paste(_) if searching => return Some(Action::SearchEdit(event)),
            _ => return None,
        };
        if self.scroll_speed.is_some() {
            return match (key.code, key.modifiers) {
                (KeyCode::Left, KeyModifiers::NONE) => Some(Action::AdjustScrollSpeed(false)),
                (KeyCode::Right, KeyModifiers::NONE) => Some(Action::AdjustScrollSpeed(true)),
                (KeyCode::Char('r'), KeyModifiers::NONE) => Some(Action::ResetScrollSpeed),
                (KeyCode::Enter, KeyModifiers::NONE) => Some(Action::SaveScrollSpeed),
                (KeyCode::Esc | KeyCode::Char('q'), KeyModifiers::NONE)
                | (KeyCode::Char('c' | 'o'), KeyModifiers::CONTROL) => Some(Action::Close),
                _ => None,
            };
        }
        if shortcut(key) {
            return Some(Action::Close);
        }
        if searching {
            return Some(Action::SearchEdit(event));
        }
        if key.modifiers == KeyModifiers::CONTROL {
            match key.code {
                KeyCode::Char('c') if self.report_title.is_some() => return Some(Action::Close),
                KeyCode::Char('e') if self.report_title.is_some() => {
                    return Some(Action::ToggleFull);
                }
                KeyCode::Char('u') if self.search.is_some() => return Some(Action::HalfPage(-1)),
                KeyCode::Char('d') if self.search.is_some() => return Some(Action::HalfPage(1)),
                KeyCode::Char('b') if self.search.is_some() => return Some(Action::Page(-1)),
                KeyCode::Char('f') if self.search.is_some() => return Some(Action::Page(1)),
                _ => {}
            }
        }
        if self.search.is_some() && key.modifiers.difference(KeyModifiers::SHIFT).is_empty() {
            match key.code {
                KeyCode::Char('/') => return Some(Action::Find),
                KeyCode::Char('n') => return Some(Action::SearchJump(true)),
                KeyCode::Char('N') => return Some(Action::SearchJump(false)),
                KeyCode::Char('k') => return Some(Action::Move(-1)),
                KeyCode::Char('j') => return Some(Action::Move(1)),
                KeyCode::Char('b') => return Some(Action::Page(-1)),
                KeyCode::Char(' ') => return Some(Action::Page(1)),
                KeyCode::Char('g') => return Some(Action::Start),
                KeyCode::Char('G') => return Some(Action::End),
                KeyCode::Char('{') => return Some(Action::Prompt(-1)),
                KeyCode::Char('}') => return Some(Action::Prompt(1)),
                KeyCode::Char('?') => return Some(Action::ToggleHelp),
                KeyCode::Char('[') => return Some(Action::Scrollback),
                KeyCode::Char('v') => return Some(Action::Editor),
                _ => {}
            }
        }
        Some(match key.code {
            KeyCode::Esc | KeyCode::Char('q') if self.report_title.is_some() => Action::Close,
            KeyCode::Up => Action::Move(-1),
            KeyCode::Down => Action::Move(1),
            KeyCode::PageUp => Action::Page(-1),
            KeyCode::PageDown => Action::Page(1),
            KeyCode::Home => Action::Start,
            KeyCode::End => Action::End,
            _ => return None,
        })
    }

    pub(in crate::tui::transcript) fn apply(
        &mut self,
        transcript: &Transcript,
        action: Action,
    ) -> io::Result<bool> {
        self.notice = None;
        if let Some(browser) = &mut self.help_browser
            && browser.apply(&action)
        {
            return Ok(browser.chosen().is_none());
        }
        let height = self.shown.len().max(1);
        let bottom = self.total.saturating_sub(height);
        match action {
            Action::Close => return Ok(false),
            Action::HelpTab(_)
            | Action::HelpSelect(_)
            | Action::HelpFilter(_)
            | Action::HelpFilterClear => unreachable!("help browser action"),
            Action::Move(delta) | Action::Page(delta) | Action::HalfPage(delta) => {
                let stride = match action {
                    Action::Page(_) if self.search.is_some() => height,
                    Action::Page(_) => height.saturating_sub(1).max(1),
                    Action::HalfPage(_) => (height / 2).max(1),
                    _ => 1,
                };
                let target = self
                    .shown
                    .start
                    .saturating_add_signed(delta * stride as isize);
                self.top = (target < bottom).then_some(target);
            }
            Action::Start => self.top = Some(0),
            Action::End => self.top = None,
            Action::Prompt(direction) => {
                self.top = if direction < 0 {
                    self.prompts
                        .iter()
                        .rfind(|&&row| row < self.shown.start)
                        .copied()
                        .or(Some(0))
                } else {
                    self.prompts
                        .iter()
                        .find(|&&row| row > self.shown.start)
                        .copied()
                };
            }
            Action::ToggleFull => {
                self.full = !self.full;
                if let Some(selection) = &mut self.selection {
                    *selection = Default::default();
                }
            }
            Action::ToggleHelp => self.help = !self.help,
            Action::Scrollback => {
                self.suspend();
                self.native_scrollback = true;
                let mut stdout = io::stdout().lock();
                write!(
                    stdout,
                    "\r\n{}\r\n",
                    self.plain_text(transcript).replace('\n', "\r\n")
                )?;
                write!(
                    stdout,
                    "Transcript written to terminal scrollback · Ctrl+O returns to the prompt\r\n"
                )?;
                stdout.flush()?;
            }
            Action::Editor => self.edit_transcript(&self.plain_text(transcript)),
            Action::Find => self
                .search
                .as_mut()
                .unwrap()
                .open(self.top, self.shown.start),
            Action::SearchEdit(event) => self.search.as_mut().unwrap().edit(event, &mut self.top),
            Action::SearchJump(forward) => self.search.as_mut().unwrap().jump(forward),
            Action::AdjustScrollSpeed(_) | Action::ResetScrollSpeed => {
                let dialog = self.scroll_speed.as_mut().expect("scroll speed dialog");
                if let Action::AdjustScrollSpeed(faster) = action {
                    dialog.adjust(&self.wheel, faster);
                } else {
                    dialog.selected = None;
                }
            }
            Action::SaveScrollSpeed => {
                let dialog = self.scroll_speed.as_ref().expect("scroll speed dialog");
                match self.wheel.save(dialog.selected) {
                    Ok(()) => return Ok(false),
                    Err(error) => {
                        self.notice = Some(
                            safe_text(&format!("Cannot save scroll speed: {error}"))
                                .replace(['\n', '\t'], " "),
                        )
                    }
                }
            }
            Action::KeyNotice(notice) => self.notice = notice,
            Action::Resize => {}
        }
        Ok(true)
    }

    pub(in crate::tui::transcript) fn edit_transcript(&mut self, text: &str) {
        self.suspend();
        self.notice = open_in_editor(text)
            .err()
            .map(|error| safe_text(&error.to_string()).replace(['\n', '\t'], " "));
    }
}

fn open_in_editor(text: &str) -> io::Result<()> {
    struct Temporary(PathBuf);
    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join("conversation.txt"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    let path = std::env::temp_dir().join(format!(
        "noa-code-{}",
        managed_sessions::random_session_id()?
    ));
    std::fs::DirBuilder::new().mode(0o700).create(&path)?;
    let directory = Temporary(path);
    let path = directory.0.join("conversation.txt");
    sessions::write_private(&path, text)?;
    match crate::tui::open_in_editor(&path, true, "noa-code-transcript")? {
        Some(status) if status.success() => Ok(()),
        Some(_) => Err(io::Error::other(
            "The transcript editor did not complete successfully.",
        )),
        None => Err(io::Error::other(
            "Set VISUAL or EDITOR to open the transcript.",
        )),
    }
}
