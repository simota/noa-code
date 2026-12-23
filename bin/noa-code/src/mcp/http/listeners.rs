use std::collections::VecDeque;
use std::io::ErrorKind;
use std::time::Duration;

use noa_code_tools::mcp::{
    ListSubscription, ServerNotifications, SubscriptionMessage, respond_to_server,
    transient_disconnect,
};
use reqwest::header::HeaderValue;
use reqwest::{RequestBuilder, StatusCode};
use tokio::time::Instant;

use super::LAST_EVENT_ID;
use super::wire::{EventStream, send_reply, send_until_response};

pub(super) async fn listen_for_server_messages(
    request: RequestBuilder,
    reply: RequestBuilder,
    notifications: ServerNotifications,
    has_session: bool,
    response_timeout: Duration,
) {
    let mut cursor = None;
    let mut retry = Duration::from_secs(1);
    let mut opened = false;
    let mut reopens = NotificationReopens::default();
    loop {
        let mut next = request.try_clone().expect("bodyless MCP SSE request");
        if let Some(cursor) = &cursor {
            next = next.header(LAST_EVENT_ID, cursor);
        }
        let mut started = None;
        if let Ok(response) = send_until_response(next, response_timeout).await {
            if !response.status().is_success() {
                if opened
                    && (response.status() == StatusCode::UNAUTHORIZED
                        || (has_session && response.status() == StatusCode::NOT_FOUND))
                {
                    notifications.disconnected();
                    return;
                }
                if !response.status().is_server_error()
                    && response.status() != StatusCode::TOO_MANY_REQUESTS
                {
                    return;
                }
            } else {
                let Ok(mut stream) = EventStream::new(response) else {
                    return;
                };
                started = Some(Instant::now());
                opened = true;
                loop {
                    match stream.read_message().await {
                        Ok(value) if value["jsonrpc"] == "2.0" => {
                            if let Some(response) =
                                respond_to_server(&value, Some(&notifications)).await
                            {
                                let outgoing =
                                    reply.try_clone().expect("bodyless MCP POST request");
                                let sent = response
                                    .send_with(|message| {
                                        send_reply(outgoing.json(&message), response_timeout)
                                    })
                                    .await;
                                if sent.is_err() {
                                    break;
                                }
                            }
                        }
                        Ok(_) => return,
                        Err(error) if error.kind() == ErrorKind::InvalidData => return,
                        Err(_) => break,
                    }
                }
                if let Some(id) = stream.decoder.last_event_id() {
                    cursor = Some(id)
                        .filter(|id| !id.is_empty())
                        .and_then(|id| HeaderValue::from_str(id).ok());
                }
                if let Some(millis) = stream.decoder.retry_millis() {
                    retry = Duration::from_millis(millis.max(100));
                }
            }
        }
        let closed = Instant::now();
        let open_for = started.map_or(Duration::ZERO, |time| closed - time);
        let Some(delay) = reopens.delay(closed, open_for, retry) else {
            return;
        };
        tokio::time::sleep(delay).await;
        reopens.recent.push_back(Instant::now());
    }
}

pub(super) async fn listen_for_list_changes(
    request: RequestBuilder,
    mut subscription: ListSubscription,
    response_timeout: Duration,
) {
    let mut reopens = NotificationReopens::default();
    let mut attempt = 0_u64;
    let mut subscribed = false;
    let initial_id = subscription.request()["id"].to_string();
    loop {
        let request = request
            .try_clone()
            .expect("buffered MCP subscription request")
            .json(subscription.request());
        let mut started = None;
        match send_until_response(request, response_timeout).await {
            Ok(response) if response.status().is_success() => {
                let Ok(mut stream) = EventStream::new(response) else {
                    return;
                };
                started = Some(Instant::now());
                let ack = tokio::time::timeout(response_timeout, async {
                    loop {
                        match subscription.route(&stream.read_message().await?) {
                            SubscriptionMessage::Acknowledged => return Ok(true),
                            SubscriptionMessage::Closed => return Ok(false),
                            _ => {}
                        }
                    }
                })
                .await;
                match ack {
                    Ok(Ok(true)) => {
                        subscribed = true;
                        loop {
                            match stream.read_message().await {
                                Ok(message) => {
                                    if subscription.route(&message) == SubscriptionMessage::Closed {
                                        return;
                                    }
                                }
                                Err(error) if transient_disconnect(&error) => break,
                                Err(_) => return,
                            }
                        }
                    }
                    Ok(Err(error)) if transient_disconnect(&error) => {}
                    Err(_) => {}
                    _ => return,
                }
            }
            Ok(response) if response.status() == StatusCode::UNAUTHORIZED && subscribed => {
                subscription.disconnected();
                return;
            }
            Ok(response)
                if response.status().is_server_error()
                    || response.status() == StatusCode::TOO_MANY_REQUESTS => {}
            Err(error) if transient_disconnect(&error) => {}
            _ => return,
        }
        let closed = Instant::now();
        let open_for = started.map_or(Duration::ZERO, |started| closed - started);
        let Some(delay) = reopens.delay(closed, open_for, Duration::from_secs(1)) else {
            return;
        };
        tokio::time::sleep(delay).await;
        reopens.recent.push_back(Instant::now());
        attempt += 1;
        subscription.reopen(format!("listen-{initial_id}-{attempt}"));
    }
}

#[derive(Default)]
pub(super) struct NotificationReopens {
    quick_closes: u8,
    pub(super) recent: VecDeque<Instant>,
}

impl NotificationReopens {
    pub(super) fn delay(
        &mut self,
        closed: Instant,
        open_for: Duration,
        retry: Duration,
    ) -> Option<Duration> {
        if open_for <= Duration::from_secs(10) {
            self.quick_closes += 1;
            if self.quick_closes > 3 {
                return None;
            }
        } else {
            self.quick_closes = 0;
        }
        while self
            .recent
            .front()
            .is_some_and(|reopened| closed - *reopened >= Duration::from_secs(60 * 60))
        {
            self.recent.pop_front();
        }
        Some(if self.recent.len() >= 5 {
            retry.max(Duration::from_secs(6 * 60 * 60))
        } else {
            retry
        })
    }
}
