use super::*;

#[derive(Clone)]
struct Probe {
    name: &'static str,
    serial: bool,
    active: Arc<std::sync::atomic::AtomicUsize>,
    peak: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl Tool for Probe {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.into(),
            description: "probe".into(),
            input_schema: json!({"type":"object"}),
        }
    }

    fn requires_serial_execution(&self) -> bool {
        self.serial
    }

    async fn run(&self, _input: Value, _cx: &ToolContext) -> ToolOutput {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        ToolOutput::ok("done")
    }
}

#[tokio::test]
async fn repl_runs_serial_tools_one_at_a_time_and_others_in_parallel() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let probe = |name, serial| Probe {
        name,
        serial,
        active: Arc::default(),
        peak: Arc::default(),
    };
    let serial = probe("serial_probe", true);
    let open = probe("open_probe", false);
    let tools: Arc<[SharedTool]> = [serial.clone(), open.clone()]
        .into_iter()
        .map(|tool| SharedTool::from(Box::new(tool) as Box<dyn Tool>))
        .collect();
    let output = ReplTool::new(tools, Arc::default(), |_| true)
            .run(
                json!({ "code": "await Promise.all([1, 2, 3, 4].map(() => tool('serial_probe', {}))); await Promise.all([1, 2, 3, 4].map(() => tool('open_probe', {})));" }),
                &ToolContext {
                    cwd: workspace.path().to_owned(),
                },
            )
            .await;
    assert!(!output.is_error, "{}", output.content);
    assert_eq!(serial.peak.load(Ordering::SeqCst), 1);
    assert!(open.peak.load(Ordering::SeqCst) > 1);
}

#[tokio::test]
async fn repl_tool_use_ids_stay_unique_across_runs() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let dir = workspace.path().canonicalize().unwrap();
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    let hooks = crate::sdk_hooks::configured_tool_hooks(
        &dir,
        json!({"hooks":{"PreToolUse":[{"matcher":"Read","hooks":[{"type":"command","command":"cat >> ids.jsonl; printf '\\n' >> ids.jsonl"}]}]}}),
    );
    let rules = Arc::new(PermissionRules::default());
    let (session_tools, _) = noa_code_tools::session_tools_with_file_feedback(
        PermissionMode::Full,
        |_| true,
        ProtectedPaths::default(),
        rules.clone(),
        None,
        None,
    );
    let shared: Arc<[SharedTool]> = session_tools.into_iter().map(SharedTool::from).collect();
    let repl = ReplTool::new(shared, rules, |_| true);
    for _ in 0..2 {
        let output = sdk_hooks::with_tool_hooks(
            Some(hooks.clone()),
            repl.run(
                json!({ "code": "await read('a.txt')" }),
                &ToolContext { cwd: dir.clone() },
            ),
        )
        .await;
        assert!(!output.is_error, "{}", output.content);
    }
    let ids: Vec<String> = std::fs::read_to_string(dir.join("ids.jsonl"))
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<Value>(line).unwrap()["tool_use_id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert_ne!(ids[0], ids[1]);
    assert!(ids.iter().all(|id| id.starts_with("repl_")), "{ids:?}");
}

#[derive(Clone)]
struct Gate {
    open: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Tool for Gate {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "blocked_probe".into(),
            description: "waits until released".into(),
            input_schema: json!({"type":"object"}),
        }
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, _input: Value, _cx: &ToolContext) -> ToolOutput {
        self.open.notified().await;
        ToolOutput::ok("released")
    }
}

#[tokio::test]
async fn a_repl_waiting_on_a_serial_tool_does_not_block_another_repl() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let gate = Gate {
        open: Arc::default(),
    };
    let serial = Probe {
        name: "serial_probe",
        serial: true,
        active: Arc::default(),
        peak: Arc::default(),
    };
    let tools: Arc<[SharedTool]> = [
        SharedTool::from(Box::new(gate.clone()) as Box<dyn Tool>),
        SharedTool::from(Box::new(serial) as Box<dyn Tool>),
    ]
    .into_iter()
    .collect();
    let repl = ReplTool::new(tools, Arc::default(), |_| true);
    let cx = ToolContext {
        cwd: workspace.path().to_owned(),
    };
    let waiting = repl.run(json!({ "code": "await tool('blocked_probe', {})" }), &cx);
    let other = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            repl.run(json!({ "code": "await tool('serial_probe', {})" }), &cx),
        )
        .await;
        gate.open.notify_one();
        output
    };
    let (waited, other) = tokio::join!(waiting, other);
    let other = other.expect("the second REPL waited on the first REPL's serial tool");
    assert!(!other.is_error, "{}", other.content);
    assert!(!waited.is_error, "{}", waited.content);
}
