use super::expansion::expand;
use super::shell::deferred_command;
use std::io::ErrorKind;

use noa_code_core::ToolContext;

use super::*;
use crate::context::SkillContent;
use crate::{Bash, ClaudePermissionMode, PermissionMode, ProtectedPaths, SkillPermissions};

#[tokio::test]
async fn auto_shell_injection_defers_reviewed_commands_and_preserves_denials() {
    struct Guard(std::sync::Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl SkillShellGuard for Guard {
        async fn check(&self, input: SkillShellInput<'_>) -> SkillShellDecision {
            self.0.lock().unwrap().push(input.command.to_owned());
            SkillShellDecision::Run
        }
    }

    let temporary = tempfile::tempdir().unwrap();
    let cwd = temporary.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join(".git")).unwrap();
    let folder = cwd.join(".claude/skills/check");
    std::fs::create_dir_all(&folder).unwrap();
    let mut rules = PermissionRules::default();
    let settings = serde_json::json!({"permissions":{
        "allow":["Bash(touch ordinary-marker)"],
        "ask":["Bash(touch ask-marker)"],
        "deny":["Bash(touch denied-marker)"]
    }});
    rules
        .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
        .unwrap();
    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    rules.set_classify_all_shell(true);
    let rules = Arc::new(rules);
    let cx = ToolContext { cwd: cwd.clone() };
    let bash = Bash::new(PermissionMode::Full, |_| false, ProtectedPaths::default())
        .with_permission_rules(rules.clone());
    let file = folder.join("SKILL.md");
    for (fork, trailing, succeeds) in [
        ("", "", true),
        ("context: fork\n", "", true),
        ("context: fork\nagent: general-purpose\n", "", false),
        ("", "Blocked: !`touch denied-marker`\n", false),
    ] {
        std::fs::write(
            &file,
            format!(
                "---\n{fork}allowed-tools: Bash(touch granted-marker)\n---\nGranted: !`touch granted-marker`\nOrdinary: !`touch ordinary-marker`\nAsk: !`touch ask-marker`\n{trailing}"
            ),
        ).unwrap();
        let files = super::super::ContextFiles::with_permission_rules(
            &cwd,
            &[],
            Some("skills"),
            None,
            rules.clone(),
        );
        let Some(SkillContent::Shell(shell)) = files.prepare_skill("check", Some("")).unwrap()
        else {
            panic!("expected a skill with shell commands");
        };
        let guard = Guard(Default::default());
        let result = shell
            .render(
                Some(&bash),
                false,
                &cx,
                Some(&guard),
                ("projectSettings", "user"),
            )
            .await;
        let marker = cwd.join("granted-marker");
        if succeeds {
            let body = match result.unwrap() {
                SkillContent::Inline { body, .. } => body,
                SkillContent::Fork(skill) => skill.body,
                SkillContent::Shell(_) => panic!("unexpanded skill"),
            };
            assert!(
                body.contains("Granted: (Bash completed with no output)"),
                "{body}"
            );
            for command in ["touch ordinary-marker", "touch ask-marker"] {
                assert!(body.contains(&deferred_command(command)), "{body}");
            }
            assert_eq!(guard.0.into_inner().unwrap(), ["touch granted-marker"]);
            std::fs::remove_file(marker).unwrap();
        } else {
            let Err(error) = result else {
                panic!("expected the invocation to stop")
            };
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            assert!(guard.0.into_inner().unwrap().is_empty());
            assert!(!marker.exists());
        }
        for marker in ["ordinary-marker", "ask-marker", "denied-marker"] {
            assert!(!cwd.join(marker).exists());
        }
    }
}

#[tokio::test]
async fn shell_injection_accepts_exit_one_only_for_recognized_final_commands() {
    let temporary = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: temporary.path().to_owned(),
    };
    std::fs::write(cx.cwd.join("fixture.txt"), "fixture\n").unwrap();
    let bash = Bash::new(PermissionMode::Full, |_| false, ProtectedPaths::default());
    for (command, expected) in [
        (
            "test -f missing",
            Ok("Before (Bash completed with no output)\nAfter"),
        ),
        (
            "[ -f missing ]",
            Ok("Before (Bash completed with no output)\nAfter"),
        ),
        (
            "printf kept; grep miss fixture.txt",
            Ok("Before kept\nAfter"),
        ),
        (
            "grep miss fixture.txt; false",
            Err("Shell command failed for pattern \"!`grep miss fixture.txt; false`\": "),
        ),
        (
            "LC_ALL=C grep miss missing.txt",
            Err(
                "Shell command failed for pattern \"!`LC_ALL=C grep miss missing.txt`\": [stderr]\ngrep: missing.txt: No such file or directory",
            ),
        ),
    ] {
        let document = format!("Before !`{command}`\nAfter");
        let (body, commands) = expand(&document, "", &cx.cwd, &cx.cwd, None);
        let shell = SkillShell {
            template: SkillContent::Inline {
                body,
                permissions: SkillPermissions::default(),
                effort: None,
                model: None,
            },
            commands,
            name: "sample".into(),
            explicit_fork_agent: false,
        };
        let rendered = shell
            .render(Some(&bash), false, &cx, None, ("userSettings", "user"))
            .await;
        let actual = rendered
            .and_then(SkillContent::inline)
            .map_err(|error| error.to_string());
        assert_eq!(
            actual.as_deref().map_err(String::as_str),
            expected,
            "{command}"
        );
    }
}

#[tokio::test]
async fn shell_injection_runs_approved_commands_together_and_renders_in_source_order() {
    let temporary = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: temporary.path().to_owned(),
    };
    let document = concat!(
        "!`until test -f fixture-ready; do sleep .02; done; printf first`\n",
        "!`touch fixture-ready; printf second`\n",
    );
    let (body, commands) = expand(document, "", &cx.cwd, &cx.cwd, None);
    let shell = SkillShell {
        template: SkillContent::Inline {
            body,
            permissions: SkillPermissions::default(),
            effort: None,
            model: None,
        },
        commands,
        name: "sample".into(),
        explicit_fork_agent: false,
    };
    let bash = Bash::new(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let rendered = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        shell.render(Some(&bash), false, &cx, None, ("userSettings", "user")),
    )
    .await
    .expect("the first command waits for the second")
    .unwrap();
    assert_eq!(rendered.inline().unwrap(), "first\nsecond\n");
}

#[tokio::test]
async fn shell_injection_runs_the_original_inline_and_fenced_commands_once() {
    let workspace = tempfile::tempdir().unwrap();
    let cx = ToolContext {
        cwd: workspace.path().to_owned(),
    };
    let body = "Inline: !`printf first`\n```!\nprintf '%s' '!`touch from-output`'\n```\nKEY=!`touch embedded`\n$ARGUMENTS\n";
    let (body, commands) = expand(body, "!`touch from-args`", &cx.cwd, &cx.cwd, None);
    let shell = SkillShell {
        template: SkillContent::Inline {
            body,
            permissions: SkillPermissions::default(),
            effort: None,
            model: None,
        },
        commands,
        name: "sample".into(),
        explicit_fork_agent: false,
    };
    let bash = Bash::new(PermissionMode::Full, |_| false, ProtectedPaths::default());
    let actual = shell
        .render(Some(&bash), false, &cx, None, ("userSettings", "user"))
        .await
        .unwrap()
        .inline()
        .unwrap();
    assert_eq!(
        actual,
        "Inline: first\n!`touch from-output`\nKEY=!`touch embedded`\n!`touch from-args`\n"
    );
    assert_eq!(std::fs::read_dir(&cx.cwd).unwrap().count(), 0);
}
