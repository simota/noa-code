use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noa_code_core::ToolOutput;
use serde_json::Value;

use crate::{Approval, ApprovalRequest};

type Handler = Box<dyn Fn(ApprovalRequest<'_>) -> Result<bool, ToolOutput> + Send + Sync>;
pub type PermissionReply =
    Pin<Box<dyn Future<Output = Result<Option<PermissionReplacement>, String>> + Send>>;
type PermissionPrompt =
    Box<dyn Fn(ApprovalRequest<'_>, &Value, PermissionPhase) -> PermissionReply + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionPhase {
    Initial,
    AutoReview,
    ReviewRewrite,
}

pub struct PermissionReplacement {
    pub input: Value,
    pub from_hook: bool,
}

tokio::task_local! {
    static APPROVAL: Handler;
    static PERMISSION_PROMPT: Option<PermissionPrompt>;
    static PERMISSION_WAIT: Option<Arc<PermissionClock>>;
    static PERMISSION_TRACK: Option<Arc<PermissionClock>>;
}

#[derive(Default)]
struct OpenPrompts {
    total: Duration,
    open: usize,
    since: Option<Instant>,
}

#[derive(Default)]
pub struct PermissionClock {
    prompts: Mutex<OpenPrompts>,
}

impl PermissionClock {
    pub fn waited(&self) -> Duration {
        let prompts = self.prompts.lock().expect("permission clock");
        prompts.total
            + prompts
                .since
                .map_or(Duration::ZERO, |since| since.elapsed())
    }

    pub fn prompt_opened(&self) {
        let mut prompts = self.prompts.lock().expect("permission clock");
        if prompts.open == 0 {
            prompts.since = Some(Instant::now());
        }
        prompts.open += 1;
    }

    pub fn prompt_closed(&self) {
        let mut prompts = self.prompts.lock().expect("permission clock");
        prompts.open = prompts.open.saturating_sub(1);
        if prompts.open == 0
            && let Some(since) = prompts.since.take()
        {
            prompts.total = prompts.total.saturating_add(since.elapsed());
        }
    }
}

pub async fn measure_permission_wait<T>(work: impl Future<Output = T>) -> (T, Duration) {
    let clock = Arc::new(PermissionClock::default());
    let result = PERMISSION_WAIT.scope(Some(clock.clone()), work).await;
    (result, clock.waited())
}

pub async fn track_permission_wait<T>(
    clock: Arc<PermissionClock>,
    work: impl Future<Output = T>,
) -> T {
    PERMISSION_TRACK.scope(Some(clock), work).await
}

fn permission_clocks() -> Vec<Arc<PermissionClock>> {
    [&PERMISSION_WAIT, &PERMISSION_TRACK]
        .into_iter()
        .filter_map(|clock| clock.try_with(Clone::clone).ok().flatten())
        .collect()
}

pub async fn with_approval<T>(
    handler: impl Fn(ApprovalRequest<'_>) -> bool + Send + Sync + 'static,
    work: impl Future<Output = T>,
) -> T {
    with_approval_result(move |request| Ok(handler(request)), work).await
}

pub async fn with_approval_result<T>(
    handler: impl Fn(ApprovalRequest<'_>) -> Result<bool, ToolOutput> + Send + Sync + 'static,
    work: impl Future<Output = T>,
) -> T {
    APPROVAL.scope(Box::new(handler), work).await
}

pub fn request(fallback: Approval, request: ApprovalRequest<'_>) -> bool {
    request_result(fallback, request).unwrap_or(false)
}

pub fn request_result(
    fallback: Approval,
    request: ApprovalRequest<'_>,
) -> Result<bool, ToolOutput> {
    let approve = || {
        APPROVAL
            .try_with(|handler| handler(request))
            .unwrap_or_else(|_| Ok(fallback(request)))
    };
    let clocks = permission_clocks();
    if clocks.is_empty() {
        return approve();
    }
    clocks.iter().for_each(|clock| clock.prompt_opened());
    let result = PERMISSION_WAIT.sync_scope(None, || PERMISSION_TRACK.sync_scope(None, approve));
    clocks.iter().for_each(|clock| clock.prompt_closed());
    result
}

pub(crate) fn has_permission_prompt() -> bool {
    PERMISSION_PROMPT.try_with(Option::is_some).unwrap_or(false)
}

pub async fn with_permission_prompt<T>(
    prompt: impl Fn(ApprovalRequest<'_>, &Value, PermissionPhase) -> PermissionReply
    + Send
    + Sync
    + 'static,
    work: impl Future<Output = T>,
) -> T {
    PERMISSION_PROMPT.scope(Some(Box::new(prompt)), work).await
}

pub async fn without_permission_prompt<T>(work: impl Future<Output = T>) -> T {
    PERMISSION_PROMPT.scope(None, work).await
}

pub(crate) async fn request_input(
    fallback: Approval,
    approval: ApprovalRequest<'_>,
    input: &Value,
    rejection: impl FnOnce() -> String,
) -> Result<Option<PermissionReplacement>, ToolOutput> {
    request_input_at(
        fallback,
        approval,
        input,
        PermissionPhase::Initial,
        rejection,
    )
    .await
}

pub(crate) async fn request_input_at(
    fallback: Approval,
    approval: ApprovalRequest<'_>,
    input: &Value,
    phase: PermissionPhase,
    rejection: impl FnOnce() -> String,
) -> Result<Option<PermissionReplacement>, ToolOutput> {
    if let Ok(Some(reply)) = PERMISSION_PROMPT
        .try_with(|prompt| prompt.as_ref().map(|prompt| prompt(approval, input, phase)))
    {
        return await_permission_reply(reply)
            .await
            .map_err(ToolOutput::rejected);
    }
    if request_result(fallback, approval)? {
        Ok(None)
    } else {
        Err(ToolOutput::rejected(rejection()))
    }
}

pub(crate) async fn confirm_rewrite(
    approval: ApprovalRequest<'_>,
    input: &Value,
) -> Result<Option<Value>, ToolOutput> {
    let reply = PERMISSION_PROMPT.with(|prompt| {
        prompt
            .as_ref()
            .expect("permission replacement has a prompt")(
            approval,
            input,
            PermissionPhase::ReviewRewrite,
        )
    });
    Ok(await_permission_reply(reply)
        .await
        .map_err(ToolOutput::rejected)?
        .map(|replacement| replacement.input))
}

async fn await_permission_reply(
    reply: PermissionReply,
) -> Result<Option<PermissionReplacement>, String> {
    let clocks = permission_clocks();
    if clocks.is_empty() {
        return reply.await;
    }
    clocks.iter().for_each(|clock| clock.prompt_opened());
    let result = PERMISSION_WAIT
        .scope(None, PERMISSION_TRACK.scope(None, reply))
        .await;
    clocks.iter().for_each(|clock| clock.prompt_closed());
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASK: ApprovalRequest<'static> = ApprovalRequest::Tool {
        name: "fixture",
        target: "temporary file",
    };
    const WAIT: Duration = Duration::from_millis(5);

    fn approve(_: ApprovalRequest<'_>) -> bool {
        std::thread::sleep(WAIT);
        true
    }

    #[tokio::test]
    async fn timing_counts_fallback_and_nested_prompt_waits_once() {
        let ((wall, concurrent_wait), permission_wait) = measure_permission_wait(async {
            let started = Instant::now();
            assert!(request(approve, ASK));
            let ((), ((), concurrent_wait)) = tokio::join!(
                with_permission_prompt(
                    |_, _, _| Box::pin(async {
                        tokio::time::sleep(WAIT).await;
                        assert!(request(approve, ASK));
                        Ok(None)
                    }),
                    async {
                        assert!(
                            request_input(approve, ASK, &Value::Null, String::new)
                                .await
                                .is_ok()
                        );
                    }
                ),
                measure_permission_wait(tokio::task::yield_now())
            );
            (started.elapsed(), concurrent_wait)
        })
        .await;
        assert_eq!(concurrent_wait, Duration::ZERO);
        assert!(permission_wait >= WAIT * 3);
        assert!(permission_wait <= wall);
    }

    #[tokio::test]
    async fn a_tracking_clock_counts_a_prompt_while_it_is_open() {
        let clock = Arc::new(PermissionClock::default());
        let observed = clock.clone();
        let prompt = with_permission_prompt(
            |_, _, _| {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    Ok(None)
                })
            },
            track_permission_wait(clock.clone(), async {
                measure_permission_wait(request_input_at(
                    |_| false,
                    ASK,
                    &Value::Null,
                    PermissionPhase::Initial,
                    || "refused".into(),
                ))
                .await
            }),
        );
        let watcher = async {
            tokio::time::sleep(Duration::from_millis(75)).await;
            observed.waited()
        };
        let ((result, measured), live) = tokio::join!(prompt, watcher);
        assert!(result.is_ok());
        assert!(live >= Duration::from_millis(50), "{live:?}");
        assert!(measured >= Duration::from_millis(150), "{measured:?}");
        assert!(clock.waited() >= Duration::from_millis(150));
    }
}
