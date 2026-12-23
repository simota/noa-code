use std::sync::Arc;

#[derive(Default)]
pub(crate) struct FallbackSession {
    id: String,
    state: Arc<tokio::sync::Mutex<Fallback>>,
}

impl FallbackSession {
    pub(crate) fn state(&mut self, id: &str) -> Arc<tokio::sync::Mutex<Fallback>> {
        if self.id != id {
            *self = Self {
                id: id.to_owned(),
                ..Self::default()
            };
        }
        self.state.clone()
    }
}

#[derive(Default)]
pub(crate) struct Fallback {
    consecutive: u8,
    total: u8,
    pub(crate) paused: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockLimit {
    Consecutive,
    Total,
}

impl Fallback {
    pub(crate) fn allow(&mut self) {
        self.consecutive = 0;
        self.paused = false;
    }

    pub(crate) fn deny(&mut self) -> Option<BlockLimit> {
        self.consecutive += 1;
        self.total += 1;
        let total = self.total == 20;
        if total {
            self.total = 0;
        }
        let limit = if self.consecutive == 3 {
            Some(BlockLimit::Consecutive)
        } else if total {
            Some(BlockLimit::Total)
        } else {
            None
        };
        self.paused = limit.is_some();
        limit
    }
}
