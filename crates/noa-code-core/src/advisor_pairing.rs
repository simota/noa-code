use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct AdvisorPairing(Arc<Mutex<(u64, bool)>>);

impl AdvisorPairing {
    pub fn state(&self) -> (u64, bool) {
        *self.0.lock().expect("advisor pairing")
    }

    pub fn rejected(&self) -> bool {
        self.state().1
    }

    pub fn restore_rejection(&self) {
        self.0.lock().expect("advisor pairing").1 = true;
    }

    pub fn reset(&self) {
        let mut state = self.0.lock().expect("advisor pairing");
        *state = (state.0.wrapping_add(1), false);
    }

    pub fn reject(&self, generation: u64) {
        let mut state = self.0.lock().expect("advisor pairing");
        if state.0 == generation {
            state.1 = true;
        }
    }
}
