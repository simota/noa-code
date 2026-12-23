use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use noa_code_tools::mcp::{Connector, IoFuture, ToolPolicy, Transport};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::Instant;

use crate::settings::DirectorySettings;

pub(crate) const MAX_IN_FLIGHT_REQUESTS: usize = 16;
const PERMISSION_PROMPT_DELAY: Duration = Duration::from_secs(6);

#[derive(Clone)]
pub(crate) struct Host {
    send: mpsc::UnboundedSender<Outbound>,
    slots: Arc<Semaphore>,
    approval: bool,
    elicitation: Arc<RwLock<Option<crate::sdk_hooks::ElicitationCallbacks>>>,
}

pub(crate) struct Wire {
    receive: mpsc::UnboundedReceiver<Outbound>,
    waiting: BTreeMap<String, Waiting>,
    background_approvals: Option<PathBuf>,
    permission_notifications: Option<DirectorySettings>,
}

struct Waiting {
    reply: oneshot::Sender<io::Result<Value>>,
    _approval: Option<crate::background_sessions::PendingApproval>,
    notification: Option<PermissionNotice>,
    attached_permission: bool,
}

struct PermissionNotice {
    deadline: Instant,
    prompt: PermissionPrompt,
    session_id: String,
}

pub(crate) struct PermissionPrompt {
    cwd: PathBuf,
    from_mcp_hook: bool,
    attach_comments: bool,
}

pub(crate) enum Outbound {
    Request {
        id: String,
        request: Value,
        reply: oneshot::Sender<io::Result<Value>>,
        permission: Option<PermissionPrompt>,
    },
    PermissionPrompt(String),
    Cancel(String),
    Event(Value),
    Flush(oneshot::Sender<()>),
}

pub(crate) fn channel() -> (Host, Wire) {
    let (send, receive) = mpsc::unbounded_channel();
    (
        Host {
            send,
            slots: Arc::new(Semaphore::new(MAX_IN_FLIGHT_REQUESTS)),
            approval: false,
            elicitation: Arc::default(),
        },
        Wire {
            receive,
            waiting: BTreeMap::new(),
            background_approvals: None,
            permission_notifications: None,
        },
    )
}

impl Host {
    pub(crate) fn with_approval(mut self, approval: bool) -> Self {
        self.approval = approval;
        self
    }

    pub(crate) fn configure_elicitation(&self, callbacks: crate::sdk_hooks::ElicitationCallbacks) {
        *self.elicitation.write().expect("SDK elicitation callbacks") = Some(callbacks);
    }

    pub(super) fn elicitation_callbacks(&self) -> Option<crate::sdk_hooks::ElicitationCallbacks> {
        self.elicitation
            .read()
            .expect("SDK elicitation callbacks")
            .clone()
    }

    pub(super) fn connector(
        &self,
        server: &str,
        cwd: &Path,
        policies: ToolPolicies,
        no_prefix: bool,
    ) -> Box<dyn Connector> {
        Box::new(SdkConnector {
            host: self.clone(),
            server: server.to_owned(),
            cwd: cwd.to_owned(),
            policies,
            no_prefix,
        })
    }

    pub(crate) async fn request(&self, request: Value) -> io::Result<Value> {
        self.request_inner(request, None, None).await
    }

    pub(super) async fn request_dialog(
        &self,
        request: Value,
        timeout: Option<Duration>,
    ) -> io::Result<Value> {
        self.request_inner(request, None, timeout).await
    }

    pub(crate) async fn request_permission(
        &self,
        cwd: &Path,
        request: Value,
        attach_comments: bool,
    ) -> io::Result<Value> {
        self.request_inner(
            request,
            Some(PermissionPrompt {
                cwd: cwd.to_owned(),
                from_mcp_hook: noa_code_tools::mcp::hook_request_active(),
                attach_comments,
            }),
            None,
        )
        .await
    }

    async fn request_inner(
        &self,
        request: Value,
        permission: Option<PermissionPrompt>,
        timeout: Option<Duration>,
    ) -> io::Result<Value> {
        let _slot = self.slots.acquire().await.expect("SDK host request slots");
        let id = crate::managed_sessions::random_session_id()?;
        let (reply, receive) = oneshot::channel();
        self.send
            .send(Outbound::Request {
                id: id.clone(),
                request,
                reply,
                permission,
            })
            .map_err(|_| closed())?;
        let mut cancel = CancelOnDrop {
            id: Some(id),
            send: &self.send,
        };
        let result = match timeout {
            Some(timeout) => tokio::time::timeout(timeout, receive)
                .await
                .map_err(|_| io::ErrorKind::TimedOut)?,
            None => receive.await,
        };
        cancel.id = None;
        result.map_err(|_| closed())?
    }

    pub(crate) fn event(&self, event: Value) {
        let _ = self.send.send(Outbound::Event(event));
    }

    pub(crate) async fn flush(&self) {
        let (flushed, receive) = oneshot::channel();
        if self.send.send(Outbound::Flush(flushed)).is_ok() {
            let _ = receive.await;
        }
    }
}

struct CancelOnDrop<'a> {
    id: Option<String>,
    send: &'a mpsc::UnboundedSender<Outbound>,
}

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let _ = self.send.send(Outbound::Cancel(id));
        }
    }
}

impl Wire {
    pub(crate) fn set_background_approvals(&mut self, directory: Option<PathBuf>) {
        self.background_approvals = directory;
    }

    pub fn waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    pub(crate) fn configure_permission_notifications(&mut self, directories: &DirectorySettings) {
        self.permission_notifications = Some(directories.clone());
    }

    pub async fn outbound(&mut self) -> Option<Outbound> {
        let next = self
            .waiting
            .iter()
            .filter_map(|(id, waiter)| Some((id, waiter.notification.as_ref()?.deadline)))
            .min_by_key(|&(_, deadline)| deadline);
        let Some((id, deadline)) = next else {
            return self.receive.recv().await;
        };
        tokio::select! {
            biased;
            outbound = self.receive.recv() => outbound,
            _ = tokio::time::sleep_until(deadline) => Some(Outbound::PermissionPrompt(id.clone())),
        }
    }

    pub fn flush(&mut self, writer: &mut impl Write) -> io::Result<()> {
        while let Ok(outbound) = self.receive.try_recv() {
            self.write(writer, outbound)?;
        }
        Ok(())
    }

    pub fn write(&mut self, writer: &mut impl Write, outbound: Outbound) -> io::Result<()> {
        match outbound {
            Outbound::Request {
                id,
                mut request,
                reply,
                permission,
            } if !reply.is_closed() => {
                let attached_permission = self.background_approvals.is_some()
                    && permission
                        .as_ref()
                        .is_some_and(|prompt| prompt.attach_comments);
                if attached_permission {
                    request[crate::background_sessions::ATTACHED_PERMISSION] = true.into();
                }
                let approval = self
                    .background_approvals
                    .as_deref()
                    .filter(|_| crate::background_sessions::approval_request(&request))
                    .map(|directory| {
                        crate::background_sessions::PendingApproval::publish(
                            directory, &id, &request,
                        )
                    })
                    .transpose()?;
                crate::print_output::write_line(
                    writer,
                    &json!({
                        "type":"control_request", "request_id":id, "request":request,
                    }),
                )?;
                let notification = permission.and_then(|prompt| {
                    let session_id = self
                        .permission_notifications
                        .as_ref()?
                        .current_session_id()?;
                    Some(PermissionNotice {
                        deadline: Instant::now() + PERMISSION_PROMPT_DELAY,
                        prompt,
                        session_id,
                    })
                });
                self.waiting.insert(
                    id,
                    Waiting {
                        reply,
                        _approval: approval,
                        notification,
                        attached_permission,
                    },
                );
            }
            Outbound::PermissionPrompt(id) => {
                if let Some(waiter) = self.waiting.get_mut(&id)
                    && let Some(notice) = waiter.notification.take()
                    && !waiter.reply.is_closed()
                    && let Some(directories) = &self.permission_notifications
                    && directories.current_session_id().as_ref() == Some(&notice.session_id)
                {
                    let _ = directories.notify_hook_with_origin(
                        &notice.prompt.cwd,
                        "permission_prompt",
                        "Claude needs your permission".to_owned(),
                        notice.prompt.from_mcp_hook,
                    );
                }
            }
            Outbound::Cancel(id) if self.waiting.remove(&id).is_some() => {
                crate::print_output::write_line(
                    writer,
                    &json!({
                        "type":"control_cancel_request", "request_id":id,
                    }),
                )?;
            }
            Outbound::Event(event) => crate::print_output::write_line(writer, &event)?,
            Outbound::Flush(flushed) => {
                let _ = flushed.send(());
            }
            _ => {}
        }
        Ok(())
    }

    pub fn receive(&mut self, id: &str, mut response: Value) {
        if let Some(waiter) = self.waiting.remove(id) {
            let result = match response["subtype"].as_str() {
                Some("success") => {
                    let mut response = response["response"].take();
                    if !waiter.attached_permission
                        && let Some(fields) = response.as_object_mut()
                    {
                        fields.remove(crate::background_sessions::ATTACHED_PERMISSION);
                    }
                    Ok(response)
                }
                Some("error") => Err(io::Error::other("SDK MCP host rejected the request")),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid SDK MCP control response",
                )),
            };
            let _ = waiter.reply.send(result);
        }
    }

    pub fn close(&mut self) {
        self.receive.close();
        while self.receive.try_recv().is_ok() {}
        self.waiting.clear();
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "SDK MCP host disconnected")
}

struct SdkConnector {
    host: Host,
    server: String,
    cwd: PathBuf,
    policies: ToolPolicies,
    no_prefix: bool,
}

#[derive(Clone, Default)]
pub(super) struct ToolPolicies(Arc<RwLock<BTreeMap<String, ToolPolicy>>>);

impl ToolPolicies {
    pub fn parse(config: &Value) -> Result<Self, String> {
        let mut policies = BTreeMap::new();
        if let Some(tools) = config.get("tools") {
            for tool in tools
                .as_array()
                .ok_or("SDK MCP tools must be an array of policy entries")?
            {
                let name = tool["name"]
                    .as_str()
                    .filter(|name| noa_code_tools::mcp::valid_name(name))
                    .ok_or("Invalid SDK MCP tool policy name")?;
                let policy = match tool.get("permission_policy") {
                    None | Some(Value::Null) => continue,
                    Some(value) if value == "always_allow" => continue,
                    Some(value) if value == "always_ask" => ToolPolicy::Ask,
                    Some(value) if value == "always_deny" => ToolPolicy::Deny,
                    _ => return Err("Invalid SDK MCP tool permission policy".into()),
                };
                policies
                    .entry(name.to_owned())
                    .and_modify(|previous| {
                        if matches!(policy, ToolPolicy::Deny) {
                            *previous = policy;
                        }
                    })
                    .or_insert(policy);
            }
        }
        Ok(Self(Arc::new(RwLock::new(policies))))
    }

    pub fn replace(&self, other: &Self) {
        let policies = other.0.read().expect("SDK MCP tool policies").clone();
        *self.0.write().expect("SDK MCP tool policies") = policies;
    }
}

impl Connector for SdkConnector {
    fn tools_only(&self) -> bool {
        true
    }

    fn omit_tool_prefix(&self) -> bool {
        self.no_prefix
    }

    fn cancelable_requests(&self) -> bool {
        true
    }

    fn tool_policy(&self, name: &str) -> ToolPolicy {
        self.policies
            .0
            .read()
            .expect("SDK MCP tool policies")
            .get(name)
            .copied()
            .unwrap_or(ToolPolicy::Default)
    }

    fn approve_tool<'a>(&'a self, name: &'a str, input: &'a Value) -> Option<IoFuture<'a, Value>> {
        self.host.approval.then(|| {
            Box::pin(async move {
                let mut decision = self.host.request_permission(&self.cwd, json!({
                "subtype":"can_use_tool","tool_name":name,"input":input,"permission_suggestions":[],
                }), false).await?;
                match decision["behavior"].as_str() {
                    Some("allow") => match decision.get_mut("updatedInput").map(Value::take) {
                        Some(updated) if updated.is_object() => Ok(updated),
                        None => Ok(input.clone()),
                        _ => Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "SDK MCP permission response requires object arguments",
                        )),
                    },
                    Some("deny") => Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "SDK MCP tool permission denied by the host",
                    )),
                    _ => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Invalid SDK MCP permission response",
                    )),
                }
            }) as IoFuture<'a, Value>
        })
    }

    fn open(&self) -> IoFuture<'_, Box<dyn Transport>> {
        Box::pin(async {
            Ok(Box::new(SdkTransport {
                host: self.host.clone(),
                server: self.server.clone(),
                reply: None,
            }) as Box<dyn Transport>)
        })
    }
}

struct SdkTransport {
    host: Host,
    server: String,
    reply: Option<Value>,
}

impl Transport for SdkTransport {
    fn fork(&self) -> Option<Box<dyn Transport>> {
        Some(Box::new(Self {
            host: self.host.clone(),
            server: self.server.clone(),
            reply: None,
        }))
    }

    fn send(&mut self, message: Value) -> IoFuture<'_, ()> {
        Box::pin(async move {
            let expects_response = message.get("method").is_some() && message.get("id").is_some();
            let mut reply = self
                .host
                .request(json!({
                    "subtype":"mcp_message","server_name":self.server,"message":message,
                }))
                .await?;
            if expects_response {
                self.reply = Some(
                    reply
                        .get_mut("mcp_response")
                        .map(Value::take)
                        .filter(Value::is_object)
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "Missing SDK MCP response")
                        })?,
                );
            }
            Ok(())
        })
    }

    fn receive(&mut self) -> IoFuture<'_, Value> {
        Box::pin(async move {
            self.reply.take().ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "Missing SDK MCP response")
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn permission_notice_is_sent_once_and_completed_approvals_discard_due_notices() {
        let directory = noa_code_tools::tempdir().unwrap();
        let cwd = directory.path();
        let settings = DirectorySettings::default();
        settings
            .start_session(None, Some("permission"), false, true)
            .unwrap();
        let (notice, mut notifications) = mpsc::unbounded_channel();
        settings.set_observer_callback_input(notice);

        let (_host, mut wire) = channel();
        wire.configure_permission_notifications(&settings);
        let mut output = Vec::new();
        let start = |wire: &mut Wire, output: &mut Vec<u8>, id: &str| {
            let sent = Instant::now();
            let (reply, received) = oneshot::channel();
            wire.write(
                output,
                Outbound::Request {
                    id: id.into(),
                    request: json!({"subtype":"can_use_tool","input":{"value":"private input"}}),
                    reply,
                    permission: Some(PermissionPrompt {
                        cwd: cwd.to_owned(),
                        from_mcp_hook: false,
                        attach_comments: true,
                    }),
                },
            )
            .unwrap();
            let pending = wire.waiting.get_mut(id).unwrap();
            let notice = pending.notification.as_mut().unwrap();
            assert!(notice.deadline >= sent + PERMISSION_PROMPT_DELAY);
            notice.deadline = Instant::now();
            received
        };

        let replied = start(&mut wire, &mut output, "notify");
        assert!(notifications.try_recv().is_err());
        let due = wire.outbound().await.unwrap();
        wire.write(&mut output, due).unwrap();
        assert_eq!(
            notifications.try_recv().unwrap(),
            json!({
                "session_id":"permission","transcript_path":"","cwd":cwd,
                "hook_event_name":"Notification","notification_type":"permission_prompt",
                "message":"Claude needs your permission"
            })
        );
        assert!(wire.waiting["notify"].notification.is_none());
        let answer = json!({"subtype":"success","response":{
            "behavior":"deny",
            (crate::background_sessions::ATTACHED_PERMISSION):{"comment":"An SDK-only response"},
        }});
        wire.receive("notify", answer.clone());
        assert_eq!(replied.await.unwrap().unwrap(), json!({"behavior":"deny"}));

        let replied = start(&mut wire, &mut output, "answer");
        let due = wire.outbound().await.unwrap();
        wire.receive("answer", answer);
        wire.write(&mut output, due).unwrap();
        assert_eq!(replied.await.unwrap().unwrap(), json!({"behavior":"deny"}));
        assert!(notifications.try_recv().is_err());

        let cancelled = start(&mut wire, &mut output, "cancel");
        let due = wire.outbound().await.unwrap();
        drop(cancelled);
        wire.write(&mut output, due).unwrap();
        assert!(notifications.try_recv().is_err());
        wire.write(&mut output, Outbound::Cancel("cancel".into()))
            .unwrap();
        assert!(!wire.waiting());
    }
}
