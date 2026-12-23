#[derive(Clone, Copy)]
pub(crate) enum Command<'a> {
    Status,
    Clear,
    Set(&'a str),
}

pub(crate) fn command(text: &str) -> Option<Command<'_>> {
    let (name, argument) = crate::tui::split_command(text);
    (name == "/goal").then_some(match argument {
        "" => Command::Status,
        "clear" | "stop" | "off" | "reset" | "none" | "cancel" => Command::Clear,
        condition => Command::Set(condition),
    })
}

pub(crate) fn starts_turn(text: &str) -> bool {
    let text = text.trim_start();
    (!text.is_empty() && !text.starts_with(['/', '!']))
        || matches!(command(text), Some(Command::Set(condition)) if validate(condition).is_ok())
}

pub(crate) fn validate(condition: &str) -> Result<&str, &'static str> {
    if condition.chars().count() > 4000 {
        Err("A goal condition can be at most 4,000 characters.")
    } else {
        Ok(condition)
    }
}
