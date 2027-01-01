use std::collections::VecDeque;
use std::future::Future;
use std::io::{self, IsTerminal, Write};
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crossterm::cursor::MoveToColumn;
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, KeyEvent};
use crossterm::execute;
use crossterm::terminal::{Clear, ClearType};
use unicode_width::UnicodeWidthChar;

use super::keybindings::{ChatInput, ChatKey};
use super::{
    Action, Editor, Event, InputMode, KeyCode, KeyEventKind, KeyModifiers, QueuedDraft,
    RECALL_LIMIT_NOTICE, RecallLimit, Task, VimKey, active_interrupt, event, exit_confirmation,
    prompt_size, safe_text, screen_reader, working,
};
use super::{editor, history_search};
use crate::sessions::ConversationState;

fn shown(ch: &char) -> &[char] {
    match ch {
        '\t' => &[' '; 4],
        '\n' => &['\\', 'n'],
        _ => std::slice::from_ref(ch),
    }
}

fn echo_plain_reply(ch: char) {
    eprint!("{}", shown(&ch).iter().collect::<String>());
}

#[derive(Default)]
pub(super) struct Input {
    editor: Editor,
    redraw_line: bool,
}

impl Input {
    pub(super) fn sync_vim(&mut self, preferences: &crate::settings::VimPreferences) {
        self.editor.sync_vim(preferences);
    }

    pub(super) fn vim_reply_key(&mut self, key: KeyEvent) -> io::Result<Option<KeyEvent>> {
        let Some(previous) = self.editor.vim_mode() else {
            return Ok(Some(key));
        };
        let layout = self.editor.layout(usize::MAX);
        match self.editor.vim_key(key, &layout) {
            VimKey::Pass(key) => return Ok(Some(key)),
            VimKey::Error(message) => eprint!("\r\n{message}\r\n"),
            _ => (),
        }
        if let Some(mode) = self.editor.vim_mode().filter(|&mode| mode != previous) {
            eprint!("\r\nVim {mode}\r\n");
            self.redraw_line = false;
        }
        self.redraw_draft("Answer: ")?;
        Ok(None)
    }

    pub(super) fn take(&mut self) -> String {
        self.editor.take()
    }

    pub(super) fn edit_reply(&mut self, event: Event) -> io::Result<Action> {
        self.editor.track_kill_sequence(&event);
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
        {
            match (key.code, key.modifiers.contains(KeyModifiers::CONTROL)) {
                (KeyCode::Enter, _) | (KeyCode::Char('j'), true) => return Ok(Action::Submit),
                (KeyCode::Char('d'), true) => {
                    return Ok(if self.editor.text().is_empty() {
                        Action::Exit
                    } else {
                        Action::Submit
                    });
                }
                _ => (),
            }
        }
        self.edit(event, Some(""))?;
        io::stderr().flush()?;
        Ok(Action::Continue)
    }

    pub(super) fn echo_draft(&mut self, prefix: &str) -> io::Result<()> {
        self.redraw_line = false;
        if !self.editor.at_end() {
            return self.draw_line(prefix);
        }
        eprint!("{prefix}");
        for &ch in self.editor.text() {
            echo_plain_reply(ch);
        }
        io::stderr().flush()
    }

    pub(super) fn edit_external_draft(&mut self, reply: Option<&str>) {
        eprint!("\r\n");
        let draft = self.editor.text().iter().collect::<String>();
        match editor::edit_draft_with_reference(&draft, reply) {
            Ok(edited) => self.editor.apply_external_edit(&edited),
            Err(error) => eprintln!("{}", safe_text(&error.to_string())),
        }
    }

    fn draw_line(&mut self, prefix: &str) -> io::Result<()> {
        self.draw_line_with_suggestion(prefix, None)
    }

    fn draw_line_with_suggestion(
        &mut self,
        prefix: &str,
        suggestion: Option<&str>,
    ) -> io::Result<()> {
        let width = usize::from(prompt_size().0);
        let prefix = &prefix[..prefix.len().min(width.saturating_sub(3))];
        let mut visible = Vec::new();
        let mut cursor = 0;
        for (index, ch) in self.editor.text().iter().enumerate() {
            let chars = shown(ch);
            visible.extend_from_slice(chars);
            if index < self.editor.cursor() {
                cursor += chars.len();
            }
        }
        let line_width = width.saturating_sub(prefix.len() + 1).max(1);
        let layout = Editor::layout_text(&visible, cursor, line_width);
        let line: String = visible[layout.rows[layout.cursor_row].clone()]
            .iter()
            .collect();
        let mut out = io::stderr().lock();
        execute!(out, MoveToColumn(0), Clear(ClearType::CurrentLine))?;
        write!(out, "{prefix}{line}")?;
        if let Some(suggestion) = suggestion {
            let width =
                line_width.saturating_sub(unicode_width::UnicodeWidthStr::width(line.as_str()));
            super::label(
                &mut out,
                &super::clip_with_ellipsis(suggestion, width),
                crossterm::style::Color::Grey,
            )?;
        }
        execute!(
            out,
            MoveToColumn((prefix.len() + layout.cursor_column) as u16)
        )?;
        self.redraw_line = true;
        Ok(())
    }

    fn redraw_draft(&mut self, prefix: &str) -> io::Result<()> {
        if !self.redraw_line {
            eprint!("\r\n");
        }
        self.draw_line(prefix)
    }

    fn move_cursor(&mut self, key: KeyEvent) -> bool {
        use KeyCode::{Char, End, Home, Left, Right};
        match (key.code, key.modifiers) {
            (Left, KeyModifiers::NONE) => self.editor.left(),
            (Right, KeyModifiers::NONE) => self.editor.right(),
            (Home, KeyModifiers::NONE) | (Char('a'), KeyModifiers::CONTROL) => self.editor.home(),
            (End, KeyModifiers::NONE) | (Char('e'), KeyModifiers::CONTROL) => self.editor.end(),
            _ => return false,
        }
        true
    }

    fn splice(
        &mut self,
        range: Range<usize>,
        text: &[char],
        pasted: bool,
        echo: Option<&str>,
    ) -> io::Result<()> {
        let redraw = self.redraw_line || range.end != self.editor.text().len();
        let removed = self.editor.replace_plain(range, text.to_vec(), pasted);
        if let Some(prefix) = echo {
            if redraw {
                return self.redraw_draft(prefix);
            }
            let width: usize = removed
                .iter()
                .flat_map(shown)
                .map(|ch| ch.width().unwrap_or(0))
                .sum();
            eprint!("{}", "\x08 \x08".repeat(width));
            for &ch in text {
                echo_plain_reply(ch);
            }
        }
        Ok(())
    }

    fn edit(&mut self, event: Event, echo: Option<&str>) -> io::Result<()> {
        let end = self.editor.text().len();
        let cursor = self.editor.cursor();
        let insertion = cursor..cursor;
        match event {
            Event::Paste(text) => {
                let text: Vec<_> = text
                    .chars()
                    .filter(|ch| matches!(ch, '\n' | '\t') || !ch.is_control())
                    .collect();
                self.splice(insertion, &text, true, echo)?;
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if let Some(result) = self.editor.edit_readline(key) {
                    match (result, echo) {
                        (Ok(true), Some(prefix)) => self.redraw_draft(prefix)?,
                        (Err(message), Some(prefix)) => {
                            eprint!("\r\n{message}\r\n");
                            self.echo_draft(prefix)?;
                        }
                        (Err(message), None) => eprintln!("\n{message}"),
                        _ => (),
                    }
                } else if self.move_cursor(key) {
                    if let Some(prefix) = echo
                        && self.editor.cursor() != cursor
                    {
                        self.redraw_draft(prefix)?;
                    }
                } else {
                    match key.code {
                        KeyCode::Backspace => {
                            self.splice(cursor.saturating_sub(1)..cursor, &[], false, echo)?;
                        }
                        KeyCode::Delete => {
                            self.splice(cursor..(cursor + 1).min(end), &[], false, echo)?;
                        }
                        KeyCode::Tab => self.splice(insertion, &['\t'], false, echo)?,
                        KeyCode::Char(ch)
                            if !key.modifiers.intersects(
                                KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                            ) =>
                        {
                            self.splice(insertion, &[ch], false, echo)?;
                        }
                        _ => (),
                    }
                }
            }
            Event::Resize(..) if self.redraw_line => {
                if let Some(prefix) = echo {
                    self.draw_line(prefix)?;
                }
            }
            _ => (),
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Composer {
    input: Input,
    chat: ChatInput,
    queued: VecDeque<QueuedDraft>,
    history_cwd: Option<PathBuf>,
    external_editor_reference: Option<String>,
}

enum WorkingAction {
    Continue,
    EditDraft,
    Wait,
}

impl Composer {
    pub(crate) fn available() -> bool {
        io::stdin().is_terminal()
            && io::stderr().is_terminal()
            && (!crate::tui::text::dumb_terminal() || screen_reader::enabled())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.input.editor.text().is_empty()
    }

    pub(crate) fn can_suggest_prompt(&self) -> bool {
        self.is_empty()
            && !self.input.editor.has_images()
            && self.input.editor.history_search.is_none()
            && self.input.editor.vim_typing()
            && self.queued.is_empty()
    }

    pub(crate) fn pop_queued(&mut self) -> Option<QueuedDraft> {
        self.queued.pop_front()
    }

    pub(crate) fn has_queued_input(&self) -> bool {
        !self.queued.is_empty()
    }

    pub(crate) fn refresh_bindings(&mut self) -> bool {
        self.chat.refresh_prompt_bindings()
    }

    pub(crate) fn prepare_history(
        &mut self,
        state: &ConversationState,
        cwd: &Path,
        settings: &crate::settings::Settings,
    ) {
        self.input.editor.sync_vim(&settings.vim_preferences());
        self.external_editor_reference = settings
            .external_editor_context()
            .then(|| super::copy::response(&state.history.0, 0))
            .flatten();
        if self.history_cwd.is_none() {
            self.input.editor.archive_conversation_history(cwd);
            self.input.editor.load_conversation_history(state);
        } else {
            self.input.editor.bind_session_journal(&state.journal);
        }
        if self.history_cwd.as_deref() != Some(cwd) {
            self.history_cwd = Some(cwd.to_owned());
            self.input.editor.bind_history_directory(cwd);
        }
    }

    pub(crate) fn reset_history(&mut self) {
        self.history_cwd = None;
        self.external_editor_reference = None;
    }

    pub(crate) fn remember_task(&mut self, task: &Task) {
        self.input.editor.remember_task(task);
    }

    pub(crate) fn remember_shell(&mut self, command: &str) {
        self.input
            .editor
            .remember_shell(command, format!("! {command}"));
    }

    pub(crate) fn append(&mut self, text: &str) {
        let end = self.input.editor.text().len();
        self.input
            .editor
            .replace_plain(end..end, text.chars().collect(), false);
    }

    pub(crate) fn take_text(&mut self) -> String {
        self.input.take()
    }

    pub(crate) fn restore_interrupted_prompt(&mut self, task: &Task) {
        if self.is_empty()
            && let Some(clipboard) = &task.clipboard
        {
            self.input.editor.restore_history(&clipboard.draft);
        }
    }

    fn prefix() -> &'static str {
        if screen_reader::enabled() {
            "you: "
        } else {
            "noa-code> "
        }
    }

    fn insert_ide_mentions(&mut self, ide: Option<&crate::ide::Session>) -> bool {
        ide.zip(self.history_cwd.as_deref())
            .is_some_and(|(ide, cwd)| self.input.editor.insert_ide_mentions(ide, cwd))
    }

    pub(crate) fn read_task<T>(
        &mut self,
        deadline: Option<Instant>,
        slash_commands: bool,
        ide: Option<&crate::ide::Session>,
        suggestion: &mut crate::prompt_suggestions::Draft,
        command_available: impl Fn(&str) -> bool,
        mut ready: impl FnMut(bool) -> Option<T>,
    ) -> io::Result<ControlFlow<T, Option<QueuedDraft>>> {
        let mut mode = InputMode::enter_draft(true)?;
        self.insert_ide_mentions(ide);
        if self.input.editor.history_search.is_some() {
            self.echo_search();
        } else {
            if let Some(mode) = self.input.editor.vim_mode() {
                eprint!("Vim {mode}\r\n");
            }
            self.input.echo_draft(Self::prefix())?;
        }
        let mut exit = exit_confirmation::ExitConfirmation::default();
        if !self.can_suggest_prompt() {
            suggestion.dismiss();
        }
        let mut suggestion_visible = false;
        let result = loop {
            if self.insert_ide_mentions(ide) {
                suggestion.dismiss();
                suggestion_visible = false;
                self.input.draw_line(Self::prefix())?;
            }
            let now = Instant::now();
            exit.expire(now);
            if suggestion.poll()? || !suggestion_visible && suggestion.text().is_some() {
                self.input
                    .draw_line_with_suggestion(Self::prefix(), suggestion.text())?;
                suggestion_visible = true;
            }
            let interval = Duration::from_millis(75);
            let wait = deadline.filter(|_| self.is_empty()).map_or(interval, |at| {
                interval.min(at.saturating_duration_since(now))
            });
            if event::poll(wait)? {
                let mut event = event::read()?;
                working::record_input(&event);
                self.input.editor.track_kill_sequence(&event);
                if let Some(text) = suggestion.input(&event, suggestion_visible) {
                    self.input.editor.insert(&text);
                    self.input.draw_line(Self::prefix())?;
                    suggestion_visible = false;
                    continue;
                }
                if suggestion_visible && suggestion.text().is_none() {
                    self.input.draw_line(Self::prefix())?;
                    suggestion_visible = false;
                } else if suggestion_visible && matches!(event, Event::Resize(..)) {
                    self.input
                        .draw_line_with_suggestion(Self::prefix(), suggestion.text())?;
                    continue;
                }
                let action = if let Some(action) = self.search_input(&event, true)? {
                    action
                } else if self.vim_input(&mut event, true)? {
                    Action::Continue
                } else {
                    let now = Instant::now();
                    let decision = match (exit.input(&event, self.is_empty(), now), &event) {
                        (exit_confirmation::Decision::Pass, Event::Key(key)) => {
                            exit.control_c(*key, self.is_empty(), now)
                        }
                        (decision, _) => decision,
                    };
                    match decision {
                        exit_confirmation::Decision::Exit => break ControlFlow::Continue(None),
                        exit_confirmation::Decision::Pending => {
                            self.chat.chord.cancel();
                            if matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press)
                                && let Some(hint) = exit.hint()
                            {
                                eprint!("\r\n{hint}\r\n");
                                self.input.echo_draft(Self::prefix())?;
                            }
                            continue;
                        }
                        exit_confirmation::Decision::Pass => {}
                    }
                    let binding = self.binding(&event);
                    if let ChatKey::Command(command) = &binding
                        && command_available(command)
                    {
                        break ControlFlow::Continue(Some(QueuedDraft::plain(command.clone())));
                    }
                    if binding == ChatKey::ExternalEditor {
                        drop(mode);
                        self.input
                            .edit_external_draft(self.external_editor_reference.as_deref());
                        mode = InputMode::enter_draft(true)?;
                        self.input.echo_draft(Self::prefix())?;
                        Action::Continue
                    } else {
                        self.edit(event, binding, true)?
                    }
                };
                match action {
                    Action::Continue => (),
                    Action::Submit => {
                        let (draft, notice) = self.submit(slash_commands);
                        if let Some(notice) = notice {
                            eprint!("\r\n{notice}");
                        }
                        if let Some(draft) = draft {
                            break ControlFlow::Continue(Some(draft));
                        }
                        eprint!("\r\n");
                        self.input.echo_draft(Self::prefix())?;
                    }
                    Action::Exit => break ControlFlow::Continue(None),
                }
            }
            if let Some(work) = ready(
                self.is_empty()
                    && exit.deadline().is_none()
                    && self.input.editor.history_search.is_none(),
            ) {
                break ControlFlow::Break(work);
            }
        };
        if suggestion_visible {
            self.input.draw_line(Self::prefix())?;
        }
        eprint!("\r\n");
        Ok(result)
    }

    fn binding(&mut self, event: &Event) -> ChatKey {
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
        {
            let (binding, notice) = self.chat.accept(*key);
            if let Some(notice) = notice {
                eprintln!("{}", safe_text(&notice));
            }
            binding
        } else {
            ChatKey::Pass
        }
    }

    fn recall_queue(&mut self) -> Option<&'static str> {
        if self.queued.is_empty() {
            return None;
        }
        let recall_shell = self.is_empty() && self.queued.len() == 1;
        let mut limit = RecallLimit::new(self.input.editor.image_bytes());
        let (recalled, remaining) = std::mem::take(&mut self.queued)
            .into_iter()
            .partition::<VecDeque<_>, _>(|draft| {
                (recall_shell
                    || draft.has_images()
                    || crate::shell_mode::command(&draft.text).is_none())
                    && limit.admits(Some(draft))
            });
        self.queued = remaining;
        if recalled.is_empty() {
            return limit.reached().then_some(RECALL_LIMIT_NOTICE);
        }
        self.input.editor.recall_queued(recalled.into());
        Some(if limit.reached() {
            RECALL_LIMIT_NOTICE
        } else {
            "Queued input returned to the draft."
        })
    }

    fn recall(&mut self, previous: bool, echo: bool) -> io::Result<()> {
        let layout = self.input.editor.layout(usize::MAX);
        if previous
            && layout.cursor_row == 0
            && let Some(notice) = self.recall_queue()
        {
            if echo {
                if notice == RECALL_LIMIT_NOTICE {
                    eprint!("\r\n{notice}");
                }
                eprint!("\r\n");
                self.input.echo_draft(Self::prefix())?;
            } else {
                eprintln!("\n{notice}");
            }
        } else if self.input.editor.vertical(previous, &layout) {
            if echo {
                self.input.redraw_draft(Self::prefix())?;
            }
        } else if self.input.editor.recall(previous) && echo {
            eprint!("\r\n");
            self.input.echo_draft(Self::prefix())?;
        }
        Ok(())
    }

    fn echo_search(&self) {
        if let Some(search) = &self.input.editor.history_search {
            let (preview, hint) = search.scrolling_preview();
            eprint!("\r\n{hint}\r\n");
            if let Some(line) = preview.lines().next() {
                let width = usize::from(prompt_size().0);
                let summary = super::clip_with_ellipsis(&safe_text(line), width);
                eprint!("{summary}\r\n");
            }
        }
    }

    fn search_input(&mut self, event: &Event, echo: bool) -> io::Result<Option<Action>> {
        use history_search::Action as Search;
        match self.input.editor.history_event(event, &mut self.chat) {
            Search::Pass => return Ok(None),
            Search::Submit => return Ok(Some(Action::Submit)),
            Search::Close if echo => self.input.echo_draft(Self::prefix())?,
            Search::Update | Search::Redraw => {
                if matches!(event, Event::Paste(_))
                    || matches!(event, Event::Key(key) if key.kind != KeyEventKind::Release)
                {
                    self.echo_search();
                }
            }
            Search::Close => {}
        }
        Ok(Some(Action::Continue))
    }

    fn vim_input(&mut self, event: &mut Event, echo: bool) -> io::Result<bool> {
        let (Event::Key(key), Some(before)) = (&mut *event, self.input.editor.vim_mode()) else {
            return Ok(false);
        };
        let layout = self.input.editor.layout(usize::MAX);
        match self.input.editor.vim_key(*key, &layout) {
            VimKey::Pass(mapped) => {
                *key = mapped;
                return Ok(false);
            }
            VimKey::Search => {
                if let Some(cwd) = &self.history_cwd {
                    self.input.editor.search_history(cwd, false, &self.chat);
                    self.echo_search();
                }
            }
            result => {
                if let VimKey::Error(message) = result {
                    eprint!("\r\n{message}\r\n");
                }
                let after = self.input.editor.vim_mode().expect("Vim remains enabled");
                if after != before {
                    eprint!("\r\nVim {after}\r\n");
                    self.input.redraw_line = false;
                }
                if echo {
                    self.input.redraw_draft(Self::prefix())?;
                }
            }
        }
        self.chat.chord.cancel();
        Ok(true)
    }

    fn submit(&mut self, slash_commands: bool) -> (Option<QueuedDraft>, Option<String>) {
        let cleanup = self
            .input
            .editor
            .clean_submission(slash_commands && !self.input.editor.has_images());
        let empty = self.input.editor.text().iter().all(|ch| ch.is_whitespace());
        let draft = if cleanup.ready() && !empty {
            Some(self.input.editor.take_queued())
        } else {
            if empty {
                self.input.editor.clear();
            }
            None
        };
        (draft, cleanup.notice())
    }

    fn edit(&mut self, event: Event, binding: ChatKey, echo: bool) -> io::Result<Action> {
        let prefix = echo.then(Self::prefix);
        let end = self.input.editor.text().len();
        let cursor = self.input.editor.cursor();
        let insertion = cursor..cursor;
        match binding {
            ChatKey::HistorySearch => {
                if let Some(cwd) = &self.history_cwd {
                    self.input.editor.search_history(cwd, false, &self.chat);
                    self.echo_search();
                }
            }
            ChatKey::PreviousHistory | ChatKey::NextHistory => {
                self.recall(binding == ChatKey::PreviousHistory, echo)?;
            }
            ChatKey::Newline => self.input.splice(insertion, &['\n'], false, prefix)?,
            ChatKey::Submit | ChatKey::QueueSubmit | ChatKey::SendNow => return Ok(Action::Submit),
            ChatKey::Undo => {
                self.input.editor.undo();
                if let Some(prefix) = prefix {
                    self.input.redraw_draft(prefix)?;
                }
            }
            ChatKey::Stash if matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press) =>
            {
                let notice = match self.input.editor.toggle_stash(None) {
                    Ok(Some(notice)) => notice.to_owned(),
                    Ok(None) => return Ok(Action::Continue),
                    Err(error) => safe_text(&error.to_string()),
                };
                eprint!("\r\n{notice}\r\n");
                if let Some(prefix) = prefix {
                    self.input.echo_draft(prefix)?;
                }
            }
            ChatKey::PasteImage => {
                if matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press) {
                    let notice = self.input.editor.paste_image();
                    match (notice, prefix) {
                        (Some(notice), Some(prefix)) => {
                            eprint!("\r\n{notice}\r\n");
                            self.input.echo_draft(prefix)?;
                        }
                        (Some(notice), None) => eprintln!("\n{notice}"),
                        (None, Some(prefix)) if self.input.redraw_line || cursor != end => {
                            self.input.redraw_draft(prefix)?;
                        }
                        (None, prefix) => {
                            let label: String = self.input.editor.text()
                                [cursor..self.input.editor.cursor()]
                                .iter()
                                .collect();
                            if prefix.is_some() {
                                eprint!("{label}");
                            } else {
                                eprintln!("\nPasted {label}");
                            }
                        }
                    }
                }
            }
            ChatKey::Pass | ChatKey::Unbound => {
                let backslash = self.input.editor.text()[..cursor].last() == Some(&'\\');
                if binding == ChatKey::Unbound
                    && !(backslash
                        && matches!(event, Event::Key(key) if key.code == KeyCode::Enter && key.modifiers.is_empty()))
                {
                    return Ok(Action::Continue);
                }
                match event {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        let control = key.modifiers.contains(KeyModifiers::CONTROL);
                        match key.code {
                            KeyCode::Enter => {
                                let modified = key
                                    .modifiers
                                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT);
                                if (modified || key.modifiers.is_empty()) && backslash {
                                    self.input.splice(
                                        cursor - 1..cursor,
                                        &['\n'],
                                        false,
                                        prefix,
                                    )?;
                                } else if modified {
                                    self.input.splice(insertion, &['\n'], false, prefix)?;
                                } else {
                                    return Ok(Action::Submit);
                                }
                            }
                            KeyCode::Char('j') if control && screen_reader::enabled() => {
                                self.input.splice(insertion, &['\n'], false, prefix)?;
                            }
                            KeyCode::Char('j') if control => return Ok(Action::Submit),
                            KeyCode::Char('c') if control && self.is_empty() => {
                                return Ok(Action::Exit);
                            }
                            KeyCode::Char('c') if control => {
                                self.input.editor.remember_cleared_draft();
                                if let Some(prefix) = prefix {
                                    self.input.redraw_draft(prefix)?;
                                }
                            }
                            KeyCode::Char('d') if exit_confirmation::control_d(key) => {
                                self.input.splice(
                                    cursor..(cursor + 1).min(end),
                                    &[],
                                    false,
                                    prefix,
                                )?;
                            }
                            KeyCode::Up | KeyCode::Down if key.modifiers.is_empty() => {
                                self.recall(key.code == KeyCode::Up, echo)?;
                            }
                            _ => self.input.edit(event, prefix)?,
                        }
                    }
                    _ => self.input.edit(event, prefix)?,
                }
            }
            _ => {}
        }
        if echo {
            io::stderr().flush()?;
        }
        Ok(Action::Continue)
    }

    fn working_input(&mut self, slash_commands: bool) -> io::Result<WorkingAction> {
        let mut event = event::read()?;
        working::record_input(&event);
        self.input.editor.track_kill_sequence(&event);
        let (action, send_now) = if let Some(action) = self.search_input(&event, false)? {
            (action, false)
        } else {
            if self.vim_input(&mut event, false)? {
                return Ok(WorkingAction::Continue);
            }
            if matches!(event, Event::Key(key) if key.kind != KeyEventKind::Release
                && (key.code == KeyCode::Esc && key.modifiers.is_empty()
                    || key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)))
            {
                self.chat.chord.cancel();
                if let Some(interrupt) = active_interrupt() {
                    interrupt.request();
                }
                return Ok(WorkingAction::Continue);
            }
            let binding = self.binding(&event);
            if binding == ChatKey::ExternalEditor {
                return Ok(WorkingAction::EditDraft);
            }
            let send_now = binding == ChatKey::SendNow;
            (self.edit(event, binding, false)?, send_now)
        };
        let draft = if matches!(action, Action::Submit) {
            let (draft, notice) = self.submit(slash_commands);
            if let Some(notice) = notice {
                eprintln!("\n{notice}");
            }
            if draft.is_none() && !self.is_empty() {
                self.input.echo_draft(Self::prefix())?;
                eprintln!();
                return Ok(WorkingAction::Continue);
            }
            draft
        } else {
            return Ok(WorkingAction::Continue);
        };
        if let Some(draft) = draft {
            if let Some(first) = draft.text.lines().next() {
                eprintln!(
                    "\nQueued: {}",
                    super::clip_with_ellipsis(&safe_text(first), 100)
                );
            }
            self.queued.push_back(draft);
        }
        if send_now
            && self.queued.front().is_some_and(|draft| {
                draft.has_images() || crate::shell_mode::command(&draft.text).is_none()
            })
            && let Some(interrupt) = active_interrupt()
        {
            interrupt.request();
        }
        Ok(WorkingAction::Continue)
    }

    pub(crate) async fn while_working<F: Future>(
        &mut self,
        slash_commands: bool,
        ide: Option<&crate::ide::Session>,
        work: F,
    ) -> io::Result<F::Output> {
        let _capture = WorkingCapture;
        let mut work = std::pin::pin!(work);
        let mut tick = tokio::time::interval(Duration::from_millis(25));
        loop {
            tokio::select! {
                biased;
                result = &mut work => return Ok(result),
                _ = tick.tick() => {}
            }
            match self.poll_working_input(slash_commands, ide)? {
                WorkingAction::Continue => {}
                WorkingAction::EditDraft => {
                    let _pause = pause();
                    self.input
                        .edit_external_draft(self.external_editor_reference.as_deref());
                }
                WorkingAction::Wait => return Ok(work.await),
            }
        }
    }

    fn poll_working_input(
        &mut self,
        slash_commands: bool,
        ide: Option<&crate::ide::Session>,
    ) -> io::Result<WorkingAction> {
        let mut input = WORKING_INPUT.lock().expect("plain terminal input");
        if input.paused != 0 {
            return Ok(WorkingAction::Continue);
        }
        if input.mode.is_none() {
            let Some(mode) = WorkingMode::enter() else {
                return Ok(WorkingAction::Wait);
            };
            input.mode = Some(mode);
        }
        self.insert_ide_mentions(ide);
        for _ in 0..32 {
            if !event::poll(Duration::ZERO)? {
                break;
            }
            if let WorkingAction::EditDraft = self.working_input(slash_commands)? {
                return Ok(WorkingAction::EditDraft);
            }
        }
        Ok(WorkingAction::Continue)
    }
}

struct WorkingMode(String);

impl WorkingMode {
    fn enter() -> Option<Self> {
        let token = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let saved = std::str::from_utf8(&token.stdout).ok()?.trim();
        if saved.is_empty() {
            return None;
        }
        let mode = Self(saved.to_owned());
        if !Self::set(&[
            "-icanon", "-echo", "-iexten", "-isig", "-ixon", "min", "1", "time", "0",
        ]) {
            return None;
        }
        execute!(io::stderr(), EnableBracketedPaste).ok()?;
        Some(mode)
    }

    fn set(args: &[&str]) -> bool {
        Command::new("stty")
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

impl Drop for WorkingMode {
    fn drop(&mut self) {
        let _ = execute!(io::stderr(), DisableBracketedPaste);
        Self::set(&[&self.0]);
    }
}

static WORKING_INPUT: Mutex<WorkingInput> = Mutex::new(WorkingInput {
    mode: None,
    paused: 0,
});

struct WorkingInput {
    mode: Option<WorkingMode>,
    paused: usize,
}

struct WorkingCapture;

impl Drop for WorkingCapture {
    fn drop(&mut self) {
        WORKING_INPUT.lock().expect("plain terminal input").mode = None;
    }
}

pub(crate) struct Pause;

pub(crate) fn pause() -> Pause {
    let mut input = WORKING_INPUT.lock().expect("plain terminal input");
    input.paused += 1;
    input.mode = None;
    Pause
}

impl Drop for Pause {
    fn drop(&mut self) {
        WORKING_INPUT.lock().expect("plain terminal input").paused -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_control_d_submits_the_edited_reply_or_exits_when_empty() {
        let mut input = Input::default();
        let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
        let control = |ch| key(KeyCode::Char(ch), KeyModifiers::CONTROL);
        assert!(matches!(input.edit_reply(control('d')), Ok(Action::Exit)));
        for event in [
            Event::Paste("承認\tno".into()),
            control('w'),
            Event::Paste("yes".into()),
            control('w'),
            control('y'),
            key(KeyCode::Left, KeyModifiers::NONE),
            key(KeyCode::Char('y'), KeyModifiers::ALT),
        ] {
            input.editor.track_kill_sequence(&event);
            input.edit(event, None).unwrap();
        }
        assert!(matches!(input.edit_reply(control('d')), Ok(Action::Submit)));
        assert_eq!(input.take(), "承認\tyes");
        assert!(matches!(
            input.edit_reply(key(KeyCode::Enter, KeyModifiers::NONE)),
            Ok(Action::Submit)
        ));
        assert!(input.take().is_empty());
    }
}
