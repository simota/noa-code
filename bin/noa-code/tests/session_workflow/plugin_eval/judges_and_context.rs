use super::support::eval_context_workspace;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn plugin_eval_sends_image_files_to_llm_judges() {
    let artifacts = [
        (
            "png",
            "without-extension",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR42mNgYGAAAAAEAAHI6uv5AAAAAElFTkSuQmCC",
        ),
        (
            "jpeg",
            "sample.jpg",
            "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDRgyIRwhMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjIyMjL/wAARCAABAAEDASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAj/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFAEBAAAAAAAAAAAAAAAAAAAAAP/EABQRAQAAAAAAAAAAAAAAAAAAAAD/2gAMAwEAAhEDEQA/AJ/AB//Z",
        ),
        (
            "gif",
            "sample.gif",
            "R0lGODdhAQABAIEAAAAAAAAAAAAAAAAAACwAAAAAAQABAAAIBAABBAQAOw==",
        ),
        (
            "webp",
            "sample.webp",
            "UklGRiQAAABXRUJQVlA4IBgAAAAwAQCdASoBAAEAAUAmJaQAA3AA/v02aAA=",
        ),
    ];
    let workspace = eval_context_workspace(&[
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\nruns: 1\ncontext: {scaffold_script: setup.sh}\n",
        ),
        ("evals/check/prompt.md", "Review the existing artifacts."),
        (
            "evals/check/graders/text.md",
            "---\ntype: llm\nfocus: {source: file, path: notes.png}\n---\nThe note states the expected result.",
        ),
    ]);
    let mut setup = "set -eu\nprintf 'The expected result is present.' > notes.png\n".to_owned();
    for (index, (_, path, encoded)) in artifacts.iter().enumerate() {
        setup.push_str(&format!(
            "python3 -c 'import base64, pathlib, sys; pathlib.Path(sys.argv[1]).write_bytes(base64.b64decode(sys.argv[2]))' {path} {encoded}\n"
        ));
        std::fs::write(
            workspace.path(&format!("evals/check/graders/{index}.md")),
            format!("---\ntype: llm\nfocus: {{source: file, path: {path}}}\n---\nThe image shows a black pixel."),
        )
        .unwrap();
    }
    std::fs::write(workspace.path("evals/check/setup.sh"), setup).unwrap();
    let mut answers = vec!["done"];
    answers.extend((0..5).flat_map(|_| ["PASS", "FAIL", "PASS"]));
    let server = FakeAnthropic::answering(&answers);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--scaffold",
            "--ablation",
            "none",
            "--json",
            "--output-dir",
            "report",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let run = &report["cases"][0]["arms"]["with"][0];
    assert_eq!(run["score"], 1.0);
    let html = std::fs::read_to_string(workspace.path("report/report.html")).unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 16);
    for (index, (subtype, path, encoded)) in artifacts.iter().enumerate() {
        let media_type = format!("image/{subtype}");
        assert_eq!(
            run["graders"][index]["evidence"],
            json!({"image":{"path":path,"mediaType":media_type},"votes":["PASS","FAIL","PASS"],"requiredPasses":2})
        );
        for judge in &requests[1 + 3 * index..4 + 3 * index] {
            let content = judge["messages"][0]["content"].as_array().unwrap();
            assert!(
                content[0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("The image shows a black pixel.")
            );
            assert_eq!(
                content[1],
                json!({"type":"image","source":{"type":"base64","media_type":media_type,"data":encoded}})
            );
            assert!(judge["tools"].as_array().is_none_or(Vec::is_empty));
        }
        assert!(!text(&output).0.contains(encoded));
        assert!(!html.contains(encoded));
    }
    for judge in &requests[13..] {
        let input = judge["messages"].to_string();
        assert!(input.contains("The expected result is present."));
        assert!(!input.contains("base64"));
    }
}

#[test]
fn plugin_eval_refuses_binary_judge_evidence() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\nruns: 1\ncontext: {scaffold_script: setup.sh}\n",
        ),
        ("evals/check/prompt.md", "Inspect the artifacts."),
        (
            "evals/check/setup.sh",
            "set -eu\nprintf '%%PDF-1.4\\n%%%%EOF' > report.pdf\nprintf '\\000\\001' > binary.data\n\
            printf 'outside the workspace' > ../unscoped.txt\nln -s ../unscoped.txt outside.txt\n",
        ),
        (
            "evals/check/graders/binary.md",
            "---\ntype: llm\nfocus: {source: file, path: binary.data}\n---\nReview binary data.",
        ),
        (
            "evals/check/graders/pdf.md",
            "---\ntype: llm\nfocus: {source: file, path: report.pdf}\n---\nReview the PDF.",
        ),
        (
            "evals/check/graders/symlink.md",
            "---\ntype: llm\nfocus: {source: file, path: outside.txt}\n---\nReview the linked artifact.",
        ),
    ]);
    let server =
        FakeAnthropic::answering(&["done", "PASS", "PASS", "PASS", "PASS", "PASS", "PASS"]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--scaffold",
            "--ablation",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let run = &report["cases"][0]["arms"]["with"][0];
    assert_eq!(run["score"], 0.0);
    assert!(
        run["graders"][2]["error"]
            .as_str()
            .unwrap()
            .contains("Cannot open grader file outside.txt")
    );
    for (grader, file) in run["graders"]
        .as_array()
        .unwrap()
        .iter()
        .zip(["binary.data", "report.pdf"])
    {
        let error = grader["error"].as_str().unwrap();
        assert!(
            error.contains(file) && error.contains("PNG/JPEG/GIF/WebP"),
            "{error}"
        );
        assert_eq!(grader["passed"], false);
    }
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn plugin_eval_reuses_a_finished_parallel_slot_before_an_earlier_case_finishes() {
    let workspace = eval_context_workspace(&[
        (
            "evals/first/prompt.md",
            "---\nruns: 1\n---\nFinish the first case.",
        ),
        (
            "evals/first/case.yaml",
            "schema_version: '1.1'\nname: first\ncontext: {scaffold_script: setup.sh}\n",
        ),
        (
            "evals/first/setup.sh",
            "for ((attempt=0; attempt<600; attempt++)); do\n  [[ -f \"${0%/*}/../../release\" ]] && exit 0\n  sleep 0.02\ndone\nexit 1\n",
        ),
        (
            "evals/first/graders/correct.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/second/prompt.md",
            "---\nruns: 1\n---\nFinish the second case.",
        ),
        (
            "evals/second/graders/correct.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
        (
            "evals/third/prompt.md",
            "---\nruns: 1\n---\nFinish the third case.",
        ),
        (
            "evals/third/graders/correct.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let server = FakeAnthropic::answering(&["done", "done", "done"]);
    let stderr = workspace.path("progress.log");
    let mut child = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--ablation",
            "none",
            "--scaffold",
            "-j",
            "2",
            "--output-dir",
            "artifacts",
        ])
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let before_release = loop {
        let observed = std::fs::read_to_string(&stderr).unwrap();
        if observed.contains("\"third\"")
            || Instant::now() >= deadline
            || child.try_wait().unwrap().is_some()
        {
            break observed;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    std::fs::write(workspace.path("release"), "").unwrap();
    let output = child.wait_with_output().unwrap();
    let progress = std::fs::read_to_string(&stderr).unwrap();
    assert!(
        before_release.contains("second") && before_release.contains("PASS correct"),
        "{before_release:?}"
    );
    assert!(before_release.contains("\"third\""), "{before_release:?}");
    assert!(!before_release.contains("first"), "{before_release:?}");
    assert!(output.status.success(), "{progress:?}");
    assert!(
        progress.find("second").unwrap() < progress.find("first").unwrap(),
        "{progress:?}"
    );
    assert!(!text(&output).0.contains("PASS correct"));
    let report: Value = serde_json::from_slice(
        &std::fs::read(workspace.path("artifacts/aggregate-result.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["cases"][0]["name"], "first");
    assert_eq!(report["cases"][1]["name"], "second");
    assert_eq!(report["cases"][2]["name"], "third");
    assert_eq!(report["aggregates"]["casesPassed"], 3);
}

#[test]
fn plugin_eval_verbose_logs_message_events_and_preserves_json_stdout() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nPrivate prompt marker.",
        ),
        (
            "evals/check/graders/correct.md",
            "---\ntype: regex\npattern: 'answer marker'\n---\n",
        ),
    ]);
    let server = FakeAnthropic::answering(&["Private answer marker.", "Private answer marker."]);
    let run = |filename: &str, extra: &[&str]| {
        noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .arg("--debug-file")
            .arg(workspace.path(filename))
            .args([
                "plugin",
                "eval",
                ".",
                "--trust-plugin",
                "--ablation",
                "none",
                "--json",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let plain = run("plain.log", &[]);
    assert!(plain.status.success(), "{:?}", text(&plain));
    let plain_log = std::fs::read_to_string(workspace.path("plain.log")).unwrap_or_default();
    assert!(!plain_log.contains("event=assistant"));
    let verbose = run("verbose.log", &["--verbose"]);
    assert!(verbose.status.success(), "{:?}", text(&verbose));
    let report: Value = serde_json::from_slice(&verbose.stdout).unwrap();
    assert_eq!(report["aggregates"]["casesPassed"], 1);
    assert!(!text(&verbose).1.contains("PASS correct"));
    let debug = std::fs::read_to_string(workspace.path("verbose.log")).unwrap();
    for event in ["system", "assistant", "result"] {
        assert!(debug.contains(&format!("event={event}")), "{debug:?}");
    }
    assert!(debug.contains("case=\"check\" arm=with run=1 role=candidate"));
    assert!(!debug.contains("Private prompt marker") && !debug.contains("Private answer marker"));
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn plugin_eval_checks_git_version_before_running_cases() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/prompt.md",
            "---\nruns: 1\n---\nComplete the fixture.",
        ),
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\ncontext: {scaffold_script: setup.sh}\n",
        ),
        (
            "evals/check/setup.sh",
            "set -eu\ntest \"${GIT_CONFIG_NOSYSTEM:-}\" = 1\nprintf 'fixture' > prepared.txt\n",
        ),
        (
            "evals/check/graders/answer.md",
            "---\ntype: regex\npattern: '^done$'\n---\n",
        ),
    ]);
    let bin = workspace.path("bin");
    std::fs::create_dir(&bin).unwrap();
    let git = bin.join("git");
    let set_version = |version: &str| {
        noa_code_tools::subprocess::write_executable(
            &git,
            format!("#!/bin/sh\nprintf '%s\\n' '{version}'\n"),
        )
        .unwrap();
    };
    let path = std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
    let run = |server: &FakeAnthropic, path: &std::ffi::OsStr, args: &[&str]| {
        noa_code_command(Some(server), None)
            .current_dir(&workspace.0)
            .env("PATH", path)
            .env("GIT_CONFIG_NOSYSTEM", "0")
            .args([
                "plugin",
                "eval",
                ".",
                "--trust-plugin",
                "--ablation",
                "none",
            ])
            .args(args)
            .output()
            .unwrap()
    };

    let server = FakeAnthropic::answering(&["done"]);
    set_version("git version 2.30.9.vendor.1");
    let old = run(
        &server,
        &path,
        &[
            "--json",
            "ci/results.json",
            "--report",
            "ci/report.html",
            "--scaffold",
        ],
    );
    assert_eq!(old.status.code(), Some(1), "{:?}", text(&old));
    assert!(
        text(&old).1.contains("git 2.30 is too old"),
        "{:?}",
        text(&old)
    );
    assert!(server.requests().is_empty());
    let report: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("ci/results.json")).unwrap()).unwrap();
    assert_eq!(report["cases"], json!([]));
    assert_eq!(report["aggregates"]["casesTotal"], 0);
    assert_eq!(report["suite"]["plugins"][0]["name"], "fixture");
    assert_eq!(report["partial"], false);
    assert!(workspace.path("ci/report.html").is_file());
    assert!(!workspace.path("evals/results").exists());

    let empty = run(&server, &path, &["--case", "unmatched", "--json"]);
    assert_eq!(empty.status.code(), Some(1));
    assert!(text(&empty).1.contains("No eval cases found"));
    assert!(!text(&empty).1.contains("too old"));
    assert!(server.requests().is_empty());

    set_version("unexpected version output");
    let unknown = run(&server, &path, &["--json"]);
    assert_eq!(unknown.status.code(), Some(1), "{:?}", text(&unknown));
    assert!(text(&unknown).1.contains("Cannot determine Git version"));
    assert!(server.requests().is_empty());

    set_version("git version 2.31.0");
    let minimum = run(&server, &path, &["--json", "--scaffold"]);
    assert!(minimum.status.success(), "{:?}", text(&minimum));
    assert_eq!(server.requests().len(), 1);

    std::fs::remove_file(&git).unwrap();
    let server = FakeAnthropic::answering(&["done"]);
    let missing = run(&server, bin.as_os_str(), &["--json"]);
    assert!(missing.status.success(), "{:?}", text(&missing));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn plugin_eval_scaffold_is_opt_in_and_seeded_files_do_not_count_as_model_output() {
    let workspace = eval_context_workspace(&[
        (
            "evals/check/case.yaml",
            "schema_version: '1.1'\nname: check\nruns: 1\ncontext:\n  scaffold_script: setup.sh\nexecution:\n  env: {EVAL_MODEL_ONLY: yes}\n",
        ),
        ("evals/check/prompt.md", "Read seeded.txt."),
        (
            "evals/check/setup.sh",
            "#!/bin/bash\nset -eu\ntest -z \"${EVAL_MODEL_ONLY+x}\"\ntest -z \"${ANTHROPIC_API_KEY+x}\"\ntest -d \"$HOME\"\ntest -d \"$TMPDIR\"\nprintf 'scaffold marker' > seeded.txt\n",
        ),
        (
            "evals/check/graders/no-created-file.md",
            "---\ntype: file_exists\npath: seeded.txt\nexists: false\n---\n",
        ),
    ]);
    let run = |server: &FakeAnthropic, extra: &[&str], report: &str| {
        noa_code_command(Some(server), None)
            .current_dir(&workspace.0)
            .args([
                "plugin",
                "eval",
                ".",
                "--trust-plugin",
                "--json",
                "--ablation",
                "none",
                "--output-dir",
                report,
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let fixture = || {
        FakeAnthropic::serving(vec![
            tool_batch([("read", "read", json!({"path":"seeded.txt"}))]),
            reply("done", "end_turn"),
        ])
    };
    let default = fixture();
    let output = run(&default, &[], "default");
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(
        !default.requests()[1]["messages"]
            .to_string()
            .contains("scaffold marker")
    );
    let explicit = fixture();
    let output = run(&explicit, &["--scaffold"], "enabled");
    assert!(output.status.success(), "{:?}", text(&output));
    assert!(
        explicit.requests()[1]["messages"]
            .to_string()
            .contains("scaffold marker")
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["cases"][0]["arms"]["with"][0]["graders"][0]["passed"],
        true
    );
    assert!(!workspace.path("evals/check/seeded.txt").exists());
    std::fs::write(workspace.path("evals/check/setup.sh"), "exit 7\n").unwrap();
    let unused = FakeAnthropic::serving(Vec::new());
    let failed = run(&unused, &["--scaffold"], "failed");
    assert_eq!(failed.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&failed.stdout).unwrap();
    let run = &report["cases"][0]["arms"]["with"][0];
    assert!(run["error"].as_str().unwrap().contains("scaffold failed"));
    assert_eq!(run["score"], 0.0);
    assert!(unused.requests().is_empty());
}

#[test]
fn plugin_eval_rejects_context_paths_outside_the_case_and_incomplete_tool_history() {
    let workspace = eval_context_workspace(&[
        (
            "evals/outside/reference.jsonl",
            "{\"role\":\"assistant\",\"content\":\"Private fixture\"}\n",
        ),
        (
            "evals/escape/case.yaml",
            "schema_version: '1.1'\nname: escape\nruns: 1\ncontext: {add_dirs: ['../outside']}\n",
        ),
        ("evals/escape/prompt.md", "Look outside."),
        (
            "evals/escape/graders/check.md",
            "---\ntype: regex\npattern: done\n---\n",
        ),
        (
            "evals/incomplete/case.yaml",
            "schema_version: '1.1'\nname: incomplete\nruns: 1\ncontext: {history_file: earlier.jsonl}\n",
        ),
        ("evals/incomplete/prompt.md", "Continue."),
        (
            "evals/incomplete/graders/check.md",
            "---\ntype: regex\npattern: done\n---\n",
        ),
        (
            "evals/incomplete/earlier.jsonl",
            "{\"role\":\"user\",\"content\":\"Earlier task\"}\n{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_pending\",\"name\":\"Read\",\"input\":{\"file_path\":\"source.txt\"}}]}\n",
        ),
        ("evals/reference/prompt.md", "Compare the result."),
        (
            "evals/reference/graders/check.md",
            "---\ntype: baseline\nbaseline_file: ../outside/reference.jsonl\n---\nCompare the answers.",
        ),
        (
            "evals/success/prompt.md",
            "---\nruns: 1\n---\nFinish successfully.",
        ),
        (
            "evals/success/graders/check.md",
            "---\ntype: regex\npattern: done\n---\n",
        ),
    ]);
    let server = FakeAnthropic::serving(vec![reply("done", "end_turn")]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .args([
            "plugin",
            "eval",
            ".",
            "--trust-plugin",
            "--json",
            "--ablation",
            "none",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let cases = report["cases"].as_array().unwrap();
    assert_eq!(report["aggregates"]["casesPassed"], 1);
    assert_eq!(cases[0]["name"], "escape");
    assert!(
        cases[0]["arms"]["with"][0]["error"]
            .as_str()
            .unwrap()
            .contains("inside the eval case directory")
    );
    assert_eq!(cases[1]["name"], "incomplete");
    assert_eq!(
        cases[1]["arms"]["with"][0]["error"],
        "History has tool calls without matching results"
    );
    assert_eq!(cases[2]["name"], "reference");
    assert!(
        cases[2]["arms"]["with"][0]["error"]
            .as_str()
            .unwrap()
            .contains("inside the eval case directory")
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]["messages"]
            .to_string()
            .contains("Finish successfully.")
    );
}
