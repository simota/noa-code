use super::*;

#[tokio::test]
async fn code_mode_sandbox_runs_doc_example_with_implicit_return_and_console() {
    let bridge = Arc::new(RecordingBridge::new());
    let run = run_code_mode(
            r#"
console.log("hello", 42);
console.error("warn");
const files = await $`rg -l "retry" src`.cwd("app").text();
await edit("src/a.rs", "old", "new");
({ edited: files.trim(), tests: $`cargo test`.nothrow(), hasProcess: typeof process, hasRequire: typeof require });
"#,
            bridge.clone(),
            Vec::new(),
            SandboxLimits::default(),
        )
        .await
        .unwrap();
    assert_eq!(run.stdout, "hello 42");
    assert_eq!(run.stderr, "warn");
    assert_eq!(run.result["edited"], "ran:app:rg -l \"retry\" src");
    assert_eq!(run.result["tests"]["exitCode"], 0);
    assert_eq!(run.result["hasProcess"], "undefined");
    assert_eq!(run.result["hasRequire"], "undefined");

    let call = run_code_mode(
        "const double = (x) => x * 2; const table = { k: [double] }; table['k'][0](21);",
        bridge,
        Vec::new(),
        SandboxLimits::default(),
    )
    .await
    .unwrap();
    assert_eq!(call.result, json!(42));
}
