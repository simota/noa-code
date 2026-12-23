use super::*;

#[tokio::test]
async fn isolate_peer_machines_prompts_even_in_bypass_for_remote_peer() {
    let dir = noa_code_tools::tempdir().unwrap();
    let sender = open(dir.path(), "sender", None);
    let receiver = open(dir.path(), "remote-worker", None);
    let record_path = receiver.path.join(RECORD);
    let mut record = settings::read_object(&record_path, &receiver.path).unwrap();
    record.insert("machine".into(), json!("other-host.example"));
    settings::replace_object(&record_path, &record).unwrap();

    sender
        .rules
        .set_mode(Some(
            noa_code_tools::ClaudePermissionMode::BypassPermissions,
        ))
        .unwrap();
    sender.rules.set_isolate_peer_machines(true);

    let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let asked_check = asked.clone();
    let tool = Send {
        session: sender.clone(),
        approve: |_| false,
        existing: None,
    };
    let output = noa_code_tools::with_permission_prompt(
        move |request, _, _| {
            assert!(matches!(
                request,
                noa_code_tools::ApprovalRequest::Tool {
                    name: "SendMessage",
                    ..
                }
            ));
            asked_check.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Err("user declined cross-machine send".into()) })
        },
        tool.run(
            json!({"to": "remote-worker", "message": "hello"}),
            &ToolContext {
                cwd: dir.path().to_path_buf(),
            },
        ),
    )
    .await;
    assert!(asked.load(std::sync::atomic::Ordering::SeqCst));
    assert!(output.is_error, "{output:?}");

    sender.rules.set_isolate_peer_machines(false);
    let allowed = tool
        .run(
            json!({"to": "remote-worker", "message": "hello again"}),
            &ToolContext {
                cwd: dir.path().to_path_buf(),
            },
        )
        .await;
    assert!(!allowed.is_error, "{allowed:?}");
}
