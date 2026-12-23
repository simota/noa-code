use std::fs::{File, FileTimes};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use noa_code_core::{Tool, ToolDisposition};
use serde_json::json;

use super::*;
use crate::{Reader, permissions};

#[tokio::test]
async fn glob_returns_the_100_newest_files_and_reports_the_full_count() {
    let dir = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: dir.path().to_owned(),
    };
    for index in 0..103 {
        let path = dir.path().join(format!("{index:03}.txt"));
        let file = File::create(path).unwrap();
        file.set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(index)))
            .unwrap();
    }
    let out = Glob::default().run(json!({"pattern":"*.txt"}), &cx).await;
    let ToolDisposition::Completed(Some(data)) = out.disposition else {
        panic!("expected SDK glob output, got {out:?}");
    };
    let files = data["filenames"].as_array().unwrap();
    assert_eq!(files.first().unwrap(), "102.txt");
    assert_eq!(files.last().unwrap(), "003.txt");
    assert_eq!(data["numFiles"], 100);
    assert_eq!(data["totalMatches"], 103);
    assert_eq!(data["truncated"], true);
    assert_eq!(data["countIsComplete"], true);
}

#[tokio::test]
async fn search_tools_report_invalid_filters_as_errors() {
    let dir = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: dir.path().to_owned(),
    };
    let grep = Grep::default();
    for (input, diagnostic) in [
        (json!({"pattern":"("}), "bad pattern"),
        (json!({"pattern":"needle", "glob":"["}), "invalid glob"),
        (
            json!({"pattern":"needle", "type":"not-a-real-filetype"}),
            "invalid file type",
        ),
    ] {
        let out = grep.run(input, &cx).await;
        assert!(out.is_error, "{out:?}");
        assert!(out.content.contains(diagnostic), "{out:?}");
    }
    let glob = Glob::default();
    for input in [
        json!({"pattern":"a\0b"}),
        json!({"pattern":"*", "path":"a\0b"}),
    ] {
        let out = glob.run(input, &cx).await;
        assert!(out.is_error && out.content.contains("null byte"), "{out:?}");
    }
}

#[tokio::test]
async fn glob_includes_dotfiles_by_default_and_excludes_them_when_disabled() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(dir.path().join(".env"), "KEY=1\n").unwrap();
    std::fs::write(dir.path().join("visible.txt"), "ok\n").unwrap();
    let cx = ToolContext {
        cwd: dir.path().to_owned(),
    };
    let default_out = Glob::default().run(json!({"pattern":"**/*"}), &cx).await;
    assert!(default_out.content.contains(".env"), "{default_out:?}");
    assert!(
        default_out.content.contains("visible.txt"),
        "{default_out:?}"
    );
    assert!(!default_out.content.contains(".git"), "{default_out:?}");

    let mut rules = permissions::PermissionRules::default();
    rules.set_glob_hidden(false);
    let hidden_off = Glob(Reader {
        rules: Arc::new(rules),
        approve: |_| false,
    })
    .run(json!({"pattern":"**/*"}), &cx)
    .await;
    assert!(!hidden_off.content.contains(".env"), "{hidden_off:?}");
    assert!(hidden_off.content.contains("visible.txt"), "{hidden_off:?}");
}

#[tokio::test]
async fn glob_and_grep_honor_configured_search_timeout() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
    let cx = ToolContext {
        cwd: dir.path().to_owned(),
    };
    let mut rules = permissions::PermissionRules::default();
    rules.set_glob_timeout(Duration::ZERO);
    let reader = Reader {
        rules: Arc::new(rules),
        approve: |_| false,
    };
    let glob_out = Glob(reader.clone())
        .run(json!({"pattern":"*.txt"}), &cx)
        .await;
    assert!(
        glob_out.is_error && glob_out.content.contains("timed out"),
        "{glob_out:?}"
    );
    let grep_out = Grep(reader).run(json!({"pattern":"needle"}), &cx).await;
    assert!(
        grep_out.is_error && grep_out.content.contains("timed out"),
        "{grep_out:?}"
    );
    assert_eq!(
        permissions::parse_glob_timeout_seconds("45"),
        Some(Duration::from_secs(45))
    );
    assert_eq!(permissions::parse_glob_timeout_seconds("0"), None);
    assert_eq!(permissions::parse_glob_timeout_seconds("-5"), None);
    assert_eq!(permissions::parse_glob_timeout_seconds("abc"), None);
}

#[tokio::test]
async fn system_search_keeps_context_paths_and_reports_omitted_entries() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let fake_rg = cwd.join("rg");
    crate::subprocess::write_executable(
        &fake_rg,
        format!(
            "#!/bin/sh\nprintf './a:2-b.rs\\0001-before\\r\\n./a:2-b.rs\\0002:{}\\r\\n'\ni=0; while [ \"$i\" -lt 500 ]; do printf './b.rs\\0003:hit\\n'; i=$((i+1)); done\n",
            "界".repeat(401)
        ),
    )
    .unwrap();
    let mut rules = permissions::PermissionRules::default();
    rules.set_use_builtin_ripgrep(false);
    rules.set_ripgrep_binary(fake_rg);
    let grep = Grep(Reader {
        rules: Arc::new(rules),
        approve: |_| false,
    });
    let cx = ToolContext { cwd };
    let out = grep
        .run(
            json!({"pattern":"hit","output_mode":"content","-n":false}),
            &cx,
        )
        .await;
    assert!(!out.is_error, "{out:?}");
    assert!(out.content.starts_with(&format!(
        "a:2-b.rs-before\na:2-b.rs:{} [line has 401 characters;",
        "界".repeat(400)
    )));
    assert!(
        out.content
            .ends_with("[stopped after 500 matches; narrow the pattern or path]\n")
    );
    let ToolDisposition::Completed(Some(data)) = out.disposition else {
        panic!("missing search page");
    };
    assert_eq!(data["numLines"], 500);
    assert_eq!(data["totalLines"], 502);
    let next = grep
        .run(
            json!({"pattern":"hit","output_mode":"content","offset":500}),
            &cx,
        )
        .await;
    assert_eq!(next.content, "b.rs:3:hit\nb.rs:3:hit\n");
}

#[tokio::test]
async fn grep_uses_system_ripgrep_when_builtin_ripgrep_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    std::fs::write(cwd.join("sample.rs"), "needle\n").unwrap();
    let spy_log = cwd.join("rg-args.txt");
    let fake_rg = cwd.join("rg");
    crate::subprocess::write_executable(
        &fake_rg,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\nprintf '%s/sample.rs\\n' {}\n",
            crate::subprocess::shell_quote(&spy_log.display().to_string()),
            crate::subprocess::shell_quote(&cwd.display().to_string()),
        ),
    )
    .unwrap();

    let mut rules = permissions::PermissionRules::default();
    rules.set_use_builtin_ripgrep(false);
    rules.set_ripgrep_binary(fake_rg);
    let grep = Grep(Reader {
        rules: Arc::new(rules),
        approve: |_| false,
    });
    let cx = ToolContext { cwd: cwd.clone() };
    let out = grep
        .run(json!({"pattern":"needle", "-i":true, "glob":"*.rs"}), &cx)
        .await;
    assert!(!out.is_error, "{out:?}");
    assert_eq!(out.content, "sample.rs");
    let logged = std::fs::read_to_string(&spy_log).unwrap();
    assert!(logged.contains("--files-with-matches"), "{logged}");
    assert!(logged.contains("--ignore-case"), "{logged}");
    assert!(
        logged.contains("--type-add\nnoagrep:*.rs\n--type\nnoagrep"),
        "{logged}"
    );
    assert!(!logged.contains("--glob\n*.rs"), "{logged}");
    let out = grep
        .run(json!({"pattern":"needle", "glob":"!*.tmp"}), &cx)
        .await;
    assert!(!out.is_error, "{out:?}");
    let logged = std::fs::read_to_string(&spy_log).unwrap();
    assert!(logged.contains("--glob\n!*.tmp"), "{logged}");
}
