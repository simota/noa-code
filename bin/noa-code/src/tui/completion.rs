use std::io::{self, Write};
use std::ops::Range;

use crossterm::event::{Event, KeyEventKind};
use crossterm::style::Color;
use unicode_width::UnicodeWidthStr;

use super::keybindings::{AutocompleteKey, AutocompleteScope, ChatInput, ChatKey, KeyContext};
use super::{Editor, clip_with_ellipsis, command_names, label, mention_query};

#[derive(Clone, Copy)]
pub(super) enum Suggestions<'a> {
    Entries(&'a [String]),
    Commands(&'a Commands),
    Menu(&'a [String], usize),
}

pub(super) struct VimMenu(Option<Vec<char>>);

impl VimMenu {
    pub(super) fn new(editor: &Editor, scope: Option<AutocompleteScope>) -> Self {
        Self(
            (editor.vim_mode().is_some() && matches!(scope, Some(AutocompleteScope::Menu)))
                .then(|| editor.text().to_vec()),
        )
    }

    pub(super) fn remains_visible(&self, editor: &Editor) -> bool {
        !editor.vim_typing() && self.0.as_deref() == Some(editor.text())
    }

    pub(super) fn input(
        &self,
        editor: &Editor,
        event: &Event,
        chat: &mut ChatInput,
    ) -> Option<(ChatKey, Option<String>)> {
        if self.remains_visible(editor)
            && let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
        {
            let (binding, notice) = chat.try_accept_in(*key, KeyContext::Autocomplete);
            return (binding != ChatKey::Pass).then_some((binding, notice));
        }
        None
    }
}

impl Suggestions<'_> {
    pub(super) fn scope(self, fullscreen: bool) -> Option<AutocompleteScope> {
        match self {
            Self::Entries(entries) | Self::Menu(entries, _) if !entries.is_empty() => {
                Some(AutocompleteScope::Menu)
            }
            Self::Commands(commands) if commands.list_visible(fullscreen) => {
                Some(AutocompleteScope::Menu)
            }
            Self::Commands(commands) if commands.menu == Menu::Automatic => {
                Some(AutocompleteScope::Inline)
            }
            _ => None,
        }
    }

    pub(super) fn line(
        self,
        editor: &Editor,
        width: usize,
        fullscreen: bool,
        accept_hint: Option<&str>,
    ) -> Option<Line> {
        let (entries, selected) = match self {
            Self::Entries(entries) => (entries, None),
            Self::Commands(commands) if commands.list_visible(fullscreen) => (
                commands.entries.as_slice(),
                commands.selected().then_some(0),
            ),
            Self::Commands(_) | Self::Menu(..) => return None,
        };
        (!entries.is_empty()).then(|| Line::new(editor, entries, width, selected, accept_hint))
    }

    pub(super) fn ghost(self, fullscreen: bool) -> Option<String> {
        match self {
            Self::Commands(commands) if !fullscreen => commands.ghost(),
            _ => None,
        }
    }

    pub(super) fn insert(self, editor: &mut Editor, choice: usize) {
        match self {
            Self::Entries(entries) | Self::Menu(entries, _) => {
                editor.replace_text(&entries[choice]);
            }
            Self::Commands(commands) => commands.insert(editor, choice),
        }
    }
}

#[derive(Default)]
pub(super) struct Dismissed(Option<(Vec<char>, usize)>);

impl Dismissed {
    pub(super) fn remember(&mut self, editor: &Editor) {
        self.0 = Some((editor.text().to_vec(), editor.cursor()));
    }

    pub(super) fn unchanged(&mut self, editor: &Editor) -> bool {
        if self
            .0
            .as_ref()
            .is_some_and(|(text, cursor)| text == editor.text() && *cursor == editor.cursor())
        {
            return true;
        }
        self.0 = None;
        false
    }
}

pub(super) struct Commands {
    token: Range<usize>,
    prefix: String,
    entries: Vec<String>,
    menu: Menu,
}

#[derive(PartialEq, Eq)]
enum Menu {
    Automatic,
    Open,
    Selected,
}

impl Commands {
    pub(super) fn new(editor: &Editor, extra: &[String], advisor_enabled: bool) -> Option<Self> {
        let text = editor.text();
        let cursor = editor.cursor();
        let start = text[..cursor].iter().rposition(|ch| ch.is_whitespace())? + 1;
        let first = text.iter().position(|ch| !ch.is_whitespace())?;
        if start == cursor || start <= first || matches!(text[first], '/' | '!') {
            return None;
        }
        let end = text[cursor..]
            .iter()
            .position(|ch| ch.is_whitespace())
            .map_or(text.len(), |offset| cursor + offset);
        if text[start] != '/'
            || !text[start + 1..end]
                .iter()
                .all(|&ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ':'))
        {
            return None;
        }
        let prefix: String = text[start..cursor].iter().collect();
        let entries: Vec<_> = command_names(extra, advisor_enabled)
            .filter(|name| {
                name.starts_with(&prefix)
                    || name
                        .rsplit_once(':')
                        .is_some_and(|(_, bare)| bare.starts_with(&prefix[1..]))
            })
            .map(str::to_owned)
            .collect();
        if entries.is_empty() || entries.len() == 1 && entries[0] == prefix && cursor == end {
            return None;
        }
        Some(Self {
            token: start..end,
            prefix,
            entries,
            menu: Menu::Automatic,
        })
    }

    fn selected(&self) -> bool {
        self.menu == Menu::Selected
    }

    fn list_visible(&self, fullscreen: bool) -> bool {
        match self.menu {
            Menu::Automatic => fullscreen && self.prefix != "/",
            Menu::Open | Menu::Selected => true,
        }
    }

    fn ghost(&self) -> Option<String> {
        if self.menu != Menu::Automatic || self.prefix == "/" {
            return None;
        }
        let name = &self.entries[0];
        let mut ghost = name
            .strip_prefix(&self.prefix)
            .map_or_else(|| format!(" → {name}"), str::to_owned);
        if self.entries.len() > 1 {
            ghost.push_str(&format!(" +{}", self.entries.len() - 1));
        }
        Some(ghost)
    }

    fn insert(&self, editor: &mut Editor, choice: usize) {
        editor.replace_range(self.token.clone(), &self.entries[choice]);
    }

    pub(super) fn accept_selected(commands: &mut Option<Self>, editor: &mut Editor) -> bool {
        if let Some(menu) = commands.as_ref().filter(|menu| menu.selected()) {
            menu.insert(editor, 0);
            *commands = None;
            true
        } else {
            false
        }
    }

    pub(super) fn complete(
        commands: &mut Option<Self>,
        editor: &mut Editor,
        action: AutocompleteKey,
        fullscreen: bool,
    ) {
        let menu = commands.as_mut().expect("active command completion");
        match action {
            AutocompleteKey::Accept
                if !menu.list_visible(fullscreen)
                    && (menu.prefix == "/" || !fullscreen && menu.entries.len() > 1) =>
            {
                menu.menu = Menu::Open;
            }
            AutocompleteKey::Accept => {
                menu.insert(editor, 0);
                *commands = None;
            }
            AutocompleteKey::Previous => {
                menu.entries.rotate_right(1);
                menu.menu = Menu::Selected;
            }
            AutocompleteKey::Next => {
                if menu.selected() {
                    menu.entries.rotate_left(1);
                }
                menu.menu = Menu::Selected;
            }
            AutocompleteKey::Dismiss => *commands = None,
            AutocompleteKey::Unbound => {}
        }
    }
}

pub(super) struct Line {
    pub(super) text: String,
    choices: Vec<Choice>,
    selected: Option<usize>,
    actions: bool,
}

struct Choice {
    bytes: Range<usize>,
    columns: Range<usize>,
}

impl Line {
    pub(super) fn shortcuts(hint: &str, width: usize) -> Option<Self> {
        let mut text = hint.to_owned();
        let mut choices = Vec::new();
        for command in ["/diff", "/model", "/status"] {
            let start = text.width() + 2;
            if start + command.len() + 2 > width {
                break;
            }
            text.push_str("  ");
            let byte = text.len();
            text.push_str(&format!(" {command} "));
            choices.push(Choice {
                bytes: byte..text.len(),
                columns: start..text.width(),
            });
        }
        (!choices.is_empty()).then_some(Self {
            text,
            choices,
            selected: None,
            actions: true,
        })
    }

    pub(super) fn shortcut(&self, index: usize) -> Option<&str> {
        self.actions
            .then(|| self.text[self.choices[index].bytes.clone()].trim())
    }

    fn new(
        editor: &Editor,
        matches: &[String],
        width: usize,
        selected: Option<usize>,
        accept_hint: Option<&str>,
    ) -> Self {
        let draft: String = editor.text().iter().collect();
        let prefix = noa_code_tools::file_mentions::completion_query(&draft)
            .map(|(prefix, _)| prefix)
            .or_else(|| mention_query(&draft).map(|(prefix, _)| prefix));
        let mut full = format!("{}:", accept_hint.unwrap_or("Suggestions"));
        let mut spans = Vec::with_capacity(matches.len());
        let emoji = super::emoji::query(&draft).map(|(prefix, _)| prefix);
        for (index, entry) in matches.iter().enumerate() {
            let shortcode = emoji
                .and_then(|prefix| entry.strip_prefix(prefix))
                .and_then(super::emoji::label);
            let name = prefix
                .and_then(|prefix| entry.strip_prefix(prefix))
                .filter(|value| value.starts_with('@'))
                .unwrap_or(entry);
            let name = shortcode.as_deref().unwrap_or(name);
            full.push_str(if index == 0 { " " } else { "  " });
            let start = full.len();
            full.push_str(name);
            spans.push(start..full.len());
        }
        let text = clip_with_ellipsis(&full, width);
        let visible = if width != 0 && full.width() > width {
            text.len() - '…'.len_utf8()
        } else {
            text.len()
        };
        let choices = spans
            .into_iter()
            .take_while(|span| span.start < visible)
            .map(|span| {
                let bytes = span.start..span.end.min(visible);
                let columns = text[..bytes.start].width()..text[..bytes.end].width();
                Choice { bytes, columns }
            })
            .collect();
        Self {
            text,
            choices,
            selected,
            actions: false,
        }
    }

    pub(super) fn has_choices(&self) -> bool {
        !self.choices.is_empty()
    }

    pub(super) fn choice_at(&self, column: u16) -> Option<usize> {
        self.choices
            .iter()
            .position(|choice| choice.columns.contains(&usize::from(column)))
    }

    pub(super) fn draw(&self, out: &mut impl Write, hovered: Option<usize>) -> io::Result<()> {
        if self.actions {
            let mut offset = 0;
            for (index, choice) in self.choices.iter().enumerate() {
                label(out, &self.text[offset..choice.bytes.start], Color::Grey)?;
                let color = if hovered == Some(index) {
                    Color::Cyan
                } else {
                    Color::DarkCyan
                };
                super::surface::badge(
                    out,
                    &self.text[choice.bytes.clone()],
                    super::theme::color(color),
                )?;
                offset = choice.bytes.end;
            }
            return Ok(());
        }
        if let Some(index) = hovered
            .or(self.selected)
            .filter(|&index| index < self.choices.len())
        {
            let bytes = self.choices[index].bytes.clone();
            let highlight = format!(
                "{}\x1b[7m{}\x1b[27m{}",
                &self.text[..bytes.start],
                &self.text[bytes.clone()],
                &self.text[bytes.end..]
            );
            label(out, &highlight, Color::Grey)
        } else {
            label(out, &self.text, Color::Grey)
        }
    }
}

const MENU_ROWS: usize = 8;
const MIN_DESCRIPTION: usize = 8;

#[derive(Default)]
pub(super) struct MenuKeys {
    pub(super) accept: Option<String>,
    pub(super) choose: Option<String>,
    pub(super) dismiss: Option<String>,
}

pub(super) fn is_command_menu(draft: &[char], entries: &[String]) -> bool {
    draft.first() == Some(&'/')
        && !draft.iter().any(|ch| ch.is_whitespace())
        && !entries.is_empty()
        && entries
            .iter()
            .all(|entry| entry.starts_with('/') && !entry.contains(char::is_whitespace))
}

pub(super) fn menu_rows(height: u16) -> usize {
    usize::from(height / 3).clamp(1, MENU_ROWS)
}

pub(super) struct CommandMenu {
    rows: Vec<(String, String)>,
    first: usize,
    selected: usize,
    width: usize,
    pub(super) caption: String,
}

impl CommandMenu {
    pub(super) fn new(
        entries: &[String],
        selected: usize,
        draft: &[char],
        (width, rows): (usize, usize),
        keys: &MenuKeys,
    ) -> Self {
        let count = rows.min(entries.len());
        let first = (selected + 1).saturating_sub(count);
        let visible = &entries[first..first + count];
        let inner = width.saturating_sub(2);
        let names = visible
            .iter()
            .map(|name| name.width())
            .max()
            .unwrap_or(0)
            .min(inner / 2);
        let room = inner.saturating_sub(names + 2);
        let rows = visible
            .iter()
            .map(|name| {
                let name = clip_with_ellipsis(name, names);
                let description = super::command_description(name.as_str())
                    .filter(|_| room >= MIN_DESCRIPTION)
                    .map_or_else(String::new, |description| {
                        format!("  {}", clip_with_ellipsis(&description, room))
                    });
                (pad(&name, names), description)
            })
            .collect();
        let draft: String = draft.iter().collect();
        let position =
            (entries.len() > count).then(|| format!("{}/{}", selected + 1, entries.len()));
        Self {
            rows,
            first,
            selected,
            width: inner,
            caption: caption(position, entries[selected] == draft, keys, width),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn entry_at(&self, row: usize) -> Option<usize> {
        (row < self.rows.len()).then_some(self.first + row)
    }

    pub(super) fn draw(&self, out: &mut impl Write, hovered: Option<usize>) -> io::Result<()> {
        let highlighted = hovered.unwrap_or(self.selected);
        for (offset, (name, description)) in self.rows.iter().enumerate() {
            super::frame::next_row(out)?;
            if self.first + offset == highlighted {
                label(out, "› ", Color::Cyan)?;
                let row = pad(&format!("{name}{description}"), self.width);
                if super::surface::enabled(self.width) {
                    let accent = super::theme::color(Color::Cyan);
                    write!(
                        out,
                        "{}\x1b[7m{row}\x1b[27m{}",
                        crossterm::style::SetForegroundColor(accent),
                        crossterm::style::ResetColor
                    )?;
                } else {
                    write!(out, "\x1b[7m{row}\x1b[27m")?;
                }
            } else {
                label(out, &format!("  {name}"), Color::Cyan)?;
                label(out, description, Color::Grey)?;
            }
        }
        Ok(())
    }
}

fn pad(text: &str, width: usize) -> String {
    format!("{text}{}", " ".repeat(width.saturating_sub(text.width())))
}

fn caption(position: Option<String>, exact: bool, keys: &MenuKeys, width: usize) -> String {
    let primary = if exact {
        "Enter run".to_owned()
    } else {
        keys.accept.as_ref().map_or_else(
            || "Enter complete".to_owned(),
            |key| format!("{key}/Enter complete"),
        )
    };
    let keep = usize::from(position.is_some()) + 1;
    let mut items: Vec<String> = position
        .into_iter()
        .chain([primary])
        .chain(keys.choose.as_ref().map(|key| format!("{key} choose")))
        .chain(keys.dismiss.as_ref().map(|key| format!("{key} close")))
        .collect();
    while items.len() > keep && items.join(" · ").width() > width {
        items.pop();
    }
    clip_with_ellipsis(&items.join(" · "), width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_candidates_use_visible_cells_and_leave_the_ellipsis_inactive() {
        let mut editor = Editor::default();
        editor.insert("Review @");
        let choices = ["Review @界界 ".into(), "Review @other ".into()];
        let line = Line::new(&editor, &choices, 9, None, Some("Tab"));
        assert_eq!(line.text, "Tab: @界…");
        assert_eq!(line.choice_at(4), None);
        assert_eq!(line.choice_at(6), Some(0));
        assert_eq!(line.choice_at(7), Some(0));
        assert_eq!(line.choice_at(8), None);
    }

    fn keys() -> MenuKeys {
        MenuKeys {
            accept: Some("Tab".into()),
            choose: Some("↑↓".into()),
            dismiss: Some("Esc".into()),
        }
    }

    fn drawn(menu: &CommandMenu, hovered: Option<usize>) -> Vec<String> {
        let mut out = Vec::new();
        menu.draw(&mut out, hovered).unwrap();
        String::from_utf8(out)
            .unwrap()
            .split("\r\n")
            .skip(1)
            .map(super::super::strip_terminal_escapes)
            .collect()
    }

    #[test]
    fn shortcut_buttons_obey_cell_boundaries_and_never_clip_a_command() {
        let line = Line::shortcuts("入力", 23).unwrap();
        assert_eq!(line.choice_at(5), None);
        assert_eq!(line.choice_at(6), Some(0));
        assert_eq!(line.shortcut(0), Some("/diff"));
        assert_eq!(line.choice_at(13), None);
        assert_eq!(line.choice_at(22), Some(1));
        assert_eq!(line.shortcut(1), Some("/model"));
        assert_eq!(line.choice_at(23), None);
        assert!(Line::shortcuts("入力", 12).is_none());
    }

    #[test]
    fn menu_rows_fit_the_terminal_height() {
        assert_eq!([2, 12, 14, 16, 24, 60].map(menu_rows), [1, 4, 4, 5, 8, 8]);
    }

    #[test]
    fn command_menu_keeps_the_selection_visible_and_counts_hidden_entries() {
        let entries: Vec<String> = (0..20).map(|index| format!("/c{index}")).collect();
        let draft: Vec<char> = "/c".chars().collect();
        let menu = CommandMenu::new(&entries, 10, &draft, (80, 4), &keys());
        assert_eq!(menu.len(), 4);
        assert_eq!(
            [0, 3, 4].map(|row| menu.entry_at(row)),
            [Some(7), Some(10), None]
        );
        assert_eq!(
            menu.caption,
            "11/20 · Tab/Enter complete · ↑↓ choose · Esc close"
        );
        let all = CommandMenu::new(&entries[..3], 0, &draft, (80, 4), &keys());
        assert_eq!(all.len(), 3);
        assert_eq!(all.caption, "Tab/Enter complete · ↑↓ choose · Esc close");
    }

    #[test]
    fn command_menu_marks_one_row_and_clips_descriptions_to_the_width() {
        let entries = ["/status".to_owned(), "/model".to_owned()];
        let draft: Vec<char> = "/status".chars().collect();
        let menu = CommandMenu::new(&entries, 0, &draft, (30, 8), &keys());
        assert_eq!(
            drawn(&menu, None),
            [
                "› /status  Show model, permis…",
                "  /model   Choose a model for…"
            ]
        );
        assert_eq!(drawn(&menu, Some(1))[1], "› /model   Choose a model for…");
        let mut raw = Vec::new();
        menu.draw(&mut raw, None).unwrap();
        assert!(String::from_utf8(raw).unwrap().contains("\x1b[7m/status "));
        assert_eq!(menu.caption, "Enter run · ↑↓ choose");
        let narrow = CommandMenu::new(&entries, 1, &draft, (16, 8), &keys());
        assert_eq!(drawn(&narrow, None), ["  /status", "› /model        "]);
    }

    #[test]
    fn menu_caption_drops_secondary_keys_before_clipping() {
        let wide = caption(Some("3/41".into()), false, &keys(), 80);
        assert_eq!(wide, "3/41 · Tab/Enter complete · ↑↓ choose · Esc close");
        assert_eq!(
            caption(Some("3/41".into()), false, &keys(), 39),
            "3/41 · Tab/Enter complete · ↑↓ choose"
        );
        assert_eq!(
            caption(Some("3/41".into()), false, &keys(), 30),
            "3/41 · Tab/Enter complete"
        );
        assert_eq!(
            caption(Some("3/41".into()), false, &keys(), 10),
            "3/41 · Ta…"
        );
        assert_eq!(
            caption(None, false, &MenuKeys::default(), 80),
            "Enter complete"
        );
    }

    #[test]
    fn only_a_bare_slash_draft_with_command_entries_opens_the_menu() {
        let draft = |text: &str| text.chars().collect::<Vec<_>>();
        let commands = ["/status".to_owned()];
        assert!(is_command_menu(&draft("/st"), &commands));
        assert!(!is_command_menu(&draft("/st"), &[]));
        assert!(!is_command_menu(
            &draft("/add-dir s"),
            &["/add-dir src".into()]
        ));
        assert!(!is_command_menu(&draft("/tmp"), &["/tmp dir".into()]));
        assert!(!is_command_menu(&draft("st"), &commands));
    }
}
