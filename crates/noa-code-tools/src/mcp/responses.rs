use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::sync::{mpsc, watch};

use super::{IoFuture, Transport};

pub(super) const FIRST_PARALLEL_ID: u64 = 1 << 40;

type Sender = mpsc::Sender<Value>;
type StreamError = (io::ErrorKind, String);

#[derive(Clone, Default)]
pub struct ResponseRouter(Arc<Routes>);

#[derive(Default)]
struct Routes {
    pending: Mutex<BTreeMap<u64, Sender>>,
    latest_id: AtomicU64,
    failure: watch::Sender<Option<StreamError>>,
}

impl ResponseRouter {
    pub fn lane(&self) -> ResponseLane {
        let (send, receive) = mpsc::channel(super::PENDING_SERVER_REQUEST_LIMIT);
        ResponseLane {
            router: self.clone(),
            send,
            receive,
            failure: self.0.failure.subscribe(),
        }
    }

    pub fn route(&self, message: Value) -> io::Result<Option<Value>> {
        let mut pending = self.0.pending.lock().expect("MCP response routes");
        if message.get("method").is_none()
            && let Some(id) = message["id"].as_u64()
        {
            if let Some(lane) = pending.remove(&id) {
                return deliver(&lane, message).map(|()| None);
            }
            if (FIRST_PARALLEL_ID..=self.0.latest_id.load(Ordering::Relaxed)).contains(&id) {
                return Ok(None);
            }
        }
        match pending.first_key_value() {
            Some((_, lane)) => deliver(lane, message).map(|()| None),
            None => Ok(Some(message)),
        }
    }

    pub fn close(&self, error: &io::Error) {
        self.0.failure.send_if_modified(|failure| {
            if failure.is_some() {
                return false;
            }
            *failure = Some((error.kind(), error.to_string()));
            true
        });
    }
}

fn deliver(lane: &Sender, message: Value) -> io::Result<()> {
    match lane.try_send(message) {
        Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => Ok(()),
        Err(mpsc::error::TrySendError::Full(_)) => {
            Err(io::Error::other("MCP parallel response queue is full"))
        }
    }
}

pub struct ResponseLane {
    router: ResponseRouter,
    send: Sender,
    receive: mpsc::Receiver<Value>,
    failure: watch::Receiver<Option<StreamError>>,
}

impl ResponseLane {
    pub fn register(&self, request: &Value) {
        if request["method"].is_string()
            && let Some(id) = request["id"].as_u64()
        {
            let routes = &self.router.0;
            routes.latest_id.fetch_max(id, Ordering::Relaxed);
            routes
                .pending
                .lock()
                .expect("MCP response routes")
                .insert(id, self.send.clone());
        }
    }

    pub async fn receive(&mut self) -> io::Result<Value> {
        tokio::select! {
            biased;
            value = self.receive.recv() => Ok(value.expect("MCP response lane sender")),
            failure = self.failure.wait_for(Option::is_some) => {
                let failure = failure.expect("MCP response router");
                let (kind, message) = failure.as_ref().expect("MCP response stream failure");
                Err(io::Error::new(*kind, message.clone()))
            }
        }
    }
}

impl Drop for ResponseLane {
    fn drop(&mut self) {
        self.router
            .0
            .pending
            .lock()
            .expect("MCP response routes")
            .retain(|_, lane| !lane.same_channel(&self.send));
    }
}

pub struct RoutedTransport<F> {
    lane: ResponseLane,
    send: F,
}

impl<F: Fn(Value) -> IoFuture<'static, ()>> RoutedTransport<F> {
    pub fn new(router: &ResponseRouter, send: F) -> Self {
        Self {
            lane: router.lane(),
            send,
        }
    }
}

impl<F> Transport for RoutedTransport<F>
where
    F: Fn(Value) -> IoFuture<'static, ()> + Send,
{
    fn send(&mut self, message: Value) -> IoFuture<'_, ()> {
        self.lane.register(&message);
        (self.send)(message)
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        Box::pin(self.lane.receive())
    }

    fn can_receive_while_responding(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn a_late_reply_to_a_dropped_lane_cannot_reach_another_call() {
        let router = ResponseRouter::default();
        let cancelled = router.lane();
        let mut active = router.lane();
        let cancelled_id = FIRST_PARALLEL_ID;
        let active_id = FIRST_PARALLEL_ID + 1;
        cancelled.register(&json!({"id":cancelled_id,"method":"tools/call"}));
        active.register(&json!({"id":active_id,"method":"tools/call"}));
        drop(cancelled);
        assert!(
            router
                .route(json!({"id":cancelled_id,"result":"late"}))
                .unwrap()
                .is_none()
        );
        let reply = json!({"id":active_id,"result":"active"});
        assert!(router.route(reply.clone()).unwrap().is_none());
        assert_eq!(active.receive().await.unwrap(), reply);
        let serial = json!({"id":3,"result":"serial"});
        assert_eq!(router.route(serial.clone()).unwrap(), Some(serial));
    }
}
