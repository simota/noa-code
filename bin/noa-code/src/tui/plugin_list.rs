use super::dialog::read_terminal_line;
use super::input_mode::prompt_output;
use super::menu::{MenuBindings, MenuSearch, select_menu_item_in};
use super::screen_reader;
use super::text::{safe_text, strip_terminal_escapes};
use std::io::{self, IsTerminal, Write};

#[derive(Clone, Copy)]
pub(crate) enum TabDirection {
    Next,
    Previous,
}

pub(crate) enum PluginShortcut {
    SwitchTab(TabDirection, Option<usize>),
    Toggle(usize),
    Favorite(usize),
}

#[derive(Clone, Copy)]
pub(crate) struct DisabledPluginGroup {
    pub(crate) header: usize,
    pub(crate) expanded: bool,
}

#[derive(Default)]
pub(crate) struct PluginTabControls {
    pub(crate) can_toggle: bool,
    pub(crate) can_favorite: bool,
    pub(crate) shortcut: Option<PluginShortcut>,
    pub(crate) disabled: Option<DisabledPluginGroup>,
    pub(super) rows_focused: bool,
}

pub(crate) fn select_plugin_tab(
    heading: (&str, Option<&str>),
    items: &[(&str, Option<&str>)],
    selected: usize,
    query: Option<&mut String>,
    controls: &mut PluginTabControls,
    rich: bool,
) -> io::Result<Option<usize>> {
    read_plugin_list(heading, items, selected, query, Some(controls), rich)
}

pub(super) fn read_plugin_list(
    heading: (&str, Option<&str>),
    items: &[(&str, Option<&str>)],
    selected: usize,
    query: Option<&mut String>,
    mut controls: Option<&mut PluginTabControls>,
    rich: bool,
) -> io::Result<Option<usize>> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return Err(io::Error::other(
            "The plugin menu requires an interactive terminal.",
        ));
    }
    let mut search = query.map(|query| MenuSearch {
        keys: items
            .iter()
            .map(|(label, description)| {
                strip_terminal_escapes(&format!("{label}\n{}", description.unwrap_or_default()))
                    .to_lowercase()
            })
            .collect(),
        query,
    });
    let reader = screen_reader::enabled();
    if rich && !reader {
        let options: Vec<_> = items.iter().map(|(label, _)| (*label, false)).collect();
        return select_menu_item_in(
            heading,
            &options,
            false,
            selected,
            MenuBindings::Plugin { search, controls },
        )
        .map(|choice| choice.map(|(index, _)| index));
    }
    let mut out = prompt_output(reader);
    writeln!(out, "{}", safe_text(heading.0))?;
    if let Some(details) = heading.1 {
        writeln!(out, "{}", safe_text(details))?;
    }
    if controls.is_some() {
        writeln!(out, "Enter /next or /prev to switch panels.")?;
    }
    if controls
        .as_ref()
        .is_some_and(|controls| controls.can_toggle)
        && !items.is_empty()
    {
        writeln!(out, "Enter /toggle NUMBER to enable or disable a plugin.")?;
    }
    if controls
        .as_ref()
        .is_some_and(|controls| controls.can_favorite)
        && !items.is_empty()
    {
        writeln!(out, "Enter /favorite NUMBER to add or remove a favorite.")?;
    }
    if search.is_some() && !items.is_empty() {
        writeln!(
            out,
            "Type to filter by name or description. Enter / to clear the filter."
        )?;
    }
    loop {
        let disabled = controls.as_ref().and_then(|controls| controls.disabled);
        let matches = search.as_ref().map_or_else(
            || (0..items.len()).collect(),
            |search| search.matches(disabled),
        );
        if let Some(search) = &search
            && !search.query.is_empty()
        {
            writeln!(out, "Filter: {}", safe_text(search.query))?;
        }
        if matches.is_empty() && !items.is_empty() {
            writeln!(out, "No matching plugins.")?;
        }
        for (row, &index) in matches.iter().enumerate() {
            writeln!(out, "  {}. {}", row + 1, safe_text(items[index].0))?;
        }
        out.flush()?;
        eprint!("Choose a menu number (Enter cancels): ");
        io::stderr().flush()?;
        let mut reply = String::new();
        if read_terminal_line(&stdin, &mut reply)? == 0 || reply.trim().is_empty() {
            return Ok(None);
        }
        let reply = reply.trim();
        if let Some(controls) = controls.as_deref_mut() {
            let direction = match reply {
                "/next" => Some(TabDirection::Next),
                "/prev" => Some(TabDirection::Previous),
                _ => None,
            };
            if let Some(direction) = direction {
                controls.shortcut = Some(PluginShortcut::SwitchTab(direction, None));
                return Ok(None);
            }
            let action = match reply.split_once(' ') {
                Some(("/toggle", number)) if controls.can_toggle => Some((
                    PluginShortcut::Toggle as fn(usize) -> PluginShortcut,
                    number,
                )),
                Some(("/favorite", number)) if controls.can_favorite => Some((
                    PluginShortcut::Favorite as fn(usize) -> PluginShortcut,
                    number,
                )),
                _ => None,
            };
            if let Some((action, number)) = action {
                if let Ok(number) = number.trim().parse::<usize>()
                    && let Some(&index) = number.checked_sub(1).and_then(|row| matches.get(row))
                    && disabled.is_none_or(|group| index != group.header)
                {
                    controls.shortcut = Some(action(index));
                    return Ok(None);
                }
                writeln!(out, "No plugin at that number.")?;
                continue;
            }
        }
        if let Ok(number) = reply.parse::<usize>() {
            if let Some(&index) = number.checked_sub(1).and_then(|row| matches.get(row)) {
                return Ok(Some(index));
            }
            writeln!(out, "No plugin at that number.")?;
            continue;
        }
        if let Some(search) = &mut search {
            *search.query = reply.strip_prefix('/').unwrap_or(reply).to_owned();
        }
    }
}
