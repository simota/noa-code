use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use crate::tui;

#[derive(Clone)]
pub(super) struct Display {
    rich: bool,
    live: Option<tui::transcript::LiveShell>,
    pub(super) response_line: tui::ResponseLine,
    line_open: Arc<Mutex<bool>>,
}

impl Display {
    pub(super) fn new(rich: bool, live: Option<tui::transcript::LiveShell>) -> Self {
        Self {
            rich,
            live,
            response_line: tui::ResponseLine::default(),
            line_open: Arc::new(Mutex::new(false)),
        }
    }

    pub(super) fn write(&self, chunk: &str) -> io::Result<()> {
        if let Some(live) = &self.live {
            live.append(chunk);
            return Ok(());
        }
        let mut line_open = self.line_open.lock().expect("shell display");
        let mut out = io::stdout().lock();
        let safe = tui::safe_text(chunk);
        if self.rich {
            self.response_line.append(&mut out, &safe)?;
        } else {
            write!(out, "{safe}")?;
        }
        if !safe.is_empty() {
            *line_open = !safe.ends_with('\n');
        }
        out.flush()
    }

    pub(super) fn finish(&self) -> io::Result<()> {
        if self.rich {
            self.response_line.finish();
        } else if *self.line_open.lock().expect("shell display") {
            writeln!(io::stdout())?;
        }
        Ok(())
    }

    pub(super) fn partial_output(&self) -> String {
        let mut output = self
            .live
            .as_ref()
            .map_or_else(String::new, tui::transcript::LiveShell::output);
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output
    }
}
