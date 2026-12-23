use super::*;

#[tokio::test]
async fn the_deadline_stops_a_long_builtin_call() {
    let started = Instant::now();
    let error = workflow("return /(a+)+$/.test('a'.repeat(40) + 'b')", short(500))
        .await
        .unwrap_err();
    assert_eq!(error, TIMED_OUT);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn an_interrupt_stops_a_long_builtin_call() {
    let interrupt = Interrupt::default();
    let trigger = interrupt.clone();
    let stopper = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        trigger.request();
    });
    let started = Instant::now();
    let error = run_code_mode(
        "/(a+)+$/.test('a'.repeat(40) + 'b')",
        Arc::new(RecordingBridge::new()),
        vec![interrupt],
        SandboxLimits::default(),
    )
    .await
    .unwrap_err();
    stopper.await.unwrap();
    assert_eq!(error, INTERRUPTED);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_memory_limit_stops_a_single_large_builtin_allocation() {
    let error = workflow(
        "return new Array(6e7).fill(0.5).length",
        SandboxLimits {
            timeout: None,
            memory_limit: 64 << 20,
            ..SandboxLimits::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        "JavaScript execution exceeded the memory limit of 64 MiB."
    );
}

#[cfg(target_os = "linux")]
struct HugeReply;

#[cfg(target_os = "linux")]
impl HostBridge for HugeReply {
    fn call(
        &self,
        _op: String,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> {
        Box::pin(async move { Ok(Value::String("x".repeat(12 << 20))) })
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn host_replies_count_against_the_sandbox_memory_limit() {
    let error = run_code_mode(
        "(await __host_call('read', {})).length",
        Arc::new(HugeReply),
        Vec::new(),
        SandboxLimits {
            memory_limit: 8 << 20,
            ..SandboxLimits::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        "JavaScript execution exceeded the memory limit of 8 MiB."
    );
}

struct SizedReply {
    bytes: usize,
    started: AtomicUsize,
}

impl HostBridge for SizedReply {
    fn call(
        &self,
        _op: String,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> {
        Box::pin(async move {
            self.started.fetch_add(1, Ordering::SeqCst);
            Ok(Value::String("x".repeat(self.bytes)))
        })
    }
}

fn sized(bytes: usize) -> Arc<SizedReply> {
    Arc::new(SizedReply {
        bytes,
        started: AtomicUsize::new(0),
    })
}

#[tokio::test]
async fn oversized_messages_fail_the_run_in_both_directions() {
    let result = run_code_mode(
        "let text = 'x'; while (text.length < (20 << 20)) { text += text; } text",
        Arc::new(RecordingBridge::new()),
        Vec::new(),
        SandboxLimits::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(result, message_too_long("A message from the script"));
    let reply = run_code_mode(
        "(await __host_call('read', {})).length",
        sized(20 << 20),
        Vec::new(),
        SandboxLimits::default(),
    )
    .await
    .unwrap_err();
    assert_eq!(reply, message_too_long("A tool result"));
    let fits = run_code_mode(
        "(await __host_call('read', {})).length",
        sized(1 << 20),
        Vec::new(),
        SandboxLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(fits.result, json!(1 << 20));
}

#[tokio::test]
async fn unread_replies_hold_back_new_host_calls() {
    let busy = "for (let i = 0; i < 40; i++) { __host_call('read', {}); } /(a+)+$/.test('a'.repeat(40) + 'b')";
    let capped = sized(256 << 10);
    let error = run_code_mode(
        busy,
        capped.clone(),
        Vec::new(),
        SandboxLimits {
            max_concurrent_calls: 10,
            ..short(1500)
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error, TIMED_OUT);
    assert_eq!(capped.started.load(Ordering::SeqCst), 10);
    let budget = sized(4 << 20);
    let error = run_code_mode(busy, budget.clone(), Vec::new(), short(1500))
        .await
        .unwrap_err();
    assert_eq!(error, TIMED_OUT);
    let started = budget.started.load(Ordering::SeqCst);
    assert!((1..=20).contains(&started), "{started}");
}
