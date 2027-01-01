use super::{
    MenuAction, MenuBindings, align_value, menu_row, menu_title_lines, park_menu_cursor,
    show_parked_cursor, value_column,
};
use crate::background_sessions::links::PullRequestFilter;
use crate::tui::plugin_list::{PluginShortcut, TabDirection};
use crate::tui::session_picker::SessionPickerAction;
use crate::tui::text::{clip_with_ellipsis, safe_text};
use crate::tui::{
    agent_view, keybindings, mouse, scrollbar, terminal_events as event, terminal_options,
    transcript,
};
use crossterm::cursor::MoveTo;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::queue;
use crossterm::terminal::{Clear, ClearType};
use std::io::{self, Write};

pub(in crate::tui) fn read_menu_on<W: Write>(
    (output, mut mouse): (impl Fn() -> W, Option<&mut mouse::Capture>),
    (title, details): (&str, Option<&str>),
    options: &[(&str, bool)],
    numbered: bool,
    mut selected: usize,
    can_stop: bool,
    shortcuts: MenuBindings,
) -> io::Result<Option<MenuAction>> {
    use keybindings::{ChatInput, ChatKey, SelectKey};

    let mut focus = String::new();
    let mut chat = ChatInput::default();
    let mut notice = None;
    let mut scroll = scrollbar::Scroll::default();
    let mut detail_offset = 0usize;
    let settings_menu = matches!(shortcuts, MenuBindings::Settings);
    let confirmation = matches!(shortcuts, MenuBindings::Confirmation);
    let mut match_pull_request = None;
    let (themes, mut edit_theme, mut search, mut controls, mut sessions) = match shortcuts {
        MenuBindings::Theme { choices, edit } => (Some(choices), Some(edit), None, None, None),
        MenuBindings::Plugin { search, controls } => (None, None, search, controls, None),
        MenuBindings::Sessions {
            search,
            controls,
            match_pull_request: find,
        } => {
            match_pull_request = Some(find);
            (None, None, Some(search), None, Some(controls))
        }
        _ => (None, None, None, None, None),
    };
    let disabled = controls.as_ref().and_then(|controls| controls.disabled);
    let mut pull_request_matches = None::<(String, Vec<usize>)>;
    let mut initial_selection = Some(selected);
    loop {
        let mut search = search.as_mut();
        let filtering = search.is_some();
        let matches = if let (Some(search), Some(find)) = (&search, &mut match_pull_request)
            && let Ok(filter @ PullRequestFilter::Url(_)) = PullRequestFilter::parse(search.query)
        {
            if pull_request_matches
                .as_ref()
                .is_none_or(|(query, _)| query != search.query)
            {
                let matches = find(&filter)?;
                pull_request_matches = Some((search.query.clone(), matches));
            }
            pull_request_matches
                .as_ref()
                .map(|(_, matches)| matches.clone())
        } else {
            search.as_ref().map(|search| search.matches(disabled))
        };
        if let Some(index) = initial_selection.take()
            && let Some(indices) = &matches
        {
            selected = indices
                .iter()
                .position(|&item| item == index)
                .unwrap_or_default();
        }
        let count = matches.as_ref().map_or(options.len(), Vec::len);
        let original = |index| matches.as_ref().map_or(index, |indices| indices[index]);
        let instance = |index| options[original(index)];
        selected = selected.min(count.saturating_sub(1));
        notice = chat.refresh_notice().or(notice);
        let mut title = if settings_menu {
            settings_title(&chat, title)
        } else {
            title.to_owned()
        };
        if let Some(notice) = &notice {
            title.push('\n');
            title.push_str(&safe_text(notice));
        }
        let (columns, height) = agent_view::dimensions();
        let width = usize::from(columns.saturating_sub(2));
        let can_edit = count != 0 && instance(selected).1;
        let height = usize::from(height);
        let title_lines = menu_title_lines(&title, width, height.saturating_sub(count.min(2) + 1));
        let theme_preview = themes.and_then(|themes| themes.get(selected));
        let show_preview = theme_preview.is_some() && height > title_lines.len() + 2;
        let mut detail_lines = Vec::new();
        if let Some(details) = details {
            transcript::wrap_words(details, width, None, &mut detail_lines);
        }
        let detail_page = height
            .saturating_sub(title_lines.len() + count + usize::from(can_edit) + 2)
            .max(1);
        let detail_limit = detail_lines.len().saturating_sub(detail_page);
        detail_offset = detail_offset.min(detail_limit);
        let detail_count = detail_lines.len().min(detail_page);
        let detail_hint = (detail_limit > 0).then(|| {
            detail_hint(
                &chat,
                (detail_offset + 1, detail_offset + detail_count),
                detail_lines.len(),
            )
        });
        let top = title_lines.len()
            + detail_count
            + usize::from(show_preview)
            + usize::from(detail_hint.is_some())
            + usize::from(filtering);
        let slots = height
            .saturating_sub(1 + top + usize::from(can_edit && !filtering))
            .max(1);
        let area = scrollbar::Area::new(
            top,
            columns,
            slots,
            count,
            mouse
                .as_ref()
                .is_some_and(|capture| capture.clicks_enabled()),
        );
        scroll.reveal(selected, area);
        let label_width = width.saturating_sub(usize::from(area.has_bar()));
        let values_at = settings_menu
            .then(|| value_column(options, label_width))
            .flatten();
        let accessible = terminal_options::options().accessibility;
        {
            let mut out = crate::tui::frame::begin()?;
            queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
            if let Some(mouse) = &mut mouse {
                mouse.set_hover(&mut out, area.has_bar())?;
            }
            for (index, line) in title_lines.iter().enumerate() {
                if index != 0 {
                    write!(out, "\r\n")?;
                }
                if index == 0 {
                    write!(out, "\x1b[1m{line}\x1b[22m")?;
                } else {
                    write!(out, "{line}")?;
                }
            }
            for (line, _) in detail_lines.iter().skip(detail_offset).take(detail_count) {
                write!(out, "\r\n{line}")?;
            }
            if let Some(hint) = detail_hint {
                write!(out, "\r\n{}", clip_with_ellipsis(&hint, width))?;
            }
            if let Some(search) = &search {
                let field = if search.query.is_empty() && sessions.is_some() {
                    "Type to filter or paste a PR URL".to_owned()
                } else if search.query.is_empty() {
                    "Type to filter by name or description".to_owned()
                } else {
                    format!("Filter: {}", safe_text(search.query))
                };
                write!(out, "\r\n{}", clip_with_ellipsis(&field, width))?;
            }
            if count == 0 && sessions.is_some() {
                write!(out, "\r\nNo matching sessions.")?;
            } else if count == 0 && filtering && !options.is_empty() {
                write!(out, "\r\nNo matching plugins.")?;
            }
            if show_preview && let Some(preview) = theme_preview {
                write!(out, "\r\n")?;
                preview.preview(&mut out, width)?;
            }
            if area.has_jumps() {
                write!(out, "\r\n")?;
            }
            for index in scroll.rows(area) {
                let mark = if selected == index { ">" } else { " " };
                let item = safe_text(instance(index).0);
                let item = if settings_menu {
                    align_value(item, values_at, label_width)
                } else {
                    item
                };
                let label = if numbered {
                    format!("{}. {item}", index + 1)
                } else {
                    item
                };
                write!(out, "\r\n{mark} ")?;
                if index == selected {
                    park_menu_cursor(&mut out, accessible)?;
                }
                if index == selected
                    && let Some(preview) = theme_preview
                {
                    preview.render(&mut out, &label, label_width)?;
                } else {
                    write!(out, "{}", menu_row(&label, label_width, index == selected))?;
                }
            }
            if area.has_jumps() {
                write!(out, "\r\n")?;
            }
            if can_edit {
                let value = if focus.is_empty() {
                    "Type optional summary instructions"
                } else {
                    &focus
                };
                write!(
                    out,
                    "\r\n  {}",
                    clip_with_ellipsis(&safe_text(value), width)
                )?;
            }
            scroll.paint(&mut out, area)?;
            show_parked_cursor(&mut out, accessible && count > 0)?;
            crate::tui::frame::present(out, output())?;
        }
        let key = match scroll.read(area, mouse.as_deref(), event::read, None)? {
            scrollbar::Input::Redraw => {
                selected = scroll.nearest(selected, area);
                continue;
            }
            scrollbar::Input::Choose(index) => {
                if !instance(index).1 {
                    return Ok(Some(MenuAction::Select(original(index), String::new())));
                }
                chat.chord.cancel();
                selected = index;
                continue;
            }
            scrollbar::Input::Event(Event::Key(key)) if key.kind != KeyEventKind::Release => key,
            scrollbar::Input::Event(Event::Paste(text)) if can_edit || filtering => {
                chat.chord.cancel();
                if let Some(controls) = controls.as_deref_mut() {
                    controls.rows_focused = false;
                }
                let mut replace_query = false;
                if let Some(controls) = sessions.as_deref_mut() {
                    controls.searching = true;
                    replace_query = matches!(
                        PullRequestFilter::parse(&text),
                        Ok(PullRequestFilter::Url(_))
                    );
                }
                let field = if let Some(search) = search {
                    selected = 0;
                    &mut *search.query
                } else {
                    &mut focus
                };
                if replace_query {
                    field.clear();
                }
                field.extend(
                    text.chars()
                        .map(|ch| if ch.is_control() { ' ' } else { ch }),
                );
                continue;
            }
            _ => continue,
        };
        if matches!(key.code, KeyCode::Char('c' | 'd'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Ok(None);
        }
        if let Some(controls) = sessions.as_deref_mut() {
            controls.shortcut = match (key.code, key.modifiers) {
                (KeyCode::Char('a'), KeyModifiers::CONTROL) => {
                    Some(SessionPickerAction::ToggleProjects)
                }
                (KeyCode::Char('w'), KeyModifiers::CONTROL) if controls.has_worktrees => {
                    Some(SessionPickerAction::ToggleWorktrees)
                }
                (KeyCode::Char('b'), KeyModifiers::CONTROL) if controls.has_branch => {
                    Some(SessionPickerAction::ToggleBranch)
                }
                (KeyCode::Char('r'), KeyModifiers::CONTROL) if count != 0 => {
                    Some(SessionPickerAction::Rename(original(selected)))
                }
                (KeyCode::Char('v'), KeyModifiers::CONTROL) if count != 0 => {
                    Some(SessionPickerAction::Preview(original(selected)))
                }
                (KeyCode::Char(' '), KeyModifiers::NONE) if count != 0 && !controls.searching => {
                    Some(SessionPickerAction::Preview(original(selected)))
                }
                (KeyCode::Char('/'), KeyModifiers::NONE) if !controls.searching => {
                    controls.searching = true;
                    continue;
                }
                (KeyCode::Char('j'), KeyModifiers::NONE) if !controls.searching && count != 0 => {
                    selected = (selected + 1).min(count - 1);
                    continue;
                }
                (KeyCode::Char('k'), KeyModifiers::NONE) if !controls.searching && count != 0 => {
                    selected = selected.saturating_sub(1);
                    continue;
                }
                (KeyCode::Esc, _)
                    if controls.searching
                        || search
                            .as_ref()
                            .is_some_and(|search| !search.query.is_empty()) =>
                {
                    controls.searching = false;
                    search
                        .as_mut()
                        .expect("session picker search")
                        .query
                        .clear();
                    selected = 0;
                    continue;
                }
                _ => None,
            };
            if controls.shortcut.is_some() {
                return Ok(None);
            }
        }
        if theme_preview.is_some_and(|choice| choice.editable)
            && key.code == KeyCode::Char('e')
            && key.modifiers == KeyModifiers::CONTROL
            && let Some(edit) = edit_theme.as_deref_mut()
        {
            *edit = Some(selected);
            return Ok(None);
        }
        if let Some(controls) = controls.as_deref_mut() {
            let direction = match (key.code, key.modifiers) {
                (KeyCode::Tab, KeyModifiers::NONE) => Some(TabDirection::Next),
                (KeyCode::BackTab, _) | (KeyCode::Tab, KeyModifiers::SHIFT) => {
                    Some(TabDirection::Previous)
                }
                _ => None,
            };
            if let Some(direction) = direction {
                let selected = (count != 0).then(|| original(selected));
                controls.shortcut = Some(PluginShortcut::SwitchTab(direction, selected));
                return Ok(None);
            }
            if controls.can_favorite
                && controls.rows_focused
                && count != 0
                && key.code == KeyCode::Char('f')
                && key.modifiers.is_empty()
            {
                let index = original(selected);
                if disabled.is_some_and(|group| index == group.header) {
                    continue;
                }
                controls.shortcut = Some(PluginShortcut::Favorite(index));
                return Ok(None);
            }
            if controls.can_toggle
                && count != 0
                && key.code == KeyCode::Char(' ')
                && key.modifiers.is_empty()
                && (controls.rows_focused
                    || search.as_ref().is_none_or(|search| search.query.is_empty()))
            {
                controls.shortcut = Some(PluginShortcut::Toggle(original(selected)));
                return Ok(None);
            }
        }
        let context = menu_key_context(settings_menu, confirmation, can_edit, filtering);
        let (binding, changed) = chat.accept_in(key, context);
        notice = changed.or(notice);
        let Some(binding) = confirmation_as_selection(binding) else {
            continue;
        };
        match binding {
            ChatKey::Waiting | ChatKey::Canceled => continue,
            ChatKey::Select(SelectKey::PageUp) if detail_limit > 0 => {
                detail_offset = detail_offset.saturating_sub(detail_page);
            }
            ChatKey::Select(SelectKey::PageDown) if detail_limit > 0 => {
                detail_offset = (detail_offset + detail_page).min(detail_limit);
            }
            ChatKey::Select(SelectKey::Cancel) => return Ok(None),
            ChatKey::Select(SelectKey::Accept) if count != 0 => {
                return Ok(Some(MenuAction::Select(
                    original(selected),
                    if can_edit { focus } else { String::new() },
                )));
            }
            ChatKey::Select(action) => {
                if count != 0
                    && let Some(index) = action.move_selection(selected, count, area.page())
                {
                    selected = index;
                    if let Some(controls) = controls.as_deref_mut() {
                        controls.rows_focused = true;
                    }
                    if let Some(controls) = sessions.as_deref_mut() {
                        controls.searching = false;
                    }
                }
                continue;
            }
            _ => (),
        }
        let field = if let Some(search) = &mut search {
            Some(&mut *search.query)
        } else {
            can_edit.then_some(&mut focus)
        };
        match key.code {
            KeyCode::Char('x') if can_stop && selected != 0 && key.modifiers.is_empty() => {
                return Ok(Some(MenuAction::Stop(selected)));
            }
            KeyCode::Backspace => {
                let Some(field) = field else {
                    continue;
                };
                if field.pop().is_some() && filtering {
                    selected = 0;
                }
                if let Some(controls) = controls.as_deref_mut() {
                    controls.rows_focused = false;
                }
            }
            KeyCode::Char(ch)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                ) =>
            {
                if numbered
                    && field.as_ref().is_none_or(|field| field.is_empty())
                    && let Some(index) = ch
                        .to_digit(10)
                        .and_then(|value| value.checked_sub(1))
                        .map(|value| value as usize)
                    && index < options.len()
                {
                    return Ok(Some(MenuAction::Select(index, String::new())));
                }
                if let Some(field) = field
                    && !ch.is_control()
                {
                    field.push(ch);
                    if let Some(controls) = sessions.as_deref_mut() {
                        controls.searching = true;
                    }
                    if filtering {
                        selected = 0;
                        if let Some(controls) = controls.as_deref_mut() {
                            controls.rows_focused = false;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn settings_title(chat: &keybindings::ChatInput, title: &str) -> String {
    use keybindings::SelectKey;

    let mut header = title.to_owned();
    if let Some(key) = chat.settings_hint(SelectKey::Accept, KeyCode::Enter) {
        header.push_str(&format!(" · {key} selects"));
    }
    if let Some(key) = chat.settings_hint(SelectKey::Cancel, KeyCode::Esc) {
        header.push_str(&format!(" · {key} closes"));
    }
    header
}

fn detail_hint(
    chat: &keybindings::ChatInput,
    (first, last): (usize, usize),
    total: usize,
) -> String {
    use keybindings::SelectKey;

    let keys = [
        chat.select_hint(SelectKey::PageUp, KeyCode::PageUp),
        chat.select_hint(SelectKey::PageDown, KeyCode::PageDown),
    ];
    let keys = keys.into_iter().flatten().collect::<Vec<_>>().join("/");
    format!("{keys} read details · {first}–{last} of {total}")
}

fn menu_key_context(
    settings_menu: bool,
    confirmation: bool,
    can_edit: bool,
    filtering: bool,
) -> keybindings::KeyContext {
    use keybindings::KeyContext;

    if settings_menu {
        KeyContext::Settings
    } else if confirmation {
        KeyContext::Confirmation {
            text_field: can_edit,
        }
    } else {
        KeyContext::Select {
            text_field: can_edit || filtering,
        }
    }
}

fn confirmation_as_selection(binding: keybindings::ChatKey) -> Option<keybindings::ChatKey> {
    use keybindings::{ChatKey, ConfirmKey, SelectKey};

    Some(match binding {
        ChatKey::Confirm(ConfirmKey::Yes) => ChatKey::Select(SelectKey::Accept),
        ChatKey::Confirm(ConfirmKey::No) => ChatKey::Select(SelectKey::Cancel),
        ChatKey::Confirm(ConfirmKey::Previous) => ChatKey::Select(SelectKey::Previous),
        ChatKey::Confirm(ConfirmKey::Next) => ChatKey::Select(SelectKey::Next),
        ChatKey::Confirm(_) => return None,
        other => other,
    })
}
