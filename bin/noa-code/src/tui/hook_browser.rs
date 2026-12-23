use std::collections::BTreeMap;
use std::io;

use crate::configured_hooks::HookDescription;
use crate::settings::DirectorySettings;

use super::{agent_view, safe_text, select_menu_item, transcript};

pub(crate) const HEADLESS: &str = "/hooks isn't available in this environment.";

pub(crate) fn command(input: &str) -> bool {
    super::split_command(input).0 == "/hooks"
}

pub(crate) fn open(settings: &DirectorySettings, rich: bool) -> io::Result<()> {
    let disabled = settings.disabled_hook_count().map(|count| {
        let noun = if count == 1 { "hook" } else { "hooks" };
        format!("Hooks disabled by settings · {count} configured {noun} off")
    });
    let mut events: BTreeMap<_, Vec<_>> = DirectorySettings::hook_events()
        .map(|event| (event.to_owned(), Vec::new()))
        .collect();
    for hook in settings.hook_catalog() {
        events.entry(hook.event.clone()).or_default().push(hook);
    }
    if !rich && !super::screen_reader::enabled() {
        let mut hooks = events.values().flatten().peekable();
        if let Some(disabled) = &disabled {
            println!("{disabled}");
        } else if hooks.peek().is_none() {
            println!("No hooks configured for this session.");
        }
        for hook in hooks {
            println!("{}\n", safe_text(&hook.details()));
        }
        return Ok(());
    }
    let hooks: Vec<_> = events.values().flatten().collect();
    if let Some(disabled) = &disabled
        && hooks.is_empty()
    {
        return select_menu_item(disabled, &[("Close", false)], false).map(|_| ());
    }
    let mut labels: Vec<_> = hooks.iter().map(|hook| hook_label(hook, true)).collect();
    labels.push("All events".into());
    let title = if let Some(disabled) = &disabled {
        format!("Hook configuration\n{disabled}\nEnter opens · Esc closes")
    } else if hooks.is_empty() {
        "Hook configuration\nNo hooks configured for this session. Add them under \"hooks\" in .claude/settings.json.\nEnter opens · Esc closes".into()
    } else {
        "Hook configuration\nEnter opens · Esc closes".into()
    };
    let options: Vec<_> = labels.iter().map(|label| (label.as_str(), false)).collect();
    while let Some((index, _)) = select_menu_item(&title, &options, false)? {
        if let Some(hook) = hooks.get(index) {
            show_details(hook)?;
        } else {
            browse_all_events(&events)?;
        }
    }
    Ok(())
}

fn browse_all_events(events: &BTreeMap<String, Vec<HookDescription>>) -> io::Result<()> {
    let entries: Vec<_> = events.iter().collect();
    let labels: Vec<_> = entries
        .iter()
        .map(|(event, hooks)| format!("{event} · {}", hooks.len()))
        .collect();
    let options: Vec<_> = labels.iter().map(|label| (label.as_str(), false)).collect();
    while let Some((index, _)) =
        select_menu_item("Hook events\nEnter opens · Esc goes back", &options, false)?
    {
        let (event, hooks) = entries[index];
        browse_event(event, hooks)?;
    }
    Ok(())
}

fn browse_event(event: &str, hooks: &[HookDescription]) -> io::Result<()> {
    if hooks.is_empty() {
        return select_menu_item(event, &[("No hooks configured", false)], false).map(|_| ());
    }
    let labels: Vec<_> = hooks.iter().map(|hook| hook_label(hook, false)).collect();
    let options: Vec<_> = labels.iter().map(|label| (label.as_str(), false)).collect();
    let title = format!("{event}\nEnter shows details · Esc goes back");
    while let Some((index, _)) = select_menu_item(&title, &options, false)? {
        show_details(&hooks[index])?;
    }
    Ok(())
}

fn hook_label(hook: &HookDescription, include_event: bool) -> String {
    let matcher = if hook.matcher.is_empty() {
        "(any)"
    } else {
        &hook.matcher
    };
    let details = format!("{} · {} · {matcher}", hook.source, hook.kind());
    if include_event {
        format!("{} · {details}", hook.event)
    } else {
        details
    }
}

fn show_details(hook: &HookDescription) -> io::Result<()> {
    if super::screen_reader::enabled() {
        return select_menu_item(&safe_text(&hook.details()), &[("Back", false)], false)
            .map(|_| ());
    }
    let (width, _) = agent_view::dimensions();
    let width = usize::from(width.saturating_sub(4)).max(1);
    let mut rows = Vec::new();
    transcript::wrap(&safe_text(&hook.details()), width, None, &mut rows);
    let details: Vec<_> = rows.iter().map(|(row, _)| (row.as_str(), false)).collect();
    select_menu_item("Hook details\n↑↓ scroll · Esc goes back", &details, false).map(|_| ())
}
