use std::collections::BTreeMap;
use std::io::{self, Write};

use crossterm::cursor::{Hide, MoveTo};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crossterm::style::Color;
use crossterm::terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};
use crossterm::{execute, queue};
use unicode_width::UnicodeWidthStr;

use super::super::command_menu::command_description;
use super::super::commands::COMMAND_GROUPS;
use super::super::keybindings::{ChatInput, SelectKey, TabKey};
use super::super::prompt_hints::Shortcut;
use super::super::text::fit_hint;
use super::super::{
    COMMANDS, clip_with_ellipsis, command_help, command_names, label, safe_text, shortcut_groups,
};
use super::{Action, wrap_words};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Commands,
    Custom,
}

impl Tab {
    const ALL: [Self; 3] = [Self::General, Self::Commands, Self::Custom];

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Commands => "Commands",
            Self::Custom => "Custom commands",
        }
    }

    fn switch(self, direction: TabKey) -> Self {
        match (self, direction) {
            (Self::General, TabKey::Next) | (Self::Custom, TabKey::Previous) => Self::Commands,
            (Self::Commands, TabKey::Next) | (Self::General, TabKey::Previous) => Self::Custom,
            (Self::Custom, TabKey::Next) | (Self::Commands, TabKey::Previous) => Self::General,
        }
    }
}

struct Entry {
    name: String,
    usage: String,
    description: String,
    group: Option<&'static str>,
}

type Row = Vec<(String, Color)>;

pub(super) struct Browser {
    tab: Tab,
    commands: Vec<Entry>,
    custom: Vec<Entry>,
    filter: String,
    selected: Option<usize>,
    offset: usize,
    page: usize,
    general_rows: usize,
    choosable: bool,
    chosen: Option<String>,
}

impl Browser {
    pub(super) fn new(
        skills: &noa_code_tools::ContextFiles,
        mcp: &crate::mcp::Connections,
        advisor_enabled: bool,
    ) -> Self {
        let mut commands = command_names(&[], advisor_enabled)
            .map(|name| {
                let (usage, description) = if name == "/help" {
                    (
                        "/help [command]".to_owned(),
                        "Browse shortcuts and commands.".to_owned(),
                    )
                } else {
                    let help = command_help(name, advisor_enabled);
                    let usage = help
                        .lines()
                        .next()
                        .filter(|usage| usage.starts_with('/'))
                        .unwrap_or(name)
                        .to_owned();
                    (usage, command_description(name).unwrap_or_default())
                };
                let group = COMMAND_GROUPS
                    .iter()
                    .find(|(_, names)| names.contains(&name))
                    .map(|(group, _)| *group);
                Entry {
                    name: name.to_owned(),
                    usage,
                    description,
                    group,
                }
            })
            .collect::<Vec<_>>();
        commands.sort_by_key(|entry| {
            COMMAND_GROUPS
                .iter()
                .enumerate()
                .find_map(|(group, (_, names))| {
                    names
                        .iter()
                        .position(|name| *name == entry.name)
                        .map(|position| (group, position, String::new()))
                })
                .unwrap_or((COMMAND_GROUPS.len(), 0, entry.name.clone()))
        });
        let mut custom = skills
            .skills()
            .map(|(name, description)| (format!("/{name}"), description))
            .filter(|(name, _)| !COMMANDS.contains(&name.as_str()))
            .collect::<BTreeMap<_, _>>();
        for (name, description) in mcp.prompt_command_descriptions() {
            custom.entry(format!("/{name}")).or_insert(description);
        }
        Self {
            tab: Tab::General,
            commands,
            custom: custom
                .into_iter()
                .map(|(name, description)| Entry {
                    usage: name.clone(),
                    name,
                    description,
                    group: None,
                })
                .collect(),
            filter: String::new(),
            selected: None,
            offset: 0,
            page: 1,
            general_rows: 0,
            choosable: false,
            chosen: None,
        }
    }

    pub(super) fn choosable(mut self) -> Self {
        self.choosable = true;
        self
    }

    pub(super) fn chosen(&self) -> Option<&str> {
        self.chosen.as_deref()
    }

    fn entries(&self) -> &[Entry] {
        match self.tab {
            Tab::General => &[],
            Tab::Commands => &self.commands,
            Tab::Custom => &self.custom,
        }
    }

    fn visible(&self) -> Vec<&Entry> {
        let filter = self.filter.to_lowercase();
        if filter.is_empty() {
            return self.entries().iter().collect();
        }
        let bare = filter.trim_start_matches('/');
        let mut matches = self
            .entries()
            .iter()
            .filter_map(|entry| {
                let name = entry.name.to_lowercase();
                let name = name.trim_start_matches('/');
                let rank = if name.starts_with(bare) {
                    0
                } else if name.contains(bare) {
                    1
                } else if entry.description.to_lowercase().contains(&filter) {
                    2
                } else {
                    return None;
                };
                Some((rank, entry))
            })
            .collect::<Vec<_>>();
        matches.sort_by_key(|(rank, _)| *rank);
        matches.into_iter().map(|(_, entry)| entry).collect()
    }

    pub(super) fn list_focused(&self) -> bool {
        self.selected.is_some()
    }

    pub(super) fn filter_key(&self, key: KeyEvent) -> Option<Action> {
        if self.tab == Tab::General || self.entries().is_empty() {
            return None;
        }
        match key.code {
            KeyCode::Char(character)
                if key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
                    && !character.is_control() =>
            {
                Some(Action::HelpFilter(Some(character)))
            }
            KeyCode::Backspace if key.modifiers.is_empty() && !self.filter.is_empty() => {
                Some(Action::HelpFilter(None))
            }
            KeyCode::Esc if key.modifiers.is_empty() && !self.filter.is_empty() => {
                Some(Action::HelpFilterClear)
            }
            _ => None,
        }
    }

    pub(super) fn focus_key(&self, key: KeyEvent) -> Option<Action> {
        if !key.modifiers.is_empty() || self.visible().is_empty() {
            return None;
        }
        match (self.selected, key.code) {
            (None, KeyCode::Down) => Some(Action::HelpSelect(SelectKey::First)),
            (Some(0), KeyCode::Up) => Some(Action::HelpSelect(SelectKey::Cancel)),
            _ => None,
        }
    }

    pub(super) fn apply(&mut self, action: &Action) -> bool {
        match *action {
            Action::HelpTab(direction) => {
                self.tab = self.tab.switch(direction);
                self.filter.clear();
                self.selected = None;
                self.offset = 0;
            }
            Action::HelpFilter(character) => {
                match character {
                    Some(character) => self.filter.push(character),
                    None => {
                        self.filter.pop();
                    }
                }
                self.selected =
                    (!self.filter.is_empty() && !self.visible().is_empty()).then_some(0);
                self.offset = 0;
            }
            Action::HelpFilterClear => {
                self.filter.clear();
                self.selected = None;
                self.offset = 0;
            }
            Action::HelpSelect(action) => self.select(action),
            Action::Move(delta) if self.tab == Tab::General => {
                self.offset = self.offset.saturating_add_signed(delta);
            }
            Action::Page(delta) if self.tab == Tab::General => {
                self.offset = self
                    .offset
                    .saturating_add_signed(delta * self.page as isize);
            }
            Action::Start if self.tab == Tab::General => self.offset = 0,
            Action::End if self.tab == Tab::General => self.offset = self.general_rows,
            Action::Move(delta) => {
                if let Some(last) = self.visible().len().checked_sub(1) {
                    self.selected = Some(
                        self.selected
                            .unwrap_or(0)
                            .saturating_add_signed(delta)
                            .min(last),
                    );
                }
            }
            Action::Page(delta) => self.select(if delta < 0 {
                SelectKey::PageUp
            } else {
                SelectKey::PageDown
            }),
            Action::Start => self.select(SelectKey::First),
            Action::End => self.select(SelectKey::Last),
            _ => return false,
        }
        true
    }

    fn select(&mut self, action: SelectKey) {
        let visible = self.visible();
        let len = visible.len();
        if len == 0 {
            return;
        }
        let current = self.selected.unwrap_or(0);
        if matches!(action, SelectKey::Accept) {
            if self.choosable
                && let Some(entry) = self.selected.and_then(|index| visible.get(index))
            {
                self.chosen = Some(entry.name.clone());
            }
            return;
        }
        self.selected = match action {
            SelectKey::Cancel => None,
            SelectKey::Previous => current.checked_sub(1),
            SelectKey::Next => Some((current + 1).min(len - 1)),
            _ => action
                .move_selection(current, len, self.page)
                .or(self.selected),
        };
    }

    pub(super) fn draw(
        &mut self,
        out: &mut impl Write,
        width: usize,
        height: usize,
        keys: &ChatInput,
        notice: Option<&str>,
    ) -> io::Result<()> {
        let heading = format!("Session help · {}", self.tab.label());
        let tabs = Tab::ALL
            .into_iter()
            .map(|tab| {
                if self.tab == tab {
                    format!("[{}]", tab.label())
                } else {
                    tab.label().to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("  ");
        queue!(
            out,
            BeginSynchronizedUpdate,
            Hide,
            MoveTo(0, 0),
            Clear(ClearType::All)
        )?;
        label(out, &clip_with_ellipsis(&heading, width), Color::Cyan)?;
        if height > 2 && tabs.width() <= width {
            queue!(out, MoveTo(0, 1))?;
            label(out, &tabs, Color::Grey)?;
        }
        let filter_row = self.tab != Tab::General && !self.entries().is_empty() && height > 5;
        if filter_row {
            queue!(out, MoveTo(0, 2))?;
            let (text, color) = if self.filter.is_empty() {
                ("Type to filter commands".to_owned(), Color::DarkGrey)
            } else {
                (
                    format!(
                        "Filter: {} · {} of {}",
                        safe_text(&self.filter),
                        self.visible().len(),
                        self.entries().len()
                    ),
                    Color::White,
                )
            };
            label(out, &clip_with_ellipsis(&text, width), color)?;
        }
        let top = 2 + usize::from(filter_row);
        let rows = self.rows(width, height.saturating_sub(top + 2), keys);
        for (index, row) in rows.iter().enumerate() {
            queue!(out, MoveTo(0, (index + top) as u16))?;
            for (text, color) in row {
                label(out, text, *color)?;
            }
        }
        if height > 1 {
            let hint = notice.map_or_else(|| self.hint(keys), str::to_owned);
            queue!(out, MoveTo(0, (height - 1) as u16))?;
            label(out, &fit_hint(&hint, width), Color::Grey)?;
        }
        execute!(out, EndSynchronizedUpdate)
    }

    fn rows(&mut self, width: usize, available: usize, keys: &ChatInput) -> Vec<Row> {
        let plain = |rows: Vec<(String, Option<Color>)>| {
            rows.into_iter()
                .map(|(text, color)| vec![(text, color.unwrap_or(Color::White))])
                .collect::<Vec<_>>()
        };
        if self.tab == Tab::General {
            let mut rows = Vec::new();
            self.page = available.max(1);
            rows.extend(
                shortcut_table(keys, width)
                    .into_iter()
                    .map(|row| (row, None)),
            );
            rows.push((String::new(), None));
            wrap_words(
                "/help <command> shows usage for a command.",
                width,
                Some(Color::Grey),
                &mut rows,
            );
            self.general_rows = rows.len();
            self.offset = self.offset.min(rows.len().saturating_sub(available));
            return plain(rows.into_iter().skip(self.offset).take(available).collect());
        }
        let mut rows = Vec::new();
        if self.entries().is_empty() {
            wrap_words(
                "No custom commands available.",
                width,
                Some(Color::Grey),
                &mut rows,
            );
            wrap_words(
                "Add a skill under .claude/skills/ to make it available here.",
                width,
                None,
                &mut rows,
            );
            rows.truncate(available);
            return plain(rows);
        }
        let visible = self.visible();
        if visible.is_empty() {
            wrap_words(
                &format!("No commands match \"{}\".", safe_text(&self.filter)),
                width,
                None,
                &mut rows,
            );
            wrap_words(
                "Backspace edits the filter. Esc clears it.",
                width,
                Some(Color::Grey),
                &mut rows,
            );
            rows.truncate(available);
            return plain(rows);
        }
        let column = visible
            .iter()
            .map(|entry| safe_text(&entry.name).width())
            .max()
            .unwrap_or(0)
            .min(16);
        let stacked = width < column + 28;
        let grouped = self.tab == Tab::Commands && self.filter.is_empty();
        let mut lines: Vec<Row> = Vec::new();
        let mut focus = 0..0;
        let mut group = None;
        for (index, entry) in visible.iter().enumerate() {
            if grouped && (index == 0 || entry.group != group) {
                group = entry.group;
                lines.push(vec![(
                    clip_with_ellipsis(entry.group.unwrap_or("More"), width),
                    Color::Cyan,
                )]);
            }
            let focused = self.selected == Some(index);
            let start = lines.len();
            entry_rows(entry, focused, (width, column, stacked), &mut lines);
            if focused {
                focus = start..lines.len();
            }
        }
        self.page = (available / 2).max(1);
        if self.selected.is_some() {
            let header = usize::from(
                grouped
                    && focus.start > 0
                    && lines[focus.start - 1].len() == 1
                    && lines[focus.start - 1][0].1 == Color::Cyan,
            );
            if focus.start - header < self.offset {
                self.offset = focus.start - header;
            }
            if focus.end > self.offset + available {
                self.offset = focus.end.saturating_sub(available);
            }
        }
        self.offset = self.offset.min(lines.len().saturating_sub(available));
        lines
            .into_iter()
            .skip(self.offset)
            .take(available)
            .collect()
    }

    fn hint(&self, keys: &ChatInput) -> String {
        let switch = [keys.tab_hint(TabKey::Previous), keys.tab_hint(TabKey::Next)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" / ");
        let navigation = if self.tab == Tab::General {
            (self.general_rows > self.page).then(|| "↑↓ scroll".to_owned())
        } else if self.list_focused() {
            let moves = [
                keys.select_hint(SelectKey::Previous, KeyCode::Up),
                keys.select_hint(SelectKey::Next, KeyCode::Down),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" / ");
            (!moves.is_empty()).then(|| format!("{moves} navigate"))
        } else {
            (!self.visible().is_empty()).then(|| "↓ focus commands".to_owned())
        };
        let choose = (self.choosable && self.list_focused())
            .then(|| keys.select_hint(SelectKey::Accept, KeyCode::Enter))
            .flatten()
            .map(|key| format!("{key} use"));
        let dismiss = if self.filter.is_empty() {
            format!("{} closes", keys.help_dismiss_hint())
        } else {
            "Esc clears filter".to_owned()
        };
        [
            Some(dismiss),
            (!switch.is_empty()).then(|| format!("{switch} switch tabs")),
            navigation,
            choose,
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

fn shortcut_table(keys: &ChatInput, width: usize) -> Vec<String> {
    let shortcuts: Vec<_> = shortcut_groups(keys, false, true)
        .into_iter()
        .flatten()
        .collect();
    let widest = |part: fn(&Shortcut) -> &str| {
        shortcuts
            .iter()
            .map(|shortcut| part(shortcut).width())
            .max()
            .unwrap_or_default()
    };
    let entry_width = widest(|(key, _)| key) + 2 + widest(|(_, action)| action);
    let columns = if (entry_width + 2) * 2 <= width { 2 } else { 1 };
    let column_width = width / columns;
    let height = shortcuts.len().div_ceil(columns);
    let mut rows = vec![String::new(); height];
    for column in shortcuts.chunks(height.max(1)) {
        let key_width = column
            .iter()
            .map(|(key, _)| key.width())
            .max()
            .unwrap_or_default();
        for (row, (key, action)) in rows.iter_mut().zip(column) {
            let used = row.width();
            if used > 0 {
                row.push_str(&" ".repeat(column_width.saturating_sub(used)));
            }
            let padding = " ".repeat(key_width - key.width() + 2);
            row.push_str(&clip_with_ellipsis(
                &format!("{key}{padding}{action}"),
                column_width.saturating_sub(usize::from(columns > 1)),
            ));
        }
    }
    rows
}

fn entry_rows(
    entry: &Entry,
    focused: bool,
    (width, column, stacked): (usize, usize, bool),
    lines: &mut Vec<Row>,
) {
    let marker = if focused { "› " } else { "  " };
    let name_color = if focused { Color::Cyan } else { Color::White };
    let name = safe_text(&entry.name);
    let description = safe_text(&entry.description).replace(['\n', '\r', '\t'], " ");
    let column = column.max(name.width());
    let stacked = stacked || width < column + 28;
    let indent = if stacked { 4 } else { column + 4 };
    let body = width.saturating_sub(indent).max(1);
    let mut text_rows = if focused {
        crate::tui::render::paragraph(&description, body)
    } else {
        vec![description]
    };
    if focused && entry.usage != entry.name {
        text_rows.extend(crate::tui::render::paragraph(
            &format!("Usage: {}", safe_text(&entry.usage)),
            body,
        ));
    }
    if stacked {
        lines.push(vec![(
            clip_with_ellipsis(&format!("{marker}{name}"), width),
            name_color,
        )]);
        for text in text_rows {
            lines.push(vec![(
                clip_with_ellipsis(&format!("    {text}"), width),
                Color::Grey,
            )]);
        }
        return;
    }
    let mut text_rows = text_rows.into_iter();
    let first = text_rows.next().unwrap_or_default();
    lines.push(vec![
        (format!("{marker}{name:<column$}  "), name_color),
        (clip_with_ellipsis(&first, body), Color::Grey),
    ]);
    for text in text_rows {
        lines.push(vec![(
            format!("{:indent$}{}", "", clip_with_ellipsis(&text, body)),
            Color::Grey,
        )]);
    }
}
