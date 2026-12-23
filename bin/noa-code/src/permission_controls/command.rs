use std::borrow::Cow;
use std::io;
use std::path::Path;

use noa_code_tools::{ClaudePermissionMode, ContextFiles};

use super::Controls;
use super::mode::display_mode_change;
use crate::settings::{DirectorySettings, WheelPreferences};
use crate::tui;

pub enum Command<'a> {
    Permissions(&'a str),
    Plan(&'a str),
    Sandbox(&'a str),
}

impl<'a> Command<'a> {
    pub fn parse(text: &'a str) -> Option<Self> {
        match tui::split_command(text) {
            ("/permissions" | "/allowed-tools", argument) => Some(Self::Permissions(argument)),
            ("/plan", argument) => Some(Self::Plan(argument)),
            ("/sandbox", argument) => Some(Self::Sandbox(argument)),
            _ => None,
        }
    }

    pub fn run(
        self,
        controls: &Controls,
        cwd: &Path,
        workspace: (&ContextFiles, &DirectorySettings),
        rich: bool,
        wheel: &WheelPreferences,
    ) -> io::Result<Option<Cow<'a, str>>> {
        match self {
            Self::Permissions(argument) => Ok(controls
                .dialog(cwd, workspace, argument, rich, wheel)?
                .map(Cow::Owned)),
            Self::Plan(argument) => {
                let result = controls.set(ClaudePermissionMode::Plan);
                display_mode_change(result);
                Ok((result.is_ok() && !argument.is_empty()).then_some(Cow::Borrowed(argument)))
            }
            Self::Sandbox(argument) => {
                controls.sandbox_dialog(cwd, argument, rich, wheel)?;
                Ok(None)
            }
        }
    }
}

pub fn headless_notice(text: &str) -> Option<&'static str> {
    match tui::split_command(text).0 {
        "/permissions" => Some("/permissions isn't available in this environment."),
        "/allowed-tools" => Some("/allowed-tools isn't available in this environment."),
        "/plan" => Some("/plan isn't available in this environment."),
        "/sandbox" => Some("/sandbox isn't available in this environment."),
        _ => None,
    }
}
