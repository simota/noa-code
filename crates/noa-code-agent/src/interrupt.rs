use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};
use std::task::Poll;

use futures_util::future::{Either, select};
use futures_util::task::AtomicWaker;

#[derive(Clone, Default)]
pub struct Interrupt(Arc<InterruptState>);

#[derive(Default)]
struct InterruptState {
    requested: AtomicBool,
    waiters: Mutex<Vec<Weak<AtomicWaker>>>,
}

impl Interrupt {
    pub fn request(&self) {
        self.0.requested.store(true, Ordering::Release);
        let waiters = std::mem::take(&mut *self.0.waiters.lock().expect("interrupt waiters"));
        for waiter in waiters.into_iter().filter_map(|waiter| waiter.upgrade()) {
            waiter.wake();
        }
    }

    pub fn requested(&self) -> bool {
        self.0.requested.load(Ordering::Acquire)
    }

    pub async fn until<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let waker = Arc::new(AtomicWaker::new());
        {
            let mut waiters = self.0.waiters.lock().expect("interrupt waiters");
            waiters.retain(|waiter| waiter.strong_count() > 0);
            waiters.push(Arc::downgrade(&waker));
        }
        let wait = poll_fn(|cx| {
            waker.register(cx.waker());
            if self.requested() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        });
        match select(pin!(wait), pin!(work)).await {
            Either::Left(_) => None,
            Either::Right((result, _)) => Some(result),
        }
    }
}
