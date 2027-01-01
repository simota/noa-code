use super::text::safe_text;
use crate::sessions;
use crossterm::style::Color;
use std::io;

const SESSION_COLORS: [(&str, Color); 8] = [
    ("red", Color::Red),
    ("blue", Color::Blue),
    ("green", Color::Green),
    ("yellow", Color::Yellow),
    ("purple", Color::DarkMagenta),
    ("orange", Color::AnsiValue(208)),
    ("pink", Color::Magenta),
    ("cyan", Color::Cyan),
];

pub(super) fn session_color(state: &sessions::ConversationState) -> Option<Color> {
    let name = state.journal.context().color.as_deref()?;
    SESSION_COLORS
        .iter()
        .find_map(|(color, paint)| (*color == name).then_some(*paint))
}

pub(crate) fn choose_color(argument: &str) -> io::Result<Result<Option<&'static str>, String>> {
    let argument = argument.to_ascii_lowercase();
    Ok(match argument.as_str() {
        "" => {
            let id = crate::managed_sessions::random_session_id()?;
            let digit = usize::from_str_radix(&id[..1], 16).expect("hex session ID");
            Ok(Some(SESSION_COLORS[digit % SESSION_COLORS.len()].0))
        }
        "default" | "reset" => Ok(None),
        name => SESSION_COLORS
            .iter()
            .find(|(color, _)| *color == name)
            .map(|(color, _)| Some(*color))
            .ok_or_else(|| {
                format!(
                    "\"{}\" isn't an available color. Options: {}, default",
                    safe_text(argument.as_str()),
                    SESSION_COLORS.map(|(color, _)| color).join(", ")
                )
            }),
    })
}

pub(crate) fn color_report(color: Option<&str>) -> String {
    color.map_or_else(
        || "Session color reset to default".into(),
        |name| format!("Session color set to: {name}"),
    )
}

pub(crate) fn apply_color(
    journal: &mut noa_code_agent::SessionJournal,
    argument: &str,
) -> io::Result<String> {
    match choose_color(argument)? {
        Ok(color) => {
            journal.set_color(color)?;
            Ok(color_report(color))
        }
        Err(notice) => Ok(notice),
    }
}
