use super::dialog::read_terminal_line;
use super::input_mode::InputMode;
use super::plugin_list::{DisabledPluginGroup, PluginTabControls, read_plugin_list};
use super::session_picker::{MatchPullRequest, SessionPickerControls};
use super::text::{clip_with_ellipsis, safe_text, wrap_hint};
use super::{copy, mouse, screen_reader, theme};
use crate::settings::WheelPreferences;
use crossterm::cursor::{Hide, RestorePosition, SavePosition};
use crossterm::terminal::EnterAlternateScreen;
use crossterm::{execute, queue};
pub(super) use event_loop::read_menu_on;
use std::io::{self, IsTerminal, Write};
use unicode_width::UnicodeWidthStr;

mod event_loop;

pub(crate) fn select_menu_item(
    title: &str,
    options: &[(&str, bool)],
    numbered: bool,
) -> io::Result<Option<(usize, String)>> {
    select_menu_item_at(title, options, numbered, 0)
}

pub(crate) fn select_menu_item_at(
    title: &str,
    options: &[(&str, bool)],
    numbered: bool,
    selected: usize,
) -> io::Result<Option<(usize, String)>> {
    select_menu_item_in(
        (title, None),
        options,
        numbered,
        selected,
        MenuBindings::Select,
    )
}

pub(crate) fn select_menu_item_with_details(
    title: &str,
    details: Option<&str>,
    options: &[(&str, bool)],
    selected: usize,
) -> io::Result<Option<(usize, String)>> {
    select_menu_item_in(
        (title, details),
        options,
        false,
        selected,
        MenuBindings::Select,
    )
}

pub(crate) fn select_settings_item(
    title: &str,
    options: &[(&str, bool)],
) -> io::Result<Option<(usize, String)>> {
    select_menu_item_in((title, None), options, false, 0, MenuBindings::Settings)
}

pub(crate) fn select_searchable_menu_item(
    title: &str,
    items: &[(&str, Option<&str>)],
    selected: usize,
    query: &mut String,
    rich: bool,
) -> io::Result<Option<usize>> {
    read_plugin_list((title, None), items, selected, Some(query), None, rich)
}

pub(super) struct MenuSearch<'a> {
    pub(super) keys: Vec<String>,
    pub(super) query: &'a mut String,
}

impl MenuSearch<'_> {
    pub(super) fn matches(&self, disabled: Option<DisabledPluginGroup>) -> Vec<usize> {
        let query = self.query.to_lowercase();
        let terms = query.split_whitespace();
        let empty = terms.clone().next().is_none();
        let end = disabled
            .filter(|group| empty && !group.expanded)
            .map_or(self.keys.len(), |group| group.header + 1);
        self.keys[..end]
            .iter()
            .enumerate()
            .filter(|(index, key)| {
                (empty || disabled.is_none_or(|group| *index != group.header))
                    && terms.clone().all(|word| key.contains(word))
            })
            .map(|(index, _)| index)
            .collect()
    }
}

pub(super) fn select_menu_item_in(
    heading: (&str, Option<&str>),
    options: &[(&str, bool)],
    numbered: bool,
    selected: usize,
    shortcuts: MenuBindings,
) -> io::Result<Option<(usize, String)>> {
    Ok(
        read_menu(heading, options, numbered, selected, false, shortcuts)?.map(
            |action| match action {
                MenuAction::Select(index, text) => (index, text),
                MenuAction::Stop(_) => unreachable!("no team actions in a selection menu"),
            },
        ),
    )
}

pub(super) fn select_theme(
    title: &str,
    choices: &[theme::Choice],
    selected: usize,
) -> io::Result<Option<theme::Action>> {
    let options: Vec<_> = choices
        .iter()
        .map(|choice| (choice.label.as_str(), false))
        .collect();
    let hint = choices
        .iter()
        .any(|choice| choice.editable)
        .then_some("Ctrl+E edits the highlighted custom theme.");
    let mut edit = None;
    let choice = select_menu_item_in(
        (title, hint),
        &options,
        false,
        selected,
        MenuBindings::Theme {
            choices,
            edit: &mut edit,
        },
    )?;
    Ok(edit
        .map(theme::Action::Edit)
        .or_else(|| choice.map(|(index, _)| theme::Action::Select(index))))
}

pub(super) enum MenuBindings<'a> {
    Select,
    Confirmation,
    Settings,
    Theme {
        choices: &'a [theme::Choice],
        edit: &'a mut Option<usize>,
    },
    Plugin {
        search: Option<MenuSearch<'a>>,
        controls: Option<&'a mut PluginTabControls>,
    },
    Sessions {
        search: MenuSearch<'a>,
        controls: &'a mut SessionPickerControls,
        match_pull_request: &'a mut MatchPullRequest<'a>,
    },
}

pub(super) enum MenuAction {
    Select(usize, String),
    Stop(usize),
}

pub(super) fn read_menu(
    heading: (&str, Option<&str>),
    options: &[(&str, bool)],
    numbered: bool,
    selected: usize,
    can_stop_teammate: bool,
    shortcuts: MenuBindings,
) -> io::Result<Option<MenuAction>> {
    if screen_reader::enabled() {
        eprintln!("{}", safe_text(heading.0));
        if let Some(details) = heading.1 {
            eprintln!("{}", safe_text(details));
        }
        let labels: Vec<_> = options
            .iter()
            .map(|(label, _)| label.replace(MENU_DETAIL, " · "))
            .collect();
        screen_reader::print_menu_entries(labels.iter().map(String::as_str), None);
        let shortcut = can_stop_teammate.then_some(screen_reader::MenuShortcut::Stop);
        let Some((index, stop)) = screen_reader::numbered_choice(options.len(), shortcut)? else {
            return Ok(None);
        };
        if stop {
            return Ok(Some(MenuAction::Stop(index)));
        }
        let mut focus = String::new();
        if options[index].1 {
            eprint!("Optional summary instructions (Enter skips, Escape cancels): ");
            io::stderr().flush()?;
            if read_terminal_line(&io::stdin(), &mut focus)? == 0 {
                return Ok(None);
            }
            focus.truncate(focus.trim_end_matches(['\r', '\n']).len());
        }
        return Ok(Some(MenuAction::Select(index, focus)));
    }
    let _mode = InputMode::enter()?;
    let _screen = copy::Screen;
    let mut mouse = {
        let mut out = io::stdout().lock();
        execute!(out, EnterAlternateScreen, Hide)?;
        if io::stdout().is_terminal() {
            mouse::Capture::start(&mut out, false, &WheelPreferences::default())?
        } else {
            None
        }
    };
    read_menu_on(
        (|| io::stdout().lock(), mouse.as_mut()),
        heading,
        options,
        numbered,
        selected,
        can_stop_teammate,
        shortcuts,
    )
}

pub(crate) const MENU_DETAIL: char = '\t';

pub(super) fn menu_row(label: &str, width: usize, selected: bool) -> String {
    let mut parts = label.split(MENU_DETAIL);
    let primary = parts.next().unwrap_or_default();
    let mut details: Vec<_> = parts.filter(|part| !part.is_empty()).collect();
    let reserved = primary.width().min((width * 2 / 5).max(12));
    let joined = |details: &[&str]| details.join(" · ");
    while !details.is_empty() && reserved + 2 + joined(&details).width() > width {
        details.pop();
    }
    if details.is_empty() {
        return selected_text(&clip_with_ellipsis(primary, width), selected);
    }
    let detail = joined(&details);
    let room = width - detail.width() - 2;
    let primary = clip_with_ellipsis(primary, room);
    let gap = " ".repeat(room - primary.width() + 2);
    let row = if selected {
        format!("{primary}{gap}{detail}")
    } else {
        format!("{primary}{gap}\x1b[2m{detail}\x1b[22m")
    };
    selected_text(&row, selected)
}

pub(super) fn value_column(labels: &[(&str, bool)], width: usize) -> Option<usize> {
    labels
        .iter()
        .filter_map(|(label, _)| label.split_once("  "))
        .map(|(name, _)| name.width() + 2)
        .max()
        .filter(|column| column * 3 <= width * 2)
}

pub(super) fn align_value(label: String, column: Option<usize>, width: usize) -> String {
    let Some((name, value)) = label.split_once("  ") else {
        return label;
    };
    if let Some(column) = column {
        let room = width.saturating_sub(name.width() + value.width());
        let padding = column.saturating_sub(name.width()).min(room).max(2);
        return format!("{name}{}{value}", " ".repeat(padding));
    }
    if value.width() * 2 <= width {
        return format!("{name}{MENU_DETAIL}{value}");
    }
    label
}

#[test]
fn settings_values_share_a_column_unless_it_would_crowd_them_out() {
    let options = [
        ("Model  opus", false),
        ("Auto-compact  On", false),
        ("Mode  locked by your organization", false),
        ("Close", false),
    ];
    let aligned = |width| {
        let column = value_column(&options, width);
        options.map(|(label, _)| align_value(label.to_owned(), column, width))
    };
    assert_eq!(
        aligned(33),
        [
            "Model         opus",
            "Auto-compact  On",
            "Mode  locked by your organization",
            "Close"
        ]
    );
    assert_eq!(
        aligned(20),
        [
            "Model\topus",
            "Auto-compact\tOn",
            "Mode  locked by your organization",
            "Close"
        ]
    );
}

pub(crate) fn selected_text(text: &str, selected: bool) -> String {
    if selected {
        format!("\x1b[7m{text}\x1b[27m")
    } else {
        text.to_owned()
    }
}

pub(super) fn menu_title_lines(title: &str, width: usize, rows: usize) -> Vec<String> {
    let wrapped = title
        .split('\n')
        .flat_map(|line| wrap_hint(line, width))
        .collect::<Vec<_>>();
    if wrapped.len() <= rows.max(title.split('\n').count()) {
        return wrapped;
    }
    title
        .split('\n')
        .map(|line| clip_with_ellipsis(line, width))
        .collect()
}

pub(super) fn park_menu_cursor(out: &mut impl Write, accessible: bool) -> io::Result<()> {
    if accessible {
        queue!(out, SavePosition)?;
    }
    Ok(())
}

pub(super) fn show_parked_cursor(out: &mut impl Write, accessible: bool) -> io::Result<()> {
    if accessible {
        queue!(out, RestorePosition, crossterm::cursor::Show)?;
    }
    Ok(())
}

#[test]
fn menu_rows_right_align_details_and_drop_the_least_important_first() {
    let label = "inspect the workspace layout\tinterrupted\t2h ago\t3 tasks";
    let wide = menu_row(label, 60, false);
    assert_eq!(
        crate::tui::text::strip_terminal_escapes(&wide),
        format!(
            "inspect the workspace layout{}interrupted · 2h ago · 3 tasks",
            " ".repeat(60 - 28 - 30)
        )
    );
    assert!(wide.contains("\x1b[2minterrupted"));
    let narrow = crate::tui::text::strip_terminal_escapes(&menu_row(label, 38, false));
    assert_eq!(narrow.width(), 38);
    assert!(narrow.ends_with("  interrupted · 2h ago"), "{narrow}");
    assert!(narrow.starts_with("inspect the ") && narrow.contains('…'));
    let tiny = crate::tui::text::strip_terminal_escapes(&menu_row(label, 20, false));
    assert!(tiny.width() <= 20 && !tiny.contains("ago"), "{tiny}");
    assert_eq!(menu_row("plain", 20, true), "\x1b[7mplain\x1b[27m");
}
