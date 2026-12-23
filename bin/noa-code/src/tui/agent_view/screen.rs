use super::*;

pub(in crate::tui) struct Screen {
    pub(super) input: InputMode,
    pub(in crate::tui) mouse: Option<mouse::Capture>,
}

impl Screen {
    pub(in crate::tui) fn enter_with_mouse(wheel: &WheelPreferences) -> io::Result<Self> {
        Self::open(Some(wheel))
    }

    pub(super) fn open(wheel: Option<&WheelPreferences>) -> io::Result<Self> {
        let mut screen = Self {
            input: InputMode::enter_with_output(true)?,
            mouse: None,
        };
        execute!(io::stderr(), EnterAlternateScreen, Hide)?;
        if let Some(wheel) = wheel {
            screen.mouse = mouse::Capture::start(&mut io::stderr(), true, wheel)?;
            io::stderr().flush()?;
        }
        screen.input.enable_keyboard(true)?;
        Ok(screen)
    }
}

pub(in crate::tui) struct Terminal {
    screen: Option<Screen>,
    wheel: Option<WheelPreferences>,
}

impl Terminal {
    pub(in crate::tui) fn enter(wheel: Option<WheelPreferences>) -> io::Result<Self> {
        Ok(Self {
            screen: Some(Screen::open(wheel.as_ref())?),
            wheel,
        })
    }

    pub(in crate::tui) fn mouse(&self) -> Option<&mouse::Capture> {
        self.screen
            .as_ref()
            .and_then(|screen| screen.mouse.as_ref())
    }

    pub(in crate::tui) fn suspend<T>(&mut self, run: impl FnOnce() -> T) -> io::Result<T> {
        self.screen = None;
        let result = run();
        self.screen = Some(Screen::open(self.wheel.as_ref())?);
        Ok(result)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.input.disable_keyboard();
        self.mouse.take();
        let _ = execute!(
            io::stderr(),
            EndSynchronizedUpdate,
            Show,
            LeaveAlternateScreen
        );
    }
}
pub(in crate::tui) fn dimensions() -> (u16, u16) {
    terminal::size()
        .ok()
        .filter(|&(columns, rows)| columns > 0 && rows > 0)
        .unwrap_or((80, 24))
}

pub(in crate::tui) fn write_row(
    output: &mut impl Write,
    row: u16,
    width: usize,
    text: &str,
    color: Color,
) -> io::Result<()> {
    queue!(output, MoveTo(0, row))?;
    let text = safe_text(text).replace(['\r', '\n', '\t'], " ");
    label(output, &clip_with_ellipsis(&text, width), color)
}
