use super::*;

static ACTIVE_INTERRUPT: Mutex<Option<Interrupt>> = Mutex::new(None);

pub struct TurnInterrupt {
    listener: Option<tokio::task::JoinHandle<()>>,
    token: Interrupt,
}

impl TurnInterrupt {
    pub fn start() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        let mut signals = signal(SignalKind::interrupt())?;
        let mut turn = Self::protocol();
        turn.listener = Some(tokio::spawn({
            let token = turn.token.clone();
            async move {
                if signals.recv().await.is_some() {
                    token.request();
                }
            }
        }));
        Ok(turn)
    }

    pub fn protocol() -> Self {
        let token = Interrupt::default();
        *ACTIVE_INTERRUPT.lock().expect("interrupt lock") = Some(token.clone());
        Self {
            listener: None,
            token,
        }
    }

    pub fn token(&self) -> &Interrupt {
        &self.token
    }
}

impl Drop for TurnInterrupt {
    fn drop(&mut self) {
        if let Some(listener) = &self.listener {
            listener.abort();
        }
        *ACTIVE_INTERRUPT.lock().expect("interrupt lock") = None;
    }
}

pub fn active_interrupt() -> Option<Interrupt> {
    ACTIVE_INTERRUPT.lock().expect("interrupt lock").clone()
}
