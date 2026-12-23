use std::cell::{Cell, RefCell};
use std::future::Future;
use std::io::{self, Write};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use crossterm::queue;
use crossterm::style::{Attribute, Color, SetAttribute};
use noa_code_agent::PermissionComment;
use unicode_width::UnicodeWidthStr;

use super::{Editor, clip_with_ellipsis, label, mouse};

tokio::task_local! {
    static PERMISSION: DecisionScope;
    static PREVIEW: RefCell<Option<EditPreview>>;
}

thread_local! {
    static SUBJECT: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub(crate) fn set_subject(subject: Option<&String>) {
    SUBJECT.set(subject.map(|subject| super::safe_text(subject).replace(['\n', '\t'], " ")));
}

struct DecisionScope {
    comments: bool,
    stop_on_deny: bool,
    answered: Cell<bool>,
    commented: Cell<bool>,
    decisions: RefCell<Decisions>,
}

pub(crate) struct EditPreview {
    pub(crate) action: String,
    pub(crate) path: String,
    pub(crate) diff: String,
}

pub(crate) fn with_preview<T>(preview: Option<EditPreview>, ask: impl FnOnce() -> T) -> T {
    PREVIEW.sync_scope(RefCell::new(preview), ask)
}

pub(crate) fn take_preview() -> Option<EditPreview> {
    PREVIEW
        .try_with(|preview| preview.borrow_mut().take())
        .ok()
        .flatten()
}

pub(crate) fn record_answered() {
    let _ = PERMISSION.try_with(|scope| scope.answered.set(true));
}

pub(crate) fn take_answered_without_comment() -> bool {
    PERMISSION
        .try_with(|scope| scope.answered.take() & !scope.commented.take())
        .unwrap_or_default()
}

#[derive(Default)]
pub(crate) struct Decisions {
    pub(crate) comments: Vec<PermissionComment>,
    pub(crate) interrupt_turn: bool,
}

pub(crate) async fn collect_decisions<T>(
    comments: bool,
    stop_on_deny: bool,
    work: impl Future<Output = T>,
) -> (T, Decisions) {
    PERMISSION
        .scope(
            DecisionScope {
                comments,
                stop_on_deny,
                answered: Cell::default(),
                commented: Cell::default(),
                decisions: RefCell::default(),
            },
            async {
                let result = work.await;
                (result, PERMISSION.with(|scope| scope.decisions.take()))
            },
        )
        .await
}

pub(crate) fn comments_enabled() -> bool {
    PERMISSION
        .try_with(|scope| scope.comments)
        .unwrap_or_default()
}

pub(crate) fn denied_and_ending_turn() -> bool {
    PERMISSION
        .try_with(|scope| scope.decisions.borrow().interrupt_turn)
        .unwrap_or_default()
}

pub(crate) fn record_typed_reply(reply: &str) {
    let reply = reply.trim();
    if reply.eq_ignore_ascii_case("no") || reply.eq_ignore_ascii_case("n") {
        record_decision(true, None);
    }
}

pub(crate) fn supports_comments(tool: &str) -> bool {
    matches!(
        crate::print_output::canonical_tool(tool),
        "Bash" | "Read" | "Write" | "Edit" | "Glob" | "Grep" | "NotebookEdit" | "PowerShell"
    ) || tool.starts_with("mcp__")
}

pub(crate) fn record_attached_reply(denied: bool, comment: Option<&str>) {
    let _ = PERMISSION.try_with(|scope| {
        let mut decisions = scope.decisions.borrow_mut();
        match comment.map(str::trim).filter(|text| !text.is_empty()) {
            Some(text) if denied => decisions
                .comments
                .push(PermissionComment::Denied(text.into())),
            Some(text) => decisions
                .comments
                .push(PermissionComment::Approved(text.into())),
            None if denied => decisions.interrupt_turn = true,
            None => (),
        }
    });
}

fn record_decision(denied: bool, comment: Option<PermissionComment>) {
    let _ = PERMISSION.try_with(|scope| {
        let mut decisions = scope.decisions.borrow_mut();
        if let Some(comment) = comment {
            scope.commented.set(true);
            decisions.comments.push(comment);
        } else if denied && scope.stop_on_deny {
            decisions.interrupt_turn = true;
        }
    });
}

#[derive(Clone, Copy, Default)]
pub(crate) enum Options {
    #[default]
    Standard,
    BashAuto,
    McpVersion,
}

#[derive(Clone, Copy)]
pub(crate) struct PromptOptions {
    pub(crate) buttons: Options,
    pub(crate) comments: bool,
}

type Choice = (&'static str, &'static str, &'static str);

impl Options {
    fn choices(self) -> &'static [Choice] {
        match self {
            Self::Standard => &[("[Allow]", "yes", "allow"), ("[Deny]", "no", "deny")],
            Self::BashAuto => &[
                ("[Allow once]", "yes", "allow once"),
                ("[Deny]", "no", "deny"),
                ("[Allow and enable Auto mode]", "auto", "allow + Auto mode"),
            ],
            Self::McpVersion => &[
                ("[Allow once]", "yes", "allow once"),
                ("[Deny]", "no", "deny"),
                ("[Allow this version]", "version", "allow this version"),
            ],
        }
    }

    fn typed_verb(self, reply: &str) -> &'static str {
        let reply = reply.trim();
        if reply.eq_ignore_ascii_case("no") || reply.eq_ignore_ascii_case("n") {
            return "deny";
        }
        self.choices()
            .iter()
            .find(|(_, answer, _)| *answer == reply)
            .map_or("decline", |(_, _, verb)| verb)
    }
}

const NOTHING_CHOSEN: &str = "  nothing chosen";

#[derive(Default)]
pub(super) struct Buttons {
    options: Options,
    keyboard: bool,
    selected: Option<usize>,
    frame: Option<(u16, usize)>,
    pressed: Option<(u16, u16)>,
    comment: Option<Box<CommentEditor>>,
    subject: Option<String>,
}

#[derive(Default)]
struct CommentEditor {
    saved_reply: Option<String>,
    drafts: [String; 2],
}

impl CommentEditor {
    fn editing(&self) -> bool {
        self.saved_reply.is_some()
    }
}

pub(super) enum Input {
    Pass,
    Redraw,
    Answer(Answer),
}

pub(super) struct Answer {
    verdict: &'static str,
    comment: Option<String>,
}

impl Answer {
    pub(super) fn submit(self) -> &'static str {
        let denied = self.verdict == "no";
        record_decision(
            denied,
            self.comment.map(|text| {
                if denied {
                    PermissionComment::Denied(text)
                } else {
                    PermissionComment::Approved(text)
                }
            }),
        );
        self.verdict
    }

    pub(super) fn into_attached(self) -> (bool, Option<String>) {
        (self.verdict == "yes", self.comment)
    }
}

impl Buttons {
    pub(super) fn new(options: Options) -> Self {
        Self {
            options,
            ..Self::default()
        }
    }

    pub(super) fn prompt(options: PromptOptions) -> Self {
        let mut buttons = Self::new(options.buttons);
        buttons.keyboard = true;
        buttons.comment = options.comments.then(Box::default);
        buttons.subject = SUBJECT.take();
        buttons
    }

    pub(super) fn subject(&self) -> Option<&str> {
        self.subject.as_deref()
    }

    pub(super) fn uses_keyboard_choices(&self) -> bool {
        self.keyboard
    }

    fn editing(&self) -> bool {
        self.comment
            .as_ref()
            .is_some_and(|comment| comment.editing())
    }

    pub(super) fn comment_caption(&self) -> Option<&'static str> {
        self.editing()
            .then(|| self.caption(self.selected.unwrap_or_default()))
    }

    fn caption(&self, index: usize) -> &'static str {
        let caption = self.options.choices()[index].0;
        &caption[1..caption.len() - 1]
    }

    pub(super) fn fits(&self, width: usize) -> bool {
        let choices = self.options.choices();
        choices[0].0.len() + 1 + choices[1].0.len() <= width
    }

    fn visible(&self, width: usize) -> impl Iterator<Item = (usize, &'static str, &'static str)> {
        self.options
            .choices()
            .iter()
            .scan(0, move |column, &(caption, answer, _)| {
                let start = *column;
                *column += caption.len() + 1;
                (start + caption.len() <= width).then_some((start, caption, answer))
            })
    }

    fn choice_count(&self) -> usize {
        self.frame
            .map_or(2, |(_, width)| self.visible(width).count().max(2))
    }

    pub(super) fn paint(
        &mut self,
        out: &mut impl Write,
        row: u16,
        width: usize,
    ) -> io::Result<usize> {
        if self.frame != Some((row, width)) {
            self.pressed = None;
        }
        self.frame = Some((row, width));
        let choice_count = self.choice_count();
        self.selected = self.selected.filter(|&index| index < choice_count);
        let mut used = 0;
        for (index, (start, caption, _)) in self.visible(width).enumerate() {
            if start > used {
                write!(out, "{}", " ".repeat(start - used))?;
            }
            let chosen = self.selected == Some(index);
            if chosen {
                queue!(out, SetAttribute(Attribute::Reverse))?;
            }
            label(out, caption, Color::Yellow)?;
            if chosen {
                queue!(out, SetAttribute(Attribute::NoReverse))?;
            }
            used = start + caption.len();
        }
        if self.keyboard && self.selected.is_none() && used + NOTHING_CHOSEN.len() <= width {
            label(out, NOTHING_CHOSEN, Color::Grey)?;
            used += NOTHING_CHOSEN.len();
        }
        Ok(used)
    }

    fn key_items(&self, typed: &str) -> Vec<String> {
        let verb = |index: usize| self.options.choices()[index].2;
        if self.editing() {
            return vec![
                format!("Enter {}", verb(self.selected.unwrap_or_default())),
                "Tab close comment".to_owned(),
            ];
        }
        if !typed.trim().is_empty() {
            return vec![format!("Enter {}", self.options.typed_verb(typed))];
        }
        let mut items = vec![
            format!("Enter {}", self.selected.map_or("decline", verb)),
            "↑↓ choose".to_owned(),
        ];
        if self.comment.is_some() && self.selected.is_some_and(|index| index < 2) {
            items.push("Tab comment".to_owned());
        }
        items
    }

    pub(super) fn key_hint(&self, typed: &str, width: usize) -> String {
        let mut items = self.key_items(typed);
        items.push("Ctrl+C interrupt".to_owned());
        fit_items(items, width)
    }

    pub(super) fn attached_hint(&self, typed: &str, width: usize) -> String {
        let items = if !self.keyboard || !typed.trim().is_empty() {
            Vec::new()
        } else if self.selected.is_some() {
            self.key_items(typed)
        } else {
            vec!["↑↓ choose".to_owned()]
        };
        fit_items(items, width)
    }

    pub(super) fn clear(&mut self) {
        self.frame = None;
        self.pressed = None;
        self.selected = self.selected.filter(|&index| index < 2);
    }

    pub(super) fn input(
        &mut self,
        event: &Event,
        editor: &mut Editor,
        capture: Option<&mouse::Capture>,
    ) -> Input {
        if let Some(verdict) = self.answer(event, capture) {
            return Input::Answer(Answer {
                verdict,
                comment: None,
            });
        }
        if !self.keyboard {
            return Input::Pass;
        }
        let choice_count = self.choice_count();
        let Event::Key(key) = event else {
            return Input::Pass;
        };
        if key.kind == KeyEventKind::Release {
            return Input::Pass;
        }
        let editing = self.editing();
        let selected = self.selected.unwrap_or_default();
        let choices = self.options.choices();
        let verdict = choices[selected].1;
        match (key.code, key.modifiers, &mut self.comment) {
            (KeyCode::Tab, KeyModifiers::NONE, Some(comment))
            | (KeyCode::BackTab, _, Some(comment))
                if editing =>
            {
                comment.drafts[selected] = editor.take();
                editor.replace_text(&comment.saved_reply.take().unwrap());
                Input::Redraw
            }
            (KeyCode::Tab, KeyModifiers::NONE, Some(comment)) => {
                if selected < comment.drafts.len() {
                    self.selected = Some(selected);
                    comment.saved_reply = Some(editor.take());
                    editor.replace_text(&comment.drafts[selected]);
                }
                Input::Redraw
            }
            (
                direction @ (KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down),
                KeyModifiers::NONE,
                _,
            ) if !editing && editor.text().is_empty() => {
                let back = matches!(direction, KeyCode::Left | KeyCode::Up);
                self.selected = Some(match (self.selected, back) {
                    (None, true) => 0,
                    (None, false) => 1,
                    (Some(index), true) => (index + choice_count - 1) % choice_count,
                    (Some(index), false) => (index + 1) % choice_count,
                });
                Input::Redraw
            }
            (KeyCode::Enter, KeyModifiers::NONE, _) if editing => {
                let text = editor.take();
                let text = text.trim();
                let comment = (!text.is_empty()).then(|| text.to_owned());
                Input::Answer(Answer { verdict, comment })
            }
            (KeyCode::Enter, KeyModifiers::NONE, _)
                if self.selected.is_some() && editor.text().is_empty() =>
            {
                Input::Answer(Answer {
                    verdict,
                    comment: None,
                })
            }
            _ => Input::Pass,
        }
    }

    pub(super) fn answer(
        &mut self,
        event: &Event,
        capture: Option<&mouse::Capture>,
    ) -> Option<&'static str> {
        let (row, width) = self.frame?;
        let capture = capture.filter(|capture| capture.clicks_enabled())?;
        let Event::Mouse(mouse) = event else {
            self.pressed = None;
            return None;
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.pressed = capture.click(*mouse),
            MouseEventKind::Up(MouseButton::Left) => {
                let pressed = self.pressed.take()?;
                if pressed == (mouse.column, mouse.row)
                    && mouse.row == row
                    && mouse.modifiers == KeyModifiers::NONE
                {
                    let column = usize::from(mouse.column);
                    return self.visible(width).find_map(|(start, caption, answer)| {
                        (start..start + caption.len())
                            .contains(&column)
                            .then_some(answer)
                    });
                }
            }
            _ => self.pressed = None,
        }
        None
    }
}

fn fit_items(mut items: Vec<String>, width: usize) -> String {
    while items.len() > 1 && items.join(" · ").width() > width {
        items.pop();
    }
    clip_with_ellipsis(&items.join(" · "), width)
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    #[test]
    fn approval_auto_mode_choice_ignores_tab_and_does_not_submit_the_one_time_draft() {
        let mut buttons = Buttons::prompt(PromptOptions {
            buttons: Options::BashAuto,
            comments: true,
        });
        let mut editor = Editor::default();
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        buttons.paint(&mut Vec::new(), 0, 100).unwrap();
        buttons.input(&key(KeyCode::Tab), &mut editor, None);
        editor.insert("One-time approval only");
        buttons.input(&key(KeyCode::Tab), &mut editor, None);
        buttons.input(&key(KeyCode::Left), &mut editor, None);
        assert!(matches!(
            buttons.input(&key(KeyCode::Tab), &mut editor, None),
            Input::Redraw
        ));
        assert!(buttons.comment_caption().is_none());
        let Input::Answer(answer) = buttons.input(&key(KeyCode::Enter), &mut editor, None) else {
            panic!("expected Auto mode selection");
        };
        assert_eq!(answer.submit(), "auto");
    }

    #[test]
    fn approval_auto_mode_choice_is_cleared_when_its_button_no_longer_fits() {
        let mut buttons = Buttons::prompt(PromptOptions {
            buttons: Options::BashAuto,
            comments: true,
        });
        let mut editor = Editor::default();
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        buttons.paint(&mut Vec::new(), 0, 100).unwrap();
        buttons.input(&key(KeyCode::Left), &mut editor, None);
        buttons.input(&key(KeyCode::Left), &mut editor, None);
        buttons.paint(&mut Vec::new(), 0, 30).unwrap();
        assert!(matches!(
            buttons.input(&key(KeyCode::Enter), &mut editor, None),
            Input::Pass
        ));
    }

    #[test]
    fn approval_closed_comment_submits_the_choice_without_the_saved_draft() {
        let mut buttons = Buttons::prompt(PromptOptions {
            buttons: Options::Standard,
            comments: true,
        });
        let mut editor = Editor::default();
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        buttons.input(&key(KeyCode::Tab), &mut editor, None);
        editor.insert("Unsubmitted comment");
        buttons.input(&key(KeyCode::Tab), &mut editor, None);
        let Input::Answer(answer) = buttons.input(&key(KeyCode::Enter), &mut editor, None) else {
            panic!("expected one-time approval");
        };
        assert_eq!(answer.submit(), "yes");
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn painted(buttons: &mut Buttons, width: usize) -> String {
        let mut out = Vec::new();
        buttons.paint(&mut out, 0, width).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn approval_buttons_highlight_only_the_chosen_button_and_say_when_nothing_is_chosen() {
        let reverse = SetAttribute(Attribute::Reverse).to_string();
        let mut buttons = Buttons::prompt(PromptOptions {
            buttons: Options::Standard,
            comments: true,
        });
        let mut editor = Editor::default();
        let idle = painted(&mut buttons, 39);
        assert!(!idle.contains(&reverse), "{idle:?}");
        assert_eq!(
            super::super::mouse::plain_row(&idle),
            "[Allow] [Deny]  nothing chosen"
        );

        buttons.input(&key(KeyCode::Down), &mut editor, None);
        let chosen = painted(&mut buttons, 39);
        assert_eq!(chosen.matches(&reverse).count(), 1, "{chosen:?}");
        let highlighted = &chosen[chosen.find(&reverse).unwrap()..];
        assert!(
            highlighted.find("[Deny]").unwrap()
                < highlighted
                    .find(&SetAttribute(Attribute::NoReverse).to_string())
                    .unwrap(),
            "{chosen:?}"
        );
        assert!(!highlighted.contains("[Allow]"), "{chosen:?}");
        assert_eq!(super::super::mouse::plain_row(&chosen), "[Allow] [Deny]");
    }

    #[test]
    fn approval_arrows_from_no_choice_pick_allow_going_up_and_deny_going_down() {
        for (code, verdict) in [
            (KeyCode::Up, "yes"),
            (KeyCode::Left, "yes"),
            (KeyCode::Down, "no"),
            (KeyCode::Right, "no"),
        ] {
            let mut buttons = Buttons::prompt(PromptOptions {
                buttons: Options::Standard,
                comments: false,
            });
            let mut editor = Editor::default();
            buttons.paint(&mut Vec::new(), 0, 80).unwrap();
            assert!(matches!(
                buttons.input(&key(KeyCode::Enter), &mut editor, None),
                Input::Pass
            ));
            buttons.input(&key(code), &mut editor, None);
            let Input::Answer(answer) = buttons.input(&key(KeyCode::Enter), &mut editor, None)
            else {
                panic!("expected an answer after {code:?}");
            };
            assert_eq!(answer.verdict, verdict, "{code:?}");
        }
    }

    #[test]
    fn approval_key_hint_names_what_enter_does_in_every_state() {
        let mut buttons = Buttons::prompt(PromptOptions {
            buttons: Options::BashAuto,
            comments: true,
        });
        let mut editor = Editor::default();
        buttons.paint(&mut Vec::new(), 0, 80).unwrap();
        assert_eq!(
            buttons.key_hint("", 80),
            "Enter decline · ↑↓ choose · Ctrl+C interrupt"
        );
        assert_eq!(
            buttons.key_hint("yes", 80),
            "Enter allow once · Ctrl+C interrupt"
        );
        assert_eq!(
            buttons.key_hint(" no ", 80),
            "Enter deny · Ctrl+C interrupt"
        );
        assert_eq!(
            buttons.key_hint("auto", 80),
            "Enter allow + Auto mode · Ctrl+C interrupt"
        );
        assert_eq!(
            buttons.key_hint("maybe", 80),
            "Enter decline · Ctrl+C interrupt"
        );

        buttons.input(&key(KeyCode::Up), &mut editor, None);
        assert_eq!(
            buttons.key_hint("", 80),
            "Enter allow once · ↑↓ choose · Tab comment · Ctrl+C interrupt"
        );
        assert_eq!(buttons.key_hint("", 39), "Enter allow once · ↑↓ choose");
        assert_eq!(buttons.key_hint("", 12), "Enter allow…");

        buttons.input(&key(KeyCode::Up), &mut editor, None);
        assert_eq!(
            buttons.key_hint("", 80),
            "Enter allow + Auto mode · ↑↓ choose · Ctrl+C interrupt"
        );

        buttons.input(&key(KeyCode::Down), &mut editor, None);
        buttons.input(&key(KeyCode::Tab), &mut editor, None);
        assert_eq!(
            buttons.key_hint("", 80),
            "Enter allow once · Tab close comment · Ctrl+C interrupt"
        );
    }

    #[test]
    fn approval_attached_hint_claims_no_enter_action_before_a_choice() {
        let mut buttons = Buttons::prompt(PromptOptions {
            buttons: Options::Standard,
            comments: true,
        });
        let mut editor = Editor::default();
        buttons.paint(&mut Vec::new(), 0, 80).unwrap();
        assert_eq!(buttons.attached_hint("", 80), "↑↓ choose");
        assert_eq!(buttons.attached_hint("yes", 80), "");
        buttons.input(&key(KeyCode::Down), &mut editor, None);
        assert_eq!(
            buttons.attached_hint("", 80),
            "Enter deny · ↑↓ choose · Tab comment"
        );
        assert_eq!(Buttons::new(Options::Standard).attached_hint("", 80), "");
    }
}
