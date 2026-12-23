use std::sync::{Arc, Mutex};

use noa_code_agent::Interrupt;

#[derive(Clone, Default)]
pub(crate) struct BackgroundKey(Arc<Mutex<Option<Interrupt>>>);

impl BackgroundKey {
    pub(crate) fn active(&self) -> bool {
        self.0.lock().expect("background shortcut").is_some()
    }

    pub(crate) fn request(&self) -> bool {
        if let Some(interrupt) = self.0.lock().expect("background shortcut").as_ref() {
            interrupt.request();
            return true;
        }
        false
    }

    pub(super) fn activate(&self) -> ActiveKey<'_> {
        let interrupt = Interrupt::default();
        *self.0.lock().expect("background shortcut") = Some(interrupt.clone());
        ActiveKey {
            key: self,
            interrupt,
        }
    }
}

pub(super) struct ActiveKey<'a> {
    key: &'a BackgroundKey,
    pub(super) interrupt: Interrupt,
}

impl Drop for ActiveKey<'_> {
    fn drop(&mut self) {
        *self.key.0.lock().expect("background shortcut") = None;
    }
}
