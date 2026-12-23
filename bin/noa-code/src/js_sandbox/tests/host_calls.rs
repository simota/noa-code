use super::*;

struct PromptBridge {
    prompts_count: bool,
    clock: noa_code_tools::PermissionClock,
}

impl HostBridge for PromptBridge {
    fn call(
        &self,
        _op: String,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> {
        Box::pin(async move {
            self.clock.prompt_opened();
            tokio::time::sleep(Duration::from_millis(600)).await;
            self.clock.prompt_closed();
            Ok(json!("approved"))
        })
    }

    fn paused(&self) -> Duration {
        if self.prompts_count {
            Duration::ZERO
        } else {
            self.clock.waited()
        }
    }
}

#[tokio::test]
async fn time_at_permission_prompts_does_not_count_toward_the_deadline() {
    let bridge = |prompts_count| {
        Arc::new(PromptBridge {
            prompts_count,
            clock: noa_code_tools::PermissionClock::default(),
        })
    };
    let run = run_code_mode(
        "await __host_call('bash', {})",
        bridge(false),
        Vec::new(),
        short(300),
    )
    .await
    .unwrap();
    assert_eq!(run.result, json!("approved"));
    let error = run_code_mode(
        "await __host_call('bash', {})",
        bridge(true),
        Vec::new(),
        short(300),
    )
    .await
    .unwrap_err();
    assert_eq!(error, TIMED_OUT);
}

struct SlowBridge {
    started: AtomicUsize,
    active: AtomicUsize,
    peak: AtomicUsize,
    cancelled: Arc<AtomicUsize>,
}

struct CancelProbe(Arc<AtomicUsize>, bool);

impl Drop for CancelProbe {
    fn drop(&mut self) {
        if !self.1 {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl HostBridge for SlowBridge {
    fn call(
        &self,
        op: String,
        _payload: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> {
        Box::pin(async move {
            self.started.fetch_add(1, Ordering::SeqCst);
            let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            let mut probe = CancelProbe(self.cancelled.clone(), false);
            let wait = if op == "slow" {
                Duration::from_secs(3600)
            } else {
                Duration::from_millis(20)
            };
            tokio::time::sleep(wait).await;
            probe.1 = true;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(json!(op))
        })
    }
}

#[tokio::test]
async fn host_calls_are_capped_and_cancelled_when_the_script_ends() {
    let cancelled = Arc::new(AtomicUsize::new(0));
    let bridge = Arc::new(SlowBridge {
        started: AtomicUsize::new(0),
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
        cancelled: cancelled.clone(),
    });
    let run = run_code_mode(
            "__host_call('slow', {}); await Promise.all(Array.from({ length: 12 }, () => __host_call('fast', {}))); 'done'",
            bridge.clone(),
            Vec::new(),
            SandboxLimits {
                max_concurrent_calls: 4,
                ..SandboxLimits::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(run.result, json!("done"));
    assert_eq!(bridge.started.load(Ordering::SeqCst), 13);
    assert!(bridge.peak.load(Ordering::SeqCst) <= 4);
    assert_eq!(cancelled.load(Ordering::SeqCst), 1);
}
