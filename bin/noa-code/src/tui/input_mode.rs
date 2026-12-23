use super::command_output;
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{self, EndSynchronizedUpdate};
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::path::Path;

pub(crate) struct InputMode {
    pub(super) restore: bool,
    bracketed_paste: Option<bool>,
    pub(super) keyboard: Option<bool>,
}

pub(crate) fn prompt_size() -> (u16, u16) {
    let (width, height) = terminal::size().unwrap_or((80, 24));
    (
        if width == 0 { 80 } else { width },
        if height == 0 { 24 } else { height },
    )
}

pub(super) fn prompt_output(stderr: bool) -> Box<dyn Write + Send> {
    if stderr {
        Box::new(io::stderr())
    } else {
        Box::new(io::stdout())
    }
}

impl InputMode {
    pub(super) fn enter() -> io::Result<Self> {
        Self::enter_with_output(false)
    }

    pub(super) fn enter_with_output(stderr: bool) -> io::Result<Self> {
        Self::enter_mode(Some(stderr))
    }

    pub(super) fn enter_draft(stderr: bool) -> io::Result<Self> {
        let mut mode = Self::enter_with_output(stderr)?;
        mode.enable_keyboard(stderr)?;
        Ok(mode)
    }

    pub(super) fn enable_keyboard(&mut self, stderr: bool) -> io::Result<()> {
        let output_is_terminal = if stderr {
            io::stderr().is_terminal()
        } else {
            io::stdout().is_terminal()
        };
        if output_is_terminal
            && io::stdin().is_terminal()
            && !std::env::var_os("TERM").is_some_and(|term| term == "dumb")
        {
            self.keyboard = Some(stderr);
            execute!(
                prompt_output(stderr),
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
            )?;
        }
        Ok(())
    }

    pub(super) fn disable_keyboard(&mut self) {
        if let Some(stderr) = self.keyboard.take() {
            let _ = execute!(prompt_output(stderr), PopKeyboardEnhancementFlags);
        }
    }

    pub(crate) fn enter_mode(bracketed_paste: Option<bool>) -> io::Result<Self> {
        let mode = Self {
            restore: !terminal::is_raw_mode_enabled()?,
            bracketed_paste,
            keyboard: None,
        };
        if mode.restore {
            command_output::pause()?;
            terminal::enable_raw_mode()?;
            if let Some(stderr) = mode.bracketed_paste {
                execute!(prompt_output(stderr), EnableBracketedPaste)?;
            }
        }
        Ok(mode)
    }
}

impl Drop for InputMode {
    fn drop(&mut self) {
        self.disable_keyboard();
        if self.restore {
            if let Some(stderr) = self.bracketed_paste {
                let _ = execute!(
                    prompt_output(stderr),
                    DisableBracketedPaste,
                    EndSynchronizedUpdate
                );
            }
            let _ = terminal::disable_raw_mode();
            let _ = command_output::resume();
        }
    }
}

pub(crate) fn open_in_editor(
    path: &Path,
    rich: bool,
    purpose: &str,
) -> io::Result<Option<std::process::ExitStatus>> {
    let Some(editor) = ["VISUAL", "EDITOR"].iter().find_map(|key| {
        std::env::var(key)
            .ok()
            .filter(|editor| !editor.trim().is_empty())
    }) else {
        return Ok(None);
    };
    let mut command = std::process::Command::new("sh");
    command
        .args(["-c", &format!("{editor} \"$1\""), purpose])
        .arg(path);
    if rich
        && io::stdin().is_terminal()
        && !io::stdout().is_terminal()
        && io::stderr().is_terminal()
    {
        command.stdout(io::stderr().as_fd().try_clone_to_owned()?);
    }
    let raw = rich && terminal::is_raw_mode_enabled()?;
    if raw {
        terminal::disable_raw_mode()?;
    }
    command_output::pause()?;
    let status = command.status();
    if raw {
        terminal::enable_raw_mode()?;
    }
    command_output::resume()?;
    status.map(Some)
}
