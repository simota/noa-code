use std::fs;

use clap::{Args, FromArgMatches};

use super::super::cases::DirectCase;
use super::*;

#[tokio::test]
async fn plugin_eval_grades_evidence_after_the_candidate_exits_without_a_result() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let root = fixture.path();
    let binary = root.join("model");
    noa_code_tools::subprocess::write_executable(
        &binary,
        r#"#!/bin/sh
/bin/cat >/dev/null
printf '%s\n' 'saved evidence' > report.txt
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"retained answer"}]}}'
case "$EVAL_END" in
    execution_error)
        printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true}'
        ;;
    api_error)
        printf '%s\n' '{"type":"assistant","error":"rate_limit","is_api_error_message":true}'
        ;;
esac
exit 1
"#,
    )
    .unwrap();
    let directory = root.join("evals/check");
    let graders = directory.join("graders");
    fs::create_dir_all(&graders).unwrap();
    fs::write(directory.join("prompt.md"), "Produce evidence.").unwrap();
    fs::write(
        graders.join("answer.md"),
        "---\ntype: regex\npattern: '^retained answer$'\n---\n",
    )
    .unwrap();
    fs::write(
        graders.join("file.md"),
        "---\ntype: file_exists\npath: report.txt\n---\n",
    )
    .unwrap();
    let direct = DirectCase {
        directory,
        enclosing: EnclosingPlugin::Absent,
    };
    let mut cases = cases::load(root, root, Some(&direct), None, &[], false).unwrap();
    assert!(cases.errors.is_empty(), "{:?}", cases.errors);
    let mut case = cases.cases.pop().unwrap();
    assert!(case.error().is_none(), "{:?}", case.error());
    let options = Arguments::from_arg_matches(
        &Arguments::augment_args(clap::Command::new("eval"))
            .try_get_matches_from(["eval", "--json"])
            .unwrap(),
    )
    .unwrap();
    let runner = Runner {
        options: &options,
        budget: &Budget {
            spent: Mutex::new(0.0),
            limit: None,
        },
        binary: &binary,
        plugins: &BTreeMap::new(),
        real_servers: false,
        interrupt: &Interrupt::default(),
        diagnostics: None,
    };
    let label = RunLabel {
        case: &case.name,
        with: true,
        number: 1,
        total: 1,
    };
    case.env = vec![("EVAL_END".into(), "unexpected_exit".into())];
    let run = runner.execute(&case, label, false).await.unwrap();
    assert_eq!(
        run.error.as_ref().map(RunError::message),
        Some("Eval model exited (exit status: 1)")
    );
    assert_eq!(run.score, 1.0);
    assert_eq!(run.graders.len(), 2);
    assert_eq!(run.graders[0]["passed"], true);
    assert_eq!(run.graders[1]["passed"], true);
    assert!(run.passed(1.0));

    case.env = vec![("EVAL_END".into(), "execution_error".into())];
    let run = runner.execute(&case, label, false).await.unwrap();
    assert_eq!(
        run.error.as_ref().map(RunError::message),
        Some("Eval model ended with error_during_execution")
    );
    assert_eq!(run.score, 1.0);
    assert!(run.passed(1.0));

    case.env = vec![("EVAL_END".into(), "api_error".into())];
    let run = runner.execute(&case, label, false).await.unwrap();
    assert_eq!(
        run.error.as_ref().map(RunError::message),
        Some("Eval model API error: rate_limit")
    );
    assert!(run.api_error());
    assert_eq!(run.score, 0.0);
    assert!(run.graders.is_empty());
}
