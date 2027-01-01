use std::collections::BTreeSet;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::queue;
use crossterm::style::Color;
use crossterm::terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};
use noa_code_agent::Interrupt;
use noa_code_noa::{AgentState, Reporter};
use serde_json::{Map, Value, json};
use unicode_width::UnicodeWidthStr;

use super::keybindings::{ChatInput, ChatKey, KeyContext, SelectKey};
use super::{
    Action, Editor, SessionFocus, VimKey, agent_view, edit_reply_key, editor, mouse, render,
    safe_line, safe_text, screen_reader, scrollbar,
};
use crate::settings::{VimPreferences, WheelPreferences};

pub(crate) async fn ask(
    input: &Value,
    permission_reason: Option<&str>,
    timeout: Option<Duration>,
    interrupt: Option<&Interrupt>,
    vim: &VimPreferences,
) -> io::Result<Option<Value>> {
    let mut dialog = Box::new(Dialog::new(input));
    dialog.vim = vim.clone();
    dialog.permission_reason = permission_reason.map(str::to_owned);
    let mut reporter = Reporter::from_env();
    reporter.report(AgentState::Question(&safe_text(dialog.question().text())));
    let answer = super::with_async_dialog(async {
        if screen_reader::enabled() {
            read_numbered(&mut dialog).await
        } else {
            read_fullscreen(Panel::new(dialog), timeout, interrupt).await
        }
    })
    .await;
    reporter.report(AgentState::Working("Continuing after question"));
    answer
}

struct Question<'a>(&'a Value);

impl Question<'_> {
    fn text(&self) -> &str {
        self.0["question"].as_str().expect("validated question")
    }

    fn options(&self) -> &[Value] {
        self.0["options"].as_array().expect("validated choices")
    }

    fn multiple(&self) -> bool {
        self.0["multiSelect"] == true
    }
}

#[derive(Default)]
struct Answer {
    choices: BTreeSet<usize>,
    other: Option<String>,
    notes: Option<String>,
}

struct Layout {
    heading: Vec<String>,
    choices: Vec<ChoiceRow>,
}

struct ChoiceRow {
    option: usize,
    text: String,
}

struct Dialog {
    questions: Vec<Value>,
    answers: Vec<Answer>,
    permission_reason: Option<String>,
    page: usize,
    selected: usize,
    edit: Option<(Edit, Editor)>,
    vim: VimPreferences,
}

#[derive(Clone, Copy)]
enum Edit {
    Other,
    Notes,
}

enum Reply {
    Pending,
    Submit,
    Cancel,
}

impl Dialog {
    fn new(input: &Value) -> Self {
        let questions = input["questions"].as_array().expect("validated questions");
        Self {
            questions: questions.clone(),
            answers: questions.iter().map(|_| Answer::default()).collect(),
            permission_reason: None,
            page: 0,
            selected: 0,
            edit: None,
            vim: VimPreferences::default(),
        }
    }

    fn question(&self) -> Question<'_> {
        Question(&self.questions[self.page])
    }

    fn answer(&self, timed_out: bool) -> Value {
        let mut answers = Map::new();
        let mut annotations = Map::new();
        for (question, answer) in self.questions.iter().map(Question).zip(&self.answers) {
            let mut annotation = Map::new();
            let mut choices: Vec<_> = answer
                .choices
                .iter()
                .map(|&index| {
                    question.options()[index]["label"]
                        .as_str()
                        .expect("choice label")
                })
                .collect();
            choices.extend(answer.other.as_deref());
            if choices.is_empty() {
                let status = if timed_out { "timed_out" } else { "skipped" };
                annotation.insert("unanswered".into(), json!(status));
            } else if question.multiple() {
                answers.insert(question.text().into(), json!(choices));
            } else {
                answers.insert(question.text().into(), json!(choices[0]));
            }
            if let Some(notes) = &answer.notes {
                annotation.insert("notes".into(), json!(notes));
            }
            if !annotation.is_empty() {
                annotations.insert(question.text().into(), Value::Object(annotation));
            }
        }
        let mut result =
            json!({"questions":self.questions, "answers":answers, "annotations":annotations});
        if timed_out {
            result["timedOut"] = Value::Bool(true);
        }
        result
    }

    fn next(&mut self) -> Reply {
        if self.page + 1 == self.questions.len() {
            Reply::Submit
        } else {
            self.page += 1;
            self.selected = 0;
            Reply::Pending
        }
    }

    fn choose(&mut self, index: usize) -> Reply {
        let question = self.question();
        if index == question.options().len() {
            self.start_edit(Edit::Other);
            return Reply::Pending;
        }
        let multiple = question.multiple();
        let answer = &mut self.answers[self.page];
        if multiple {
            if !answer.choices.remove(&index) {
                answer.choices.insert(index);
            }
            Reply::Pending
        } else {
            answer.choices.clear();
            answer.other = None;
            answer.choices.insert(index);
            self.next()
        }
    }

    fn start_edit(&mut self, kind: Edit) {
        let answer = &self.answers[self.page];
        let previous = match kind {
            Edit::Other => answer.other.as_deref(),
            Edit::Notes => answer.notes.as_deref(),
        };
        let mut editor = Editor::default();
        editor.replace_text(previous.unwrap_or_default());
        editor.sync_vim(&self.vim);
        self.edit = Some((kind, editor));
    }

    fn key_context(&self, key: KeyEvent) -> Option<KeyContext> {
        let escape = key.code == KeyCode::Esc && key.modifiers.is_empty();
        match &self.edit {
            Some((Edit::Other, _)) if !self.question().multiple() && !escape => {
                Some(KeyContext::QuestionAnswer)
            }
            Some(_) => Some(KeyContext::ExternalEditor),
            None if !self.question().multiple() => Some(KeyContext::Select { text_field: false }),
            None => None,
        }
    }

    fn select_key(&mut self, key: SelectKey, rows: u16) -> Reply {
        match key {
            SelectKey::Accept => self.choose(self.selected),
            SelectKey::Cancel => Reply::Cancel,
            key => {
                let count = self.question().options().len() + 1;
                let page = usize::from(rows.saturating_sub(4).max(1));
                if let Some(index) = key.move_selection(self.selected, count, page) {
                    self.selected = index;
                }
                Reply::Pending
            }
        }
    }

    fn key(&mut self, key: KeyEvent, columns: u16, interrupt: Option<&Interrupt>) -> Reply {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            super::cancels_dialog(key, interrupt);
            return Reply::Cancel;
        }
        if let Some((kind, editor)) = &mut self.edit {
            let layout = editor.layout(usize::from(columns.saturating_sub(3).max(1)));
            let key = match editor.vim_key(key, &layout) {
                VimKey::Pass(key) => key,
                _ => return Reply::Pending,
            };
            if key.code == KeyCode::Esc {
                if editor.vim_mode().is_some() {
                    return Reply::Cancel;
                }
                self.edit = None;
                return Reply::Pending;
            }
            let action = edit_reply_key(editor, key, &layout);
            if matches!(action, Action::Submit) {
                let kind = *kind;
                let text = editor.take();
                let text = (!text.trim().is_empty()).then(|| text.trim().to_owned());
                self.edit = None;
                let multiple = self.question().multiple();
                let answer = &mut self.answers[self.page];
                match kind {
                    Edit::Other => {
                        if text.is_some() && !multiple {
                            answer.choices.clear();
                        }
                        answer.other = text;
                        if answer.other.is_some() && !multiple {
                            return self.next();
                        }
                    }
                    Edit::Notes => answer.notes = text,
                }
            } else if matches!(action, Action::Exit) {
                self.edit = None;
            }
            return Reply::Pending;
        }
        let last = self.question().options().len();
        match key.code {
            KeyCode::Esc => return Reply::Cancel,
            KeyCode::Up => self.selected = self.selected.checked_sub(1).unwrap_or(last),
            KeyCode::Down => self.selected = (self.selected + 1) % (last + 1),
            KeyCode::Tab | KeyCode::Right => return self.next(),
            KeyCode::BackTab | KeyCode::Left => {
                self.page = self.page.saturating_sub(1);
                self.selected = 0;
            }
            KeyCode::Enter if self.question().multiple() && self.selected != last => {
                return self.next();
            }
            KeyCode::Enter | KeyCode::Char(' ') => return self.choose(self.selected),
            KeyCode::Char('n') if key.modifiers.is_empty() => self.start_edit(Edit::Notes),
            KeyCode::Char(number) if key.modifiers.is_empty() => {
                if let Some(index) = number.to_digit(10).and_then(|n| n.checked_sub(1))
                    && index as usize <= last
                {
                    self.selected = index as usize;
                    return self.choose(self.selected);
                }
            }
            _ => {}
        }
        Reply::Pending
    }

    fn layout(&self, (columns, rows): (u16, u16)) -> Layout {
        let width = usize::from(columns.saturating_sub(1).max(1));
        let question = self.question();
        let limit = usize::from(rows.saturating_sub(4) / 2).max(1);
        let one_line = |text: &str| safe_line(text);
        let cells = |text: &str| render::cells(text, render::Style::PLAIN);
        let mut heading: Vec<_> = render::wrap(&cells(&one_line(question.text())), width, &[], &[])
            .iter()
            .map(|row| render::plain(row))
            .collect();
        if heading.len() > limit {
            let rest = heading.split_off(limit - 1).join(" ");
            heading.push(super::clip_with_ellipsis(&rest, width));
        }
        let answer = &self.answers[self.page];
        let options = question.options();
        let mut choices = Vec::new();
        for index in 0..=options.len() {
            let (checked, text) = match options.get(index) {
                Some(option) => (
                    answer.choices.contains(&index),
                    format!(
                        "{}  {}",
                        option["label"].as_str().expect("choice label"),
                        option["description"].as_str().expect("choice description")
                    ),
                ),
                None => (
                    answer.other.is_some(),
                    answer.other.as_deref().map_or_else(
                        || "Other  Type your own answer".into(),
                        |text| format!("Other  {text}"),
                    ),
                ),
            };
            let marker = if index == self.selected { ">" } else { " " };
            let check = match (question.multiple(), checked) {
                (true, true) => "[x]",
                (true, false) => "[ ]",
                (false, true) => "(•)",
                (false, false) => "( )",
            };
            let prefix = format!("{marker} {}. {check} ", index + 1);
            let indent = " ".repeat(prefix.width());
            choices.extend(
                render::wrap(
                    &cells(&one_line(&text)),
                    width,
                    &cells(&prefix),
                    &cells(&indent),
                )
                .iter()
                .map(|row| ChoiceRow {
                    option: index,
                    text: render::plain(row),
                }),
            );
        }
        Layout { heading, choices }
    }

    fn paint(
        &self,
        out: &mut impl Write,
        size: (u16, u16),
        countdown: Option<u64>,
        edit_notice: Option<&str>,
        (scroll, area, layout): (&scrollbar::Scroll, scrollbar::Area, &Layout),
        submit: Option<&str>,
    ) -> io::Result<()> {
        let question = self.question();
        let (columns, rows) = size;
        let width = usize::from(columns.saturating_sub(1).max(1));
        queue!(out, BeginSynchronizedUpdate, Hide, Clear(ClearType::All))?;
        let title = format!(
            "Question {} of {} · {}",
            self.page + 1,
            self.questions.len(),
            question.0["header"].as_str().expect("question header")
        );
        let title = if let Some(reason) = &self.permission_reason {
            format!("{reason} · {title}")
        } else {
            title
        };
        agent_view::write_row(out, 0, width, &title, Color::Cyan)?;
        if rows >= 3 {
            for (index, line) in layout.heading.iter().enumerate() {
                agent_view::write_row(out, 1 + index as u16, width, line, Color::White)?;
            }
            let visible = scroll.rows(area);
            let top = 1 + layout.heading.len() as u16;
            for (offset, choice) in layout.choices[visible].iter().enumerate() {
                queue!(out, MoveTo(0, top + offset as u16))?;
                let selected = choice.option == self.selected;
                let color = if selected { Color::Cyan } else { Color::White };
                let fill = if selected {
                    width.saturating_sub(choice.text.width())
                } else {
                    0
                };
                let text = format!("{}{}", choice.text, " ".repeat(fill));
                let text = super::selected_text(&text, selected);
                super::label(out, &text, color)?;
            }
        }
        let mut caret = None;
        if let Some((kind, editor)) = &self.edit
            && rows >= 2
        {
            let field = match kind {
                Edit::Other => "Other",
                Edit::Notes => "Notes",
            };
            let prefix = format!("{field} › ");
            let room = width.saturating_sub(prefix.width()).max(1);
            let (text, column) = if editor.vim_mode().is_some() {
                editor.displayed_line(room)
            } else {
                editor.displayed_as_one_line(room)
            };
            caret = Some((prefix.width() + column).min(width) as u16);
            agent_view::write_row(
                out,
                rows - 2,
                width,
                &format!("{prefix}{text}"),
                Color::White,
            )?;
        }
        let hint = if let Some(notice) = edit_notice {
            notice.to_owned()
        } else if let Some(seconds) = countdown {
            format!("Continuing in {seconds}s · Press any key to restart")
        } else if let Some((_, editor)) = &self.edit {
            match editor.vim_mode() {
                Some(mode @ ("INSERT" | "VISUAL" | "VISUAL LINE")) => {
                    format!("Vim {mode} · Enter saves text · Esc switches to NORMAL")
                }
                Some(mode) => format!("Vim {mode} · Enter saves text · Esc cancels question"),
                None => "Enter saves text · Esc back".into(),
            }
        } else if question.multiple() {
            multiple_choice_hint(submit, width)
        } else {
            "Enter selects · Tab next · n notes · Esc cancels".into()
        };
        let hint = super::text::fit_hint(&hint, width);
        agent_view::write_row(out, rows.saturating_sub(1), width, &hint, Color::Grey)?;
        if let Some(column) = caret {
            queue!(out, MoveTo(column, rows - 2), Show)?;
        }
        queue!(out, EndSynchronizedUpdate)?;
        out.flush()
    }
}

fn multiple_choice_hint(submit: Option<&str>, width: usize) -> String {
    let button = submit.map_or_else(String::new, |button| format!("{button} · "));
    [
        format!("{button}Space toggles · Enter or Tab next · n notes · Esc cancels"),
        format!("{button}Space toggles · Enter next · Esc cancels"),
        format!("{button}Space toggles · Enter next"),
        format!("{button}Enter next"),
    ]
    .into_iter()
    .find(|hint| hint.width() <= width)
    .unwrap_or_else(|| "Enter next".into())
}

async fn read_numbered(dialog: &mut Dialog) -> io::Result<Option<Value>> {
    if let Some(reason) = &dialog.permission_reason {
        eprintln!("{}", safe_text(reason));
    }
    for (index, question) in dialog.questions.iter().map(Question).enumerate() {
        let question_text = safe_text(question.text());
        eprintln!("\x07Question: {question_text}");
        let labels: Vec<_> = question
            .options()
            .iter()
            .map(|choice| {
                format!(
                    "{}  {}",
                    choice["label"].as_str().expect("label"),
                    choice["description"].as_str().expect("description")
                )
            })
            .collect();
        screen_reader::print_menu_entries(labels.iter().map(String::as_str), None);
        let hint = if question.multiple() {
            "Type choice numbers separated by commas"
        } else {
            "Type a choice number"
        };
        let answer = &mut dialog.answers[index];
        let prompt = format!("{hint}, an alternate answer, or Enter to skip: ");
        let Some(reply) = super::read_plain_reply(Some((&prompt, &dialog.vim))).await? else {
            return Ok(None);
        };
        let reply = reply.trim();
        if reply.is_empty() {
            continue;
        }
        let choices = choice_numbers(reply, labels.len());
        if let Some(choices) = choices.filter(|selected| question.multiple() || selected.len() == 1)
        {
            answer.choices = choices;
        } else {
            answer.other = Some(reply.into());
        }
    }
    Ok(Some(dialog.answer(false)))
}

pub(crate) fn choice_numbers(reply: &str, count: usize) -> Option<BTreeSet<usize>> {
    reply
        .split(',')
        .map(|number| {
            number
                .trim()
                .parse::<usize>()
                .ok()?
                .checked_sub(1)
                .filter(|&index| index < count)
        })
        .collect()
}

struct Timer {
    delay: Duration,
    remaining: Duration,
    running_since: Option<Instant>,
}

impl Timer {
    fn new(delay: Duration) -> Self {
        Self {
            delay,
            remaining: delay,
            running_since: None,
        }
    }

    fn update(&mut self, now: Instant, focused: bool, input: bool) {
        if input {
            self.remaining = self.delay;
        } else if let Some(started) = self.running_since {
            self.remaining = self
                .remaining
                .saturating_sub(now.saturating_duration_since(started));
        }
        self.running_since = (!focused).then_some(now);
    }

    fn countdown(&self) -> Option<u64> {
        (self.running_since.is_some() && self.remaining <= Duration::from_secs(20))
            .then(|| self.remaining.as_secs() + u64::from(self.remaining.subsec_nanos() != 0))
    }
}

pub(super) enum Input {
    Unchanged,
    Redraw,
    Submit,
    Cancel,
    Edit(String),
}

impl From<Reply> for Input {
    fn from(reply: Reply) -> Self {
        match reply {
            Reply::Pending => Self::Redraw,
            Reply::Submit => Self::Submit,
            Reply::Cancel => Self::Cancel,
        }
    }
}

#[derive(Clone, Copy)]
struct Frame {
    size: (u16, u16),
    area: scrollbar::Area,
    submit: Option<&'static str>,
}

pub(super) struct Panel {
    dialog: Box<Dialog>,
    scroll: scrollbar::Scroll,
    chat: ChatInput,
    notice: Option<String>,
    frame: Option<Frame>,
    rows: Vec<usize>,
}

impl Panel {
    fn new(dialog: Box<Dialog>) -> Self {
        Self {
            dialog,
            scroll: scrollbar::Scroll::default(),
            chat: ChatInput::default(),
            notice: None,
            frame: None,
            rows: Vec::new(),
        }
    }

    fn option_rows(&self, option: usize) -> std::ops::Range<usize> {
        self.rows.partition_point(|&row| row < option)
            ..self.rows.partition_point(|&row| row <= option)
    }

    pub(super) fn attached(request: &Value, vim: &VimPreferences) -> Option<Self> {
        let input =
            noa_code_tools::AskUserQuestion::question_input(request["input"].clone()).ok()?;
        let mut dialog = Box::new(Dialog::new(&input));
        dialog.vim = vim.clone();
        dialog.permission_reason = request["decision_reason"].as_str().map(str::to_owned);
        Some(Self::new(dialog))
    }

    pub(super) fn answer(&self, timed_out: bool) -> Value {
        self.dialog.answer(timed_out)
    }

    pub(super) fn show_error(&mut self, error: io::Error) {
        self.notice = Some(error.to_string());
    }

    pub(super) fn finish_edit(&mut self, result: io::Result<String>) {
        let (_, editor) = self.dialog.edit.as_mut().expect("focused answer editor");
        match result {
            Ok(text) => editor.apply_external_edit(&text),
            Err(error) => self.show_error(error),
        }
    }

    pub(super) fn paint(
        &mut self,
        size: (u16, u16),
        countdown: Option<u64>,
        capture: Option<&mouse::Capture>,
    ) -> io::Result<()> {
        if self.frame.is_some_and(|frame| frame.size != size) {
            self.scroll.clear_pointer();
        }
        let footer = if self.dialog.edit.is_some() { 2 } else { 1 };
        let layout = self.dialog.layout(size);
        let top = 1 + layout.heading.len();
        let area = scrollbar::Area::new(
            top,
            size.0,
            usize::from(size.1).saturating_sub(top + footer).max(1),
            layout.choices.len(),
            false,
        );
        self.rows = layout.choices.iter().map(|choice| choice.option).collect();
        let selected = self.option_rows(self.dialog.selected);
        self.scroll.reveal(selected.end - 1, area);
        self.scroll.reveal(selected.start, area);
        let submit = (self.dialog.question().multiple()
            && self.dialog.edit.is_none()
            && self.notice.is_none()
            && countdown.is_none()
            && capture.is_some_and(mouse::Capture::clicks_enabled))
        .then_some(if self.dialog.page + 1 == self.dialog.questions.len() {
            "[Submit]"
        } else {
            "[Next]"
        })
        .filter(|button| usize::from(size.0) > button.len());
        self.dialog.paint(
            &mut io::stderr().lock(),
            size,
            countdown,
            self.notice.as_deref(),
            (&self.scroll, area, &layout),
            submit,
        )?;
        self.frame = Some(Frame { size, area, submit });
        Ok(())
    }

    pub(super) fn input(
        &mut self,
        event: Event,
        capture: Option<&mouse::Capture>,
        interrupt: Option<&Interrupt>,
    ) -> Input {
        let Frame { size, area, submit } = self.frame.expect("drawn questionnaire");
        if matches!(event, Event::Paste(_))
            && let Some((_, editor)) = &mut self.dialog.edit
        {
            editor.track_kill_sequence(&event);
        }
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.scroll.clear_pointer();
                let control_c =
                    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
                let vim_escape = key.code == KeyCode::Esc
                    && key.modifiers.is_empty()
                    && self.chat.chord.deadline.is_none()
                    && self
                        .dialog
                        .edit
                        .as_ref()
                        .is_some_and(|(_, editor)| editor.vim_mode().is_some());
                if let Some(context) = self
                    .dialog
                    .key_context(key)
                    .filter(|_| !control_c && !vim_escape)
                {
                    let (binding, notice) = self.chat.accept_in(key, context);
                    self.notice = notice;
                    match binding {
                        ChatKey::Waiting | ChatKey::Canceled => return Input::Redraw,
                        ChatKey::Select(action) => {
                            return self.dialog.select_key(action, size.1).into();
                        }
                        ChatKey::ExternalEditor => {
                            let (_, edit) =
                                self.dialog.edit.as_mut().expect("focused answer editor");
                            edit.track_kill_sequence(&Event::Key(key));
                            return Input::Edit(edit.text().iter().collect());
                        }
                        _ => {}
                    }
                }
                self.dialog.key(key, size.0, interrupt).into()
            }
            Event::Paste(text) => {
                self.scroll.clear_pointer();
                self.chat.chord.cancel();
                if let Some((_, editor)) = &mut self.dialog.edit {
                    editor.insert_paste(&text);
                }
                Input::Redraw
            }
            Event::Mouse(event) if self.dialog.edit.is_none() => {
                let Some(capture) = capture else {
                    return Input::Unchanged;
                };
                let before = self.scroll.offset;
                let clicked = self.scroll.mouse(event, area, capture);
                if self.scroll.offset != before {
                    let row = self.option_rows(self.dialog.selected).start;
                    self.dialog.selected = self.rows[self.scroll.nearest(row, area)];
                    return Input::Redraw;
                }
                let Some((column, row)) = clicked else {
                    return Input::Unchanged;
                };
                let reply = if row == size.1.saturating_sub(1)
                    && submit.is_some_and(|button| usize::from(column) < button.len())
                {
                    self.dialog.next()
                } else if size.1 >= 4
                    && let Some(index) = self.scroll.row(area, column, row)
                {
                    let index = self.rows[index];
                    self.dialog.selected = index;
                    self.dialog.choose(index)
                } else {
                    return Input::Unchanged;
                };
                self.chat.chord.cancel();
                self.notice = None;
                reply.into()
            }
            Event::FocusLost | Event::Resize(..) => {
                self.scroll.clear_pointer();
                Input::Unchanged
            }
            _ => Input::Unchanged,
        }
    }
}

async fn read_fullscreen(
    mut panel: Panel,
    timeout: Option<Duration>,
    interrupt: Option<&Interrupt>,
) -> io::Result<Option<Value>> {
    let wheel = WheelPreferences::default();
    let mut screen = agent_view::Screen::enter_with_mouse(&wheel)?;
    let focus = timeout.map(|_| SessionFocus::start()).transpose()?;
    let mut timer = timeout.map(Timer::new);
    let mut frame = None;
    let mut redraw = true;
    loop {
        let size = super::prompt_size();
        if let (Some(timer), Some(focus)) = (&mut timer, &focus) {
            timer.update(Instant::now(), focus.reports_focused(), false);
        }
        let countdown = timer.as_ref().and_then(Timer::countdown);
        if countdown == Some(0) {
            return Ok(Some(panel.answer(true)));
        }
        if redraw || frame != Some((size, countdown)) {
            panel.paint(size, countdown, screen.mouse.as_ref())?;
            frame = Some((size, countdown));
            redraw = false;
        }
        let Ok(event) = tokio::time::timeout(
            Duration::from_millis(125),
            super::read_dialog_event(interrupt),
        )
        .await
        else {
            continue;
        };
        let Some(event) = event? else { return Ok(None) };
        match panel.input(event, screen.mouse.as_ref(), interrupt) {
            Input::Unchanged => continue,
            Input::Redraw => (),
            Input::Submit => return Ok(Some(panel.answer(false))),
            Input::Cancel => return Ok(None),
            Input::Edit(draft) => {
                drop(screen);
                let result = editor::edit_draft(&draft);
                screen = agent_view::Screen::enter_with_mouse(&wheel)?;
                panel.finish_edit(result);
            }
        }
        if let (Some(timer), Some(focus)) = (&mut timer, &focus) {
            timer.update(Instant::now(), focus.reports_focused(), true);
        }
        redraw = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_tools::AskUserQuestion;

    fn questions() -> Value {
        let options = json!([
            {"label":"First","description":"First choice"},
            {"label":"Second","description":"Second choice"}
        ]);
        json!({"questions":[
            {"question":"Choose items","header":"Items","multiSelect":true,"options":options},
            {"question":"Add context","header":"Context","multiSelect":false,"options":options}
        ]})
    }

    #[test]
    fn narrow_questions_show_every_word_and_map_rows_to_their_option() {
        let input = json!({"questions":[{
        "question":"Which storage backend should the cache use?",
        "header":"Storage","multiSelect":false,"options":[
            {"label":"SQLite","description":"Works offline and needs no server."},
            {"label":"Redis","description":"共有できますが、起動中のサーバーが必要です。"}
        ]}]});
        let mut panel = Panel::new(Box::new(Dialog::new(&input)));
        let layout = panel.dialog.layout((40, 16));
        assert_eq!(
            layout.heading.join(" "),
            "Which storage backend should the cache use?"
        );
        let text = |option| {
            layout
                .choices
                .iter()
                .filter(|choice| choice.option == option)
                .map(|choice| choice.text.trim())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(
            text(0),
            "> 1. ( ) SQLite  Works offline and needs no server."
        );
        assert_eq!(
            text(1).replace(' ', ""),
            "2.()Redis共有できますが、起動中のサーバーが必要です。"
        );
        assert_eq!(text(2), "3. ( ) Other  Type your own answer");
        assert!(layout.choices.iter().all(|choice| choice.text.width() < 40));
        panel.rows = layout.choices.iter().map(|choice| choice.option).collect();
        let second = panel.option_rows(1);
        assert!(second.len() > 1);
        assert!(panel.rows[second].iter().all(|&option| option == 1));
    }

    #[test]
    fn multiple_choice_hints_always_name_the_key_that_continues() {
        for width in 10..100 {
            for submit in [None, Some("[Submit]")] {
                let hint = multiple_choice_hint(submit, width);
                assert!(hint.width() <= width);
                assert!(hint.contains("Enter"), "{hint}");
            }
        }
    }

    #[test]
    fn questionnaire_uses_select_cancel_only_for_single_custom_answers() {
        let input = questions();
        let mut dialog = Dialog::new(&input);
        let cancel = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
        let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);

        assert!(dialog.key_context(cancel).is_none());
        dialog.start_edit(Edit::Other);
        assert!(matches!(
            dialog.key_context(cancel),
            Some(KeyContext::ExternalEditor)
        ));
        assert!(matches!(dialog.next(), Reply::Pending));
        dialog.edit = None;

        assert!(matches!(
            dialog.key_context(cancel),
            Some(KeyContext::Select { text_field: false })
        ));
        dialog.start_edit(Edit::Other);
        assert!(matches!(
            dialog.key_context(cancel),
            Some(KeyContext::QuestionAnswer)
        ));
        assert!(matches!(
            dialog.key_context(escape),
            Some(KeyContext::ExternalEditor)
        ));
        assert!(matches!(
            dialog.select_key(SelectKey::Cancel, 24),
            Reply::Cancel
        ));

        dialog.start_edit(Edit::Notes);
        assert!(matches!(
            dialog.key_context(cancel),
            Some(KeyContext::ExternalEditor)
        ));
    }

    #[test]
    fn questionnaire_vim_edits_custom_answers_and_uses_two_escapes_to_cancel() {
        let root = noa_code_tools::tempdir().unwrap();
        let settings = crate::settings::Settings::load_with_managed(
            root.path(),
            None,
            noa_code_agent::InstructionSources::ALL,
            Some(
                crate::settings::read_override(
                    r#"{"editorMode":"vim","vimInsertModeRemaps":{"jj":"<Esc>"}}"#.as_ref(),
                )
                .unwrap(),
            ),
            &root.path().join("managed"),
        )
        .unwrap();
        let input = questions();
        let mut dialog = Dialog::new(&input);
        dialog.vim = settings.vim_preferences();
        dialog.start_edit(Edit::Other);
        for ch in "one two threejj0dw.".chars() {
            let reply = dialog.key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                80,
                None,
            );
            assert!(matches!(reply, Reply::Pending));
        }
        dialog.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 80, None);
        assert_eq!(
            dialog.answer(false)["answers"]["Choose items"],
            json!(["three"])
        );

        dialog.start_edit(Edit::Other);
        let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        assert!(matches!(dialog.key(escape, 80, None), Reply::Pending));
        assert_eq!(dialog.edit.as_ref().unwrap().1.vim_mode(), Some("NORMAL"));
        assert!(matches!(dialog.key(escape, 80, None), Reply::Cancel));
    }

    #[test]
    fn questionnaire_pastes_an_earlier_cut_as_the_custom_answer() {
        let input = questions();
        let mut dialog = Dialog::new(&input);
        dialog.start_edit(Edit::Other);
        let send_char = |dialog: &mut Dialog, ch, modifiers| {
            dialog.key(KeyEvent::new(KeyCode::Char(ch), modifiers), 80, None);
        };
        for ch in "first choice".chars() {
            send_char(&mut dialog, ch, KeyModifiers::NONE);
        }
        send_char(&mut dialog, 'w', KeyModifiers::CONTROL);
        for ch in "hint".chars() {
            send_char(&mut dialog, ch, KeyModifiers::NONE);
        }
        send_char(&mut dialog, 'w', KeyModifiers::CONTROL);
        send_char(&mut dialog, 'y', KeyModifiers::CONTROL);
        send_char(&mut dialog, 'y', KeyModifiers::ALT);
        dialog.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 80, None);
        assert_eq!(
            dialog.answer(false)["answers"]["Choose items"],
            json!(["first choice"])
        );
    }

    #[test]
    fn questionnaire_timeout_submits_selected_options_without_guessing_unanswered_choices() {
        let input = questions();
        let mut dialog = Dialog::new(&input);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(matches!(
            dialog.key(key(KeyCode::Char(' ')), 80, None),
            Reply::Pending
        ));
        assert!(matches!(
            dialog.key(key(KeyCode::Char('2')), 80, None),
            Reply::Pending
        ));
        assert!(matches!(
            dialog.key(key(KeyCode::Enter), 80, None),
            Reply::Pending
        ));
        dialog.key(key(KeyCode::Down), 80, None);
        let result = AskUserQuestion::accepted_answer(&input, dialog.answer(true)).unwrap();
        assert_eq!(result["answers"]["Choose items"], "First, Second");
        assert_eq!(
            result["annotations"]["Add context"]["unanswered"],
            "timed_out"
        );
        assert_eq!(result["timedOut"], true);
        let content = AskUserQuestion::render_answer(&result);
        assert!(content.contains("Choose items First, Second"));
        assert!(content.contains("Add context No answer was submitted"));
        assert!(content.contains("Use your judgment"));
        assert!(
            AskUserQuestion::question_input(result)
                .unwrap()
                .get("timedOut")
                .is_none()
        );
    }

    #[test]
    fn questionnaire_timeout_counts_unfocused_time_and_restarts_on_keyboard_input() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut timer = Timer::new(Duration::from_secs(60));
        timer.update(at(0), true, false);
        timer.update(at(100), true, false);
        assert_eq!(timer.countdown(), None);
        timer.update(at(100), false, false);
        timer.update(at(140), false, false);
        assert_eq!(timer.countdown(), Some(20));
        timer.update(at(145), true, false);
        timer.update(at(400), false, false);
        assert_eq!(timer.countdown(), Some(15));
        timer.update(at(401), false, true);
        assert_eq!(timer.countdown(), None);
        timer.update(at(460), false, false);
        assert_eq!(timer.countdown(), Some(1));
        timer.update(at(461), false, false);
        assert_eq!(timer.countdown(), Some(0));
    }

    #[test]
    fn questionnaire_normal_submit_keeps_user_text_and_notes() {
        let input = questions();
        let mut dialog = Dialog::new(&input);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for code in [
            KeyCode::Char('n'),
            KeyCode::Char('N'),
            KeyCode::Enter,
            KeyCode::Char('1'),
            KeyCode::Tab,
            KeyCode::Char('3'),
            KeyCode::Char('X'),
        ] {
            assert!(matches!(dialog.key(key(code), 80, None), Reply::Pending));
        }
        assert!(matches!(
            dialog.key(key(KeyCode::Enter), 80, None),
            Reply::Submit
        ));
        let result = AskUserQuestion::accepted_answer(&input, dialog.answer(false)).unwrap();
        assert_eq!(result["answers"]["Choose items"], "First");
        assert_eq!(result["answers"]["Add context"], "X");
        assert_eq!(result["annotations"]["Choose items"]["notes"], "N");
        assert!(result.get("timedOut").is_none());
    }

    #[test]
    fn a_long_custom_answer_scrolls_with_the_caret() {
        let input = questions();
        let mut panel = Panel::new(Box::new(Dialog::new(&input)));
        panel.dialog.start_edit(Edit::Other);
        for ch in "start of a long answer that does not fit the row END".chars() {
            panel.dialog.key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                30,
                None,
            );
        }
        let shown = |panel: &Panel| {
            panel
                .dialog
                .edit
                .as_ref()
                .unwrap()
                .1
                .displayed_as_one_line(20)
                .0
        };
        assert!(shown(&panel).ends_with("END"));
        panel
            .dialog
            .key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 30, None);
        assert!(shown(&panel).starts_with("start"));
    }
}
