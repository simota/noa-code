use super::*;

#[test]
fn workflow_parsing_is_independent_of_the_callers_stack() {
    let parsed = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| parse_workflow_script(
            "export const meta = { name: 'audit', description: 'Audit' }; return { result: await agent('audit') }"
        ))
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(parsed.meta.name, "audit");
}

#[test]
fn parse_workflow_script_validates_literal_meta_and_rejects_import() {
    let valid = r#"
export const meta = {
  name: 'audit-routes',
  description: 'Audit routes',
  phases: ['Discover', 'Audit'],
}

phase('Discover')
const found = await agent('find routes')
return found
"#;
    let parsed = parse_workflow_script(valid).unwrap();
    assert_eq!(parsed.meta.name, "audit-routes");
    assert_eq!(parsed.meta.description, "Audit routes");
    assert_eq!(parsed.meta.phases, vec!["Discover", "Audit"]);

    let dynamic_meta = r#"
const n = 'x';
export const meta = { name: n, description: 'bad' }
"#;
    assert!(parse_workflow_script(dynamic_meta).is_err());

    let spread_meta = r#"
export const meta = { ...other, name: 'x', description: 'bad' }
"#;
    assert!(parse_workflow_script(spread_meta).is_err());

    let with_import = r#"
export const meta = { name: 'bad', description: 'uses import' }
const m = await import('fs')
return m
"#;
    assert!(
        parse_workflow_script(with_import)
            .unwrap_err()
            .contains("import()")
    );
}

#[tokio::test]
async fn workflow_sandbox_blocks_nondeterminism_and_runs_primitives() {
    let bridge = Arc::new(RecordingBridge::new());
    let parsed = parse_workflow_script(
        r#"
export const meta = { name: 'demo', description: 'demo run' }
phase('Scan')
log('starting')
const items = await pipeline(args.targets, (target) => agent(target))
return { count: items.length, first: items[0], skipped: items[1] }
"#,
    )
    .unwrap();

    let result = run_workflow_script(
        &parsed.body,
        &parsed.meta,
        Some(json!({ "targets": ["file-a", "FAIL-b"] })),
        bridge.clone(),
        None,
        SandboxLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(result["count"], 2);
    assert_eq!(result["first"]["reply"], "ok:file-a");
    assert_eq!(result["skipped"], Value::Null);
    let notices = bridge.notices.lock().unwrap().clone();
    assert_eq!(notices[0], ("phase".into(), json!({ "title": "Scan" })));
    assert_eq!(notices[1], ("log".into(), json!({ "message": "starting" })));

    for forbidden in [
        "return Date.now()",
        "return Math.random()",
        "return new Date()",
        "return Date()",
        "return new (Date.prototype.constructor)()",
        "return new (new Date(0).constructor)()",
        "return Object.getPrototypeOf(new Date(0)).constructor.now()",
    ] {
        let err = run_workflow_script(
            forbidden,
            &parsed.meta,
            None,
            bridge.clone(),
            None,
            SandboxLimits::default(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("deterministic replay"), "{forbidden}: {err}");
    }

    let temporal = workflow(
        "return typeof Temporal === 'object' ? Temporal.Now.instant() : 'absent'",
        SandboxLimits::default(),
    )
    .await;
    assert!(
        temporal == Ok(json!("absent"))
            || temporal
                .as_ref()
                .is_err_and(|err| err.contains("deterministic replay")),
        "{temporal:?}"
    );

    let explicit_date = run_workflow_script(
        "return new Date(0).toISOString()",
        &parsed.meta,
        None,
        bridge.clone(),
        None,
        SandboxLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(explicit_date, json!("1970-01-01T00:00:00.000Z"));
}

#[tokio::test]
async fn parallel_and_pipeline_keep_script_errors_and_null_only_agent_failures() {
    let thrown = workflow(
            "return await pipeline([1, 2], (item) => { if (item === 2) throw new TypeError('bad item'); return item; })",
            SandboxLimits::default(),
        )
        .await
        .unwrap_err();
    assert!(thrown.contains("TypeError: bad item"), "{thrown}");

    let in_parallel = workflow(
        "return await parallel([() => agent('ok'), () => { throw new RangeError('own bug'); }])",
        SandboxLimits::default(),
    )
    .await
    .unwrap_err();
    assert!(in_parallel.contains("RangeError: own bug"), "{in_parallel}");

    let nulled = workflow(
        "return await parallel([() => agent('ok'), () => agent('FAIL')])",
        SandboxLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(nulled[0]["reply"], "ok:ok");
    assert_eq!(nulled[1], Value::Null);

    let direct = workflow("return await agent('FAIL')", SandboxLimits::default())
        .await
        .unwrap_err();
    assert!(direct.contains("agent failed"), "{direct}");
}

#[tokio::test]
async fn workflow_sandbox_rejects_oversized_batches_and_reports_loop_limit() {
    let too_many = workflow(
        "return await parallel(new Array(4097).fill(0))",
        SandboxLimits::default(),
    )
    .await
    .unwrap_err();
    assert!(too_many.contains("4096"), "{too_many}");

    let loop_err = workflow(
        "for (;;) {}",
        SandboxLimits {
            loop_iteration_limit: 1_000,
            ..SandboxLimits::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        loop_err.contains("reached the maximum number of iteration loops"),
        "{loop_err}"
    );
}
