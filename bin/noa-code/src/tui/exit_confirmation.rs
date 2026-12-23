use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

const WINDOW: Duration = Duration::from_millis(800);

pub(super) enum Decision {
    Pass,
    Pending,
    Exit,
}

#[derive(Clone, Copy, PartialEq)]
enum ExitKey {
    ControlC,
    ControlD,
}

#[derive(Default)]
pub(super) struct ExitConfirmation(Option<(Instant, ExitKey)>);

impl ExitConfirmation {
    pub(super) fn reset(&mut self) {
        self.0 = None;
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.0.map(|(deadline, _)| deadline)
    }

    pub(super) fn hint(&self) -> Option<&'static str> {
        self.0.map(|(_, key)| match key {
            ExitKey::ControlC => "Press Ctrl+C again to exit",
            ExitKey::ControlD => "Press Ctrl+D again to exit",
        })
    }

    pub(super) fn expire(&mut self, now: Instant) -> bool {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.0 = None;
            return true;
        }
        false
    }

    pub(super) fn input(&mut self, event: &Event, empty: bool, now: Instant) -> Decision {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release && empty && control_d(*key) => {
                self.press(*key, ExitKey::ControlD, now)
            }
            Event::Key(key) if key.kind != KeyEventKind::Release && !control_c(*key) => {
                self.reset();
                Decision::Pass
            }
            Event::Paste(_) => {
                self.reset();
                Decision::Pass
            }
            _ => Decision::Pass,
        }
    }

    pub(super) fn control_c(&mut self, key: KeyEvent, empty: bool, now: Instant) -> Decision {
        if key.kind == KeyEventKind::Release || !control_c(key) {
            return Decision::Pass;
        }
        let decision = self.press(key, ExitKey::ControlC, now);
        if empty { decision } else { Decision::Pass }
    }

    fn press(&mut self, key: KeyEvent, exit: ExitKey, now: Instant) -> Decision {
        if key.kind == KeyEventKind::Press {
            if self
                .0
                .take()
                .is_some_and(|(deadline, armed)| armed == exit && now < deadline)
            {
                return Decision::Exit;
            }
            self.0 = Some((now + WINDOW, exit));
        }
        Decision::Pending
    }
}

fn control_c(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL
}

pub(super) fn control_d(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('d') && key.modifiers == KeyModifiers::CONTROL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_second_press_inside_the_window_confirms_exit() {
        let mut confirmation = ExitConfirmation::default();
        let start = Instant::now();
        let control_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        let press = Event::Key(control_d);
        let repeat = Event::Key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..control_d
        });
        assert!(matches!(
            confirmation.input(&press, true, start),
            Decision::Pending
        ));
        assert!(matches!(
            confirmation.input(&repeat, true, start + Duration::from_millis(300)),
            Decision::Pending
        ));
        assert!(matches!(
            confirmation.input(&press, true, start + WINDOW),
            Decision::Pending
        ));
        assert!(matches!(
            confirmation.input(&press, true, start + WINDOW + Duration::from_millis(799)),
            Decision::Exit
        ));
    }

    #[test]
    fn control_c_clears_a_draft_before_a_second_press_exits() {
        let mut confirmation = ExitConfirmation::default();
        let start = Instant::now();
        let press = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
        assert!(matches!(
            confirmation.control_c(press('c'), false, start),
            Decision::Pass
        ));
        assert_eq!(confirmation.hint(), Some("Press Ctrl+C again to exit"));
        assert!(matches!(
            confirmation.input(&Event::Key(press('d')), true, start),
            Decision::Pending
        ));
        assert_eq!(confirmation.hint(), Some("Press Ctrl+D again to exit"));
        assert!(matches!(
            confirmation.control_c(press('c'), true, start),
            Decision::Pending
        ));
        assert!(matches!(
            confirmation.control_c(press('c'), true, start + WINDOW),
            Decision::Pending
        ));
        assert!(matches!(
            confirmation.control_c(press('c'), true, start + WINDOW),
            Decision::Exit
        ));
    }
}
