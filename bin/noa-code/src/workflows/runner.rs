use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, Notify, Semaphore};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PrefixKey {
    pub model: String,
    pub effort: String,
    pub agent_type: String,
    pub tools: String,
    pub cwd: String,
}

#[derive(Default)]
pub(crate) struct PrefixSlot {
    first_response_started: bool,
    notify: Arc<Notify>,
}

pub(super) struct PrefixStagger {
    max_wait: Duration,
    slots: Mutex<BTreeMap<PrefixKey, Arc<Mutex<PrefixSlot>>>>,
}

pub(crate) enum StaggerRole {
    Leader(Arc<Mutex<PrefixSlot>>),
    Follower,
}

impl StaggerRole {
    pub(crate) async fn notify_response_started(self) {
        if let Self::Leader(slot) = self {
            let mut guard = slot.lock().await;
            if !guard.first_response_started {
                guard.first_response_started = true;
                guard.notify.notify_waiters();
            }
        }
    }
}

impl PrefixStagger {
    pub(super) fn new(max_wait: Duration) -> Self {
        Self {
            max_wait,
            slots: Mutex::new(BTreeMap::new()),
        }
    }

    pub(super) async fn acquire(&self, key: PrefixKey) -> StaggerRole {
        if self.max_wait.is_zero() {
            return StaggerRole::Follower;
        }
        let (slot, is_leader) = {
            let mut map = self.slots.lock().await;
            if let Some(existing) = map.get(&key) {
                (existing.clone(), false)
            } else {
                let created = Arc::new(Mutex::new(PrefixSlot::default()));
                map.insert(key, created.clone());
                (created, true)
            }
        };
        if is_leader {
            return StaggerRole::Leader(slot);
        }
        let notified = {
            let guard = slot.lock().await;
            if guard.first_response_started {
                return StaggerRole::Follower;
            }
            guard.notify.clone().notified_owned()
        };
        let _ = tokio::time::timeout(self.max_wait, notified).await;
        StaggerRole::Follower
    }
}

pub(crate) struct WorkflowRunner {
    slots: Arc<Semaphore>,
    stagger: Arc<PrefixStagger>,
    #[cfg(test)]
    max_concurrent: usize,
}

impl WorkflowRunner {
    pub(crate) fn new(max_concurrent: usize, prefix_stagger: Duration) -> Self {
        let cap = max_concurrent.clamp(1, 256);
        Self {
            slots: Arc::new(Semaphore::new(cap)),
            stagger: Arc::new(PrefixStagger::new(prefix_stagger)),
            #[cfg(test)]
            max_concurrent: cap,
        }
    }

    #[cfg(test)]
    pub(super) fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    pub(crate) async fn run_agent<T, F, Fut>(&self, prefix: PrefixKey, work: F) -> T
    where
        F: FnOnce(StaggerRole) -> Fut,
        Fut: Future<Output = T>,
    {
        let _permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .expect("workflow semaphore");
        let role = self.stagger.acquire(prefix).await;
        work(role).await
    }
}
