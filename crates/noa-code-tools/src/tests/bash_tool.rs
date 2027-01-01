use super::*;
use crate::bash::BashExecution;
#[cfg(target_os = "linux")]
use crate::bash::check_pkill_self;
use crate::bash::keep_tail;

#[test]
fn git_attribution_follows_the_git_instructions() {
    let attribution = "Commit attribution fixture".to_owned();
    let described = |bash: Bash| bash.spec().description.contains(&attribution);
    assert!(described(
        unrestricted_bash()
            .with_git_instructions(true)
            .with_git_attribution(attribution.clone())
    ));
    assert!(!described(
        unrestricted_bash()
            .with_git_instructions(false)
            .with_git_attribution(attribution.clone())
    ));
}

#[tokio::test]
async fn a_retargeted_workspace_cannot_receive_an_approved_bash_process() {
    struct ReplaceWorkspace(PathBuf);

    #[async_trait]
    impl hooks::BackgroundBashRunner for ReplaceWorkspace {
        async fn run(
            &self,
            process: BashProcess,
            _: Option<hooks::ShellOutput>,
        ) -> BashProcessResult {
            std::fs::rename(&self.0, self.0.with_extension("old")).unwrap();
            std::fs::create_dir(&self.0).unwrap();
            let bytes = serde_json::to_vec(&process).unwrap();
            serde_json::from_slice::<BashProcess>(&bytes)
                .unwrap()
                .run()
                .await
        }
    }

    let root = tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let bash = Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    );
    let context = cx(&workspace);
    let prepared = bash
        .prepare(
            json!({"command":"touch changed", "run_in_background":true}),
            true,
            &context,
        )
        .await
        .unwrap();
    let output = hooks::with_background_bash_runner(
        Arc::new(ReplaceWorkspace(workspace.clone())),
        prepared.run(&context),
    )
    .await;
    assert!(output.is_error);
    assert!(output.content.contains("changed after approval"));
    assert!(!workspace.join("changed").exists());
    assert!(!workspace.with_extension("old").join("changed").exists());
}

#[tokio::test]
async fn a_recorded_bash_directory_does_not_move_the_sandbox_write_root() {
    #[derive(Default)]
    struct Location(std::sync::Mutex<Option<PathBuf>>);

    #[async_trait]
    impl hooks::ShellDirectory for Location {
        fn current(&self) -> Option<PathBuf> {
            self.0.lock().unwrap().clone()
        }

        async fn changed(&self, _: &Path, new: &Path) {
            *self.0.lock().unwrap() = Some(new.to_owned());
        }
    }

    let temporary = tempfile::tempdir().unwrap();
    let workspace = temporary.path().join("workspace");
    let outside = temporary.path().join("outside");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let outside = outside.canonicalize().unwrap();
    let location = Arc::new(Location::default());
    let bash = Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    );
    let context = cx(&workspace);

    hooks::with_shell_directory(Some(location.clone()), async {
        let changed = bash
            .run(json!({"command":"cd ../outside; false"}), &context)
            .await;
        assert!(changed.is_error);
        assert_eq!(*location.0.lock().unwrap(), Some(outside.clone()));
        let working = bash.run(json!({"command":"pwd -P"}), &context).await;
        assert_eq!(working.content, format!("exit: 0\n{}\n", outside.display()));
        let write = bash
            .run(json!({"command":"touch must-not-exist"}), &context)
            .await;
        assert!(write.is_error, "{}", write.content);
        assert!(!outside.join("must-not-exist").exists());
    })
    .await;
}

#[tokio::test]
async fn bash_only_records_successful_single_file_text_views_for_edit() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    let context = cx(&cwd);
    let tools = default_tools(PermissionMode::Full, |_| true, ProtectedPaths::default());
    let bash = tools
        .iter()
        .find(|tool| tool.spec().name == "bash")
        .unwrap();
    let edit = tools
        .iter()
        .find(|tool| tool.spec().name == "edit")
        .unwrap();
    let view = |command| bash.run_with_file_access(json!({"command":command}), &context);
    let change = |path| edit.run(json!({"path":path,"old":"first","new":"updated"}), &context);

    with_read_state(Some(ReadState::default()), async {
        for (file, command, expected) in [
            ("has space.txt", "cat -- 'has space.txt'", "first"),
            ("numbered.txt", "nl numbered.txt", "first"),
            ("head.txt", "head -n 1 head.txt", "first"),
            ("tail.txt", "tail -1 tail.txt", "second"),
            ("range.txt", "sed -n '2,2p' range.txt", "second"),
            ("search.txt", "grep -Ein 'sec.nd' search.txt", "second"),
        ] {
            let path = cwd.join(file);
            std::fs::write(&path, "first\nsecond\n").unwrap();
            let (output, observed) = view(command).await;
            assert!(
                !output.is_error && output.content.contains(expected),
                "{command}: {}",
                output.content
            );
            assert_eq!(observed.as_deref(), Some(path.as_path()), "{command}");
            let changed = change(file).await;
            assert!(!changed.is_error, "{command}: {}", changed.content);
            assert_eq!(std::fs::read_to_string(path).unwrap(), "updated\nsecond\n");
        }

        std::fs::write(cwd.join("other.txt"), "first\nsecond\n").unwrap();
        for command in [
            "sed -n '4,5p' other.txt",
            "grep absent other.txt",
            "grep -c first other.txt",
            "grep -l first other.txt",
            "head -vn0 other.txt",
            "cat other.txt | head",
            "cat other.txt >/dev/null",
            "cat other.txt; echo finished",
            "cat other.txt range.txt",
            "cat other.*",
            "cat \"$(printf other.txt)\"",
        ] {
            assert_eq!(view(command).await.1, None, "{command}");
            assert!(
                change("other.txt")
                    .await
                    .content
                    .contains("has not been read"),
                "{command}"
            );
        }

        std::fs::write(cwd.join("changed.txt"), "first\nsecond\n").unwrap();
        assert_eq!(
            view("cat changed.txt").await.1,
            Some(cwd.join("changed.txt"))
        );
        std::fs::write(cwd.join("changed.txt"), "first\nchanged on disk\n").unwrap();
        assert!(
            change("changed.txt")
                .await
                .content
                .contains("changed since it was read")
        );
    })
    .await;
}

#[tokio::test]
async fn bash_reports_exit_code_and_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let out = unrestricted_bash()
        .run(json!({"command": "echo hi; exit 3"}), &cx(dir.path()))
        .await;
    assert_eq!(out, ToolOutput::error("exit: 3\nhi\n"));
    let out = unrestricted_bash()
        .run(
            json!({"command": "sleep 5", "timeout_secs": 1}),
            &cx(dir.path()),
        )
        .await;
    assert_eq!(out, ToolOutput::error("timed out after 1s and was killed"));
}

#[tokio::test]
async fn bash_timeout_keeps_the_output_produced_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let out = unrestricted_bash()
        .run(
            json!({"command": "echo started; echo warning >&2; sleep 5", "timeout_secs": 1}),
            &cx(dir.path()),
        )
        .await;
    assert_eq!(
        out,
        ToolOutput::error("timed out after 1s and was killed\nstarted\nwarning\n")
    );
}

#[tokio::test]
async fn background_shell_keeps_running_past_the_foreground_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let bash = unrestricted_bash();
    let result = hooks::with_shell_output(
        hooks::ShellOutput::new(
            |_| Ok(()),
            Arc::new(std::sync::atomic::AtomicBool::new(true)),
        ),
        bash.execute(
            "sleep .02; echo finished",
            Duration::ZERO,
            &cx(dir.path()),
            None,
            BashExecution {
                retry_with_full_permissions: true,
                ..Default::default()
            },
        ),
    )
    .await
    .0;
    assert!(!result.is_error);
    assert_eq!(result.content, "exit: 0\nfinished\n");
}

#[tokio::test]
async fn bash_limits_long_output_and_keeps_the_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let result = unrestricted_bash()
        .run(
            json!({
                "command": "head -c 200000 /dev/zero | tr '\\0' x; printf 'tail'; exit 11"
            }),
            &cx(dir.path()),
        )
        .await;
    assert!(result.is_error);
    assert!(result.content.starts_with("exit: 11\n"));
    assert!(result.content.ends_with("tail"));
    assert!(result.content.len() < 31_000);
}

#[test]
fn keep_tail_counts_characters_not_bytes() {
    assert_eq!(
        keep_tail("あいう", 2),
        "[1 earlier characters omitted]\nいう"
    );
}

#[test]
fn disable_dangerous_rm_timeout_routes_auto_to_classifier_and_untimes_bypass() {
    let auto_rules = PermissionRules::default();
    auto_rules
        .set_mode(Some(ClaudePermissionMode::Auto))
        .unwrap();
    let auto_bash = unrestricted_bash().with_permission_rules(Arc::new(auto_rules));
    assert_eq!(
        auto_bash.removal_approval_and_phase("Bash", "rm -rf /", PermissionPhase::Initial, false),
        (RemovalApproval::TerminalOnly, PermissionPhase::Initial)
    );
    assert_eq!(
        auto_bash.removal_approval_and_phase("Bash", "rm -rf /", PermissionPhase::Initial, true),
        (RemovalApproval::Prompt, PermissionPhase::AutoReview)
    );

    let bypass_rules = PermissionRules::default();
    bypass_rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let bypass_bash = unrestricted_bash().with_permission_rules(Arc::new(bypass_rules));
    assert_eq!(
        bypass_bash
            .removal_approval_and_phase("Bash", "rm -rf /", PermissionPhase::Initial, false,),
        (RemovalApproval::Timed, PermissionPhase::Initial)
    );
    assert_eq!(
        bypass_bash.removal_approval_and_phase("Bash", "rm -rf /", PermissionPhase::Initial, true,),
        (RemovalApproval::Prompt, PermissionPhase::Initial)
    );
}

#[tokio::test]
async fn bash_honors_output_max_chars_maintain_working_dir_and_custom_shell() {
    #[derive(Default)]
    struct Location(std::sync::Mutex<Option<PathBuf>>);

    #[async_trait]
    impl hooks::ShellDirectory for Location {
        fn current(&self) -> Option<PathBuf> {
            self.0.lock().unwrap().clone()
        }

        async fn changed(&self, _: &Path, new: &Path) {
            *self.0.lock().unwrap() = Some(new.to_owned());
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    let sub = workspace.join("sub");
    std::fs::create_dir(&sub).unwrap();

    let mut limit_rules = PermissionRules::default();
    limit_rules.set_bash_output_max_chars(20);
    let limited_bash = unrestricted_bash().with_permission_rules(Arc::new(limit_rules));
    let context = cx(&workspace);

    let long = limited_bash
        .run(
            json!({"command":"printf '0123456789abcdefghijklmnopqrstuvwxyz'"}),
            &context,
        )
        .await;
    assert!(long.content.contains("omitted"), "{}", long.content);
    assert!(
        long.content.contains("ghijklmnopqrstuvwxyz"),
        "{}",
        long.content
    );

    let mut rules = PermissionRules::default();
    rules.set_maintain_project_working_dir(true);
    let bash = unrestricted_bash().with_permission_rules(Arc::new(rules));

    let location = Arc::new(Location::default());
    hooks::with_shell_directory(Some(location.clone()), async {
        let cd = bash
            .run(json!({"command":"cd sub && pwd -P"}), &context)
            .await;
        assert!(
            cd.content.contains(&sub.display().to_string()),
            "{}",
            cd.content
        );
        assert_eq!(*location.0.lock().unwrap(), None);
        let pwd = bash.run(json!({"command":"pwd -P"}), &context).await;
        assert_eq!(pwd.content, format!("exit: 0\n{}\n", workspace.display()));
    })
    .await;

    let fake_bin = workspace.join("bin");
    std::fs::create_dir(&fake_bin).unwrap();
    let custom_bash = fake_bin.join("bash");
    crate::subprocess::write_executable(
        &custom_bash,
        "#!/bin/sh\nprintf 'custom-shell:%s\\n' \"$2\"\n",
    )
    .unwrap();
    let mut shell_rules = PermissionRules::default();
    shell_rules.set_bash_shell(resolve_shell_binary(custom_bash.to_str().unwrap()));
    let custom = unrestricted_bash().with_permission_rules(Arc::new(shell_rules));
    let out = custom.run(json!({"command":"echo hi"}), &context).await;
    assert!(
        out.content.contains("custom-shell:echo hi"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn bash_applies_shell_prefix_env_scrub_and_script_caps() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().canonicalize().unwrap();
    let context = cx(&workspace);
    let log_file = workspace.join("prefix.log");
    let wrapper = workspace.join("wrapper.sh");
    crate::subprocess::write_executable(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf 'wrapped:%s\\n' \"$1\" >> {}\nexec bash -c \"$1\"\n",
            subprocess::shell_quote(&log_file.display().to_string())
        ),
    )
    .unwrap();

    let mut rules = PermissionRules::default();
    rules.set_shell_prefix(Some(wrapper.display().to_string()));
    rules.set_subprocess_env_scrub(true);
    rules.set_script_caps(subprocess::parse_script_caps(r#"{"deploy.sh": 1}"#).unwrap());
    let bash = unrestricted_bash().with_permission_rules(Arc::new(rules));

    let first = bash
        .run(json!({"command":"echo deploy.sh ran"}), &context)
        .await;
    assert!(!first.is_error, "{}", first.content);
    assert!(first.content.contains("deploy.sh ran"), "{}", first.content);
    let logged = std::fs::read_to_string(&log_file).unwrap();
    assert!(logged.contains("wrapped:echo deploy.sh ran"), "{logged}");

    let second = bash
        .run(json!({"command":"echo ./deploy.sh again"}), &context)
        .await;
    assert!(second.is_error, "{second:?}");
    assert!(
        second.content.contains("Script invocation limit reached"),
        "{}",
        second.content
    );
}

#[tokio::test]
async fn bash_attaches_edit_diff_to_response_when_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let run_git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    std::fs::write(root.join("app.txt"), "before\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "init"]);

    let mut rules = PermissionRules::default();
    rules.set_bash_edit_diff_enabled(true);
    let bash = unrestricted_bash().with_permission_rules(Arc::new(rules));
    let out = bash
        .run(json!({"command":"printf 'after\\n' > app.txt"}), &cx(&root))
        .await;
    assert!(!out.is_error, "{}", out.content);
    let noa_code_core::ToolDisposition::Completed(Some(response)) = out.disposition else {
        panic!("expected Bash response");
    };
    let expected = root.join("app.txt").to_string_lossy().into_owned();
    assert_eq!(response["bashEditDiff"]["changedFiles"], json!([expected]));
}

#[tokio::test]
async fn bash_exposes_session_id_and_claude_pid_and_refuses_self_pkill() {
    let workspace = tempfile::tempdir().unwrap();
    let context = cx(workspace.path());
    let rules = Arc::new(PermissionRules::default());
    rules.shell_environment().session_id().set(Some("sess-one"));
    let bash = Bash::new(PermissionMode::Full, |_| true, ProtectedPaths::default())
        .with_permission_rules(rules.clone());
    let first = bash
        .run(
            json!({"command": "printf '%s|%s' \"$CLAUDE_CODE_SESSION_ID\" \"$CLAUDE_PID\""}),
            &context,
        )
        .await;
    assert!(!first.is_error, "{first:?}");
    assert_eq!(
        first.content.trim(),
        format!("exit: 0\nsess-one|{}", std::process::id())
    );

    rules.shell_environment().session_id().set(Some("sess-two"));
    let second = bash
        .run(
            json!({"command": "printf '%s' \"$CLAUDE_CODE_SESSION_ID\""}),
            &context,
        )
        .await;
    assert!(!second.is_error, "{second:?}");
    assert_eq!(second.content.trim(), "exit: 0\nsess-two");

    #[cfg(target_os = "linux")]
    {
        let comm = std::fs::read_to_string("/proc/self/comm")
            .unwrap()
            .trim()
            .to_owned();
        let refused = bash
            .run(json!({"command": format!("pkill -f {comm}")}), &context)
            .await;
        assert!(refused.is_error, "{refused:?}");
        assert!(
            refused
                .content
                .contains("pkill: refusing to run — this pattern matches the Claude CLI process"),
            "{}",
            refused.content
        );
        assert!(
            refused
                .content
                .contains(&format!("(PID {})", std::process::id())),
            "{}",
            refused.content
        );
        assert!(check_pkill_self(&format!("pkill -P $$ {comm}"), std::process::id()).is_none());
    }
}

#[tokio::test]
async fn even_more_dangerously_skip_permissions_bypasses_critical_removal_only_in_bypass_mode() {
    let workspace = tempfile::tempdir().unwrap();
    let context = cx(workspace.path());
    let rules = Arc::new(PermissionRules::default());
    rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let bash = Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    )
    .with_permission_rules(rules.clone());
    let command = "rm -rf /tmp/nonexistent-noa-code-critical-check-target/..";
    let blocked = bash.run(json!({"command": command}), &context).await;
    assert!(blocked.is_error, "{blocked:?}");

    rules.set_skip_critical_removal_in_bypass(true);
    assert!(bash.skips_critical_removal("Bash", "rm -rf /"));

    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    assert!(!bash.skips_critical_removal("Bash", "rm -rf /"));
}
