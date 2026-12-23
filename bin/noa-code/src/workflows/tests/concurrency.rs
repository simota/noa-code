use super::*;

#[tokio::test]
async fn workflow_runner_enforces_max_concurrent_agents_and_prefix_stagger() {
    let runner = Arc::new(WorkflowRunner::new(2, Duration::from_millis(400)));
    assert_eq!(runner.max_concurrent(), 2);
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let key = PrefixKey {
        model: "claude-opus-4-7".into(),
        effort: "high".into(),
        agent_type: "general-purpose".into(),
        tools: "Read,Grep".into(),
        cwd: "/workspace".into(),
    };

    let mut handles = Vec::new();
    for index in 0..4 {
        let runner = runner.clone();
        let active = active.clone();
        let peak = peak.clone();
        let key = key.clone();
        handles.push(tokio::spawn(async move {
            runner
                .run_agent(key, |role| async move {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    if index == 0 {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        role.notify_response_started().await;
                    }
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                })
                .await
        }));
    }
    for handle in handles {
        handle.await.unwrap();
    }
    assert!(peak.load(Ordering::SeqCst) <= 2);

    let stagger = Arc::new(PrefixStagger::new(Duration::from_millis(500)));
    let leader = stagger.acquire(key.clone()).await;
    let started = Instant::now();
    let follower = {
        let stagger = stagger.clone();
        let key = key.clone();
        tokio::spawn(async move {
            let _ = stagger.acquire(key).await;
            started.elapsed()
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    leader.notify_response_started().await;
    let waited = follower.await.unwrap();
    assert!(waited >= Duration::from_millis(40) && waited < Duration::from_millis(400));
}
