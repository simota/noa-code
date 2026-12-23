use super::input_mode::InputMode;
use super::menu::{MenuBindings, select_menu_item_in};
use super::text::{label_in_color, safe_text};
use super::{copy, keybindings, terminal_events as event, theme};
use crossterm::cursor::{Hide, MoveTo};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen};
use crossterm::{execute, queue};
use noa_code_anthropic::FastModeCooldown;
use std::io::{self, Write};
use std::time::Instant;

pub(crate) fn select_thinking(enabled: bool) -> io::Result<Option<bool>> {
    let menu = select_menu_item_in(
        ("Thinking mode · Enter confirms · Esc cancels", None),
        &[("On", false), ("Off", false)],
        true,
        usize::from(!enabled),
        MenuBindings::Confirmation,
    )?;
    Ok(menu.map(|(selected, _)| selected == 0))
}

pub(crate) fn select_fast_mode(
    mut enabled: bool,
    cooldown: &FastModeCooldown,
) -> io::Result<Option<bool>> {
    use keybindings::{ChatInput, ChatKey, ConfirmKey, KeyContext};

    let _mode = InputMode::enter()?;
    let _screen = copy::Screen;
    let mut chat = ChatInput::default();
    execute!(io::stdout(), EnterAlternateScreen, Hide)?;
    loop {
        let notice = chat.refresh_notice();
        let mut out = super::frame::begin()?;
        queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
        let status = if enabled { "ON" } else { "OFF" };
        let paused_until = enabled.then(|| cooldown.until()).flatten();
        let heading = format!("Fast mode {status}");
        if let Some(color) = theme::custom_color(theme::Token::FastMode)
            .filter(|_| enabled && paused_until.is_none())
        {
            label_in_color(&mut out, &heading, color)?;
        } else {
            write!(out, "{heading}")?;
        }
        write!(out, "\r\nFast requests cost twice the standard rate.\r\n")?;
        if paused_until.is_some() {
            write!(out, "Using standard speed until the rate limit resets.\r\n")?;
        }
        let toggle = chat
            .confirm_hint(ConfirmKey::Toggle, KeyCode::Char(' '))
            .or_else(|| chat.confirm_hint(ConfirmKey::NextField, KeyCode::Tab));
        let confirm = chat.confirm_hint(ConfirmKey::Yes, KeyCode::Enter);
        let cancel = chat.confirm_hint(ConfirmKey::No, KeyCode::Esc);
        let hints = [(toggle, "toggle"), (confirm, "confirm"), (cancel, "cancel")]
            .into_iter()
            .filter_map(|(key, action)| key.map(|key| format!("{key} {action}")))
            .collect::<Vec<_>>()
            .join(" · ");
        if let Some(notice) = notice {
            write!(out, "{}\r\n", safe_text(&notice))?;
        }
        write!(out, "{hints}")?;
        super::frame::present(out, io::stdout().lock())?;
        if let Some(until) = paused_until
            && !event::poll(until.saturating_duration_since(Instant::now()))?
        {
            continue;
        }
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            if matches!(key.code, KeyCode::Char('c' | 'd'))
                && key.modifiers.contains(KeyModifiers::CONTROL)
            {
                return Ok(None);
            }
            let (binding, _) = chat.accept_in(key, KeyContext::Confirmation { text_field: false });
            match binding {
                ChatKey::Confirm(ConfirmKey::Toggle | ConfirmKey::NextField) => enabled = !enabled,
                ChatKey::Confirm(ConfirmKey::Yes) => return Ok(Some(enabled)),
                ChatKey::Confirm(ConfirmKey::No) => return Ok(None),
                _ => {}
            }
        }
    }
}

pub(crate) fn thinking_result(enabled: bool) -> &'static str {
    if enabled {
        "Thinking on"
    } else {
        "Thinking off"
    }
}
