use std::io;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::{
    IoFuture, ListSubscription, ResponseRouter, ServerNotifications, SubscriptionMessage,
    transient_disconnect,
};

pub struct IncomingMessages {
    messages: mpsc::Receiver<io::Result<Value>>,
    task: JoinHandle<()>,
    pub(super) subscription: Arc<std::sync::Mutex<Option<ListSubscription>>>,
    responses: ResponseRouter,
}

impl IncomingMessages {
    pub fn spawn<S: Send + 'static>(
        mut stream: S,
        read: for<'a> fn(&'a mut S) -> IoFuture<'a, Value>,
        notifications: ServerNotifications,
        reply_to_roots: impl Fn(Value) -> IoFuture<'static, ()> + Send + 'static,
    ) -> Self {
        let (send, messages) = mpsc::channel(1);
        let subscription = Arc::new(std::sync::Mutex::new(None::<ListSubscription>));
        let lists = subscription.clone();
        let responses = ResponseRouter::default();
        let routes = responses.clone();
        let task = tokio::spawn(async move {
            loop {
                let mut message = read(&mut stream).await;
                if let Ok(value) = &message
                    && let Some(reply) = notifications.roots_reply(value)
                {
                    match reply_to_roots(reply).await {
                        Ok(()) => continue,
                        Err(error) => message = Err(error),
                    }
                }
                if let Ok(value) = &message
                    && lists
                        .lock()
                        .expect("MCP list subscription")
                        .as_mut()
                        .is_some_and(|lists| lists.route(value) != SubscriptionMessage::Unrelated)
                {
                    continue;
                }
                if let Ok(value) = &message
                    && value["jsonrpc"] == "2.0"
                    && value["method"].is_string()
                    && value.get("id").is_none()
                {
                    notifications.receive(value).await;
                    continue;
                }
                let message = match message {
                    Ok(value) => match routes.route(value) {
                        Ok(None) => continue,
                        Ok(Some(value)) => Ok(value),
                        Err(error) => Err(error),
                    },
                    Err(error) => Err(error),
                };
                if let Err(error) = &message {
                    routes.close(error);
                }
                let failed = message.is_err();
                if message.as_ref().is_err_and(transient_disconnect) {
                    notifications.disconnected();
                }
                if send.send(message).await.is_err() || failed {
                    break;
                }
            }
        });
        Self {
            messages,
            task,
            subscription,
            responses,
        }
    }

    pub fn responses(&self) -> &ResponseRouter {
        &self.responses
    }

    pub async fn receive(&mut self) -> io::Result<Value> {
        self.messages.recv().await.unwrap_or_else(|| {
            Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "MCP message stream closed",
            ))
        })
    }
}

impl Drop for IncomingMessages {
    fn drop(&mut self) {
        self.responses.close(&io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "MCP message stream closed",
        ));
        self.task.abort();
    }
}
