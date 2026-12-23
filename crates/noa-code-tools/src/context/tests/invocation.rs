use super::*;

#[tokio::test]
async fn native_skill_aliases_and_invocation_metadata_apply_to_the_correct_caller() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let author = cwd.join(".claude/skills/fix-issue");
    let knowledge = cwd.join(".claude/skills/background");
    std::fs::create_dir_all(&author).unwrap();
    std::fs::create_dir_all(&knowledge).unwrap();
    std::fs::write(
        author.join("SKILL.md"),
        "---\r\nname: fix\r\ndescription: Fix one issue\r\ndisable-model-invocation: true\r\n---\r\nFix $ARGUMENTS using $0 and $ARGUMENTS[1].",
    ).unwrap();
    std::fs::write(
        knowledge.join("SKILL.md"),
        "---\nuser-invocable: false\ndescription: Internal conventions\n---\nUse $ARGUMENTS.",
    )
    .unwrap();
    let files = ContextFiles::new(&cwd, &[], "skills");
    assert_eq!(
        files.skills().collect::<Vec<_>>(),
        [("fix".into(), "Fix one issue".into())]
    );
    for name in ["fix", "fix-issue"] {
        assert_eq!(
            files.render_skill(name, "42 branch").unwrap().as_deref(),
            Some("Fix 42 branch using 42 and branch.")
        );
    }
    assert!(files.render_skill("background", "").is_err());
    assert!(
        files
            .summary()
            .contains("skill:background — Internal conventions")
    );
    assert!(!files.summary().contains("skill:fix"));
    let cx = ToolContext { cwd };
    assert!(files.run(json!({"name":"skill:fix"}), &cx).await.is_error);
    assert_eq!(
        files
            .run(json!({"name":"skill:background","arguments":"naming"}), &cx)
            .await,
        ToolOutput::ok("Use naming.").with_invoked_skill("background")
    );
}

#[tokio::test]
async fn canonical_skill_uses_claude_input_and_hides_manual_only_skills() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    for (name, body) in [
        (
            "inspect",
            "---\ndescription: Inspect the fixture\n---\nInspect $0 with $1.",
        ),
        (
            "publish",
            "---\ndisable-model-invocation: true\n---\nThis must not reach the model.",
        ),
    ] {
        let dir = cwd.join(".claude/skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), body).unwrap();
    }
    let context = ContextFiles::new(&cwd, &[], "skills");
    let tool = context.skill_tool();
    let spec = tool.spec();
    assert_eq!(spec.name, "Skill");
    assert_eq!(spec.input_schema["required"], json!(["skill"]));
    assert!(spec.description.contains("inspect"));
    assert!(!spec.description.contains("publish"));
    let cx = ToolContext { cwd };
    assert_eq!(
        tool.run(json!({"skill":"inspect","args":"cache detail"}), &cx)
            .await,
        ToolOutput::ok("Inspect cache with detail.")
            .with_invoked_skill("inspect")
            .with_response(json!({
                "success":true,"commandName":"inspect","status":"inline"
            }))
    );
    let denied = tool.run(json!({"skill":"publish"}), &cx).await;
    assert_eq!(
        denied,
        ToolOutput::rejected("Skill invocation is disabled.")
    );
    assert!(
        tool.run(json!({"skill":"inspect","arguments":"bad field"}), &cx)
            .await
            .is_error
    );
}

#[tokio::test]
async fn forked_skill_invokes_the_configured_agent_without_returning_its_body() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let dir = cwd.join(".claude/skills/inspect");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("SKILL.md");
    std::fs::write(
        &path,
        "---\nname: investigate\ncontext: 'fork' # isolated\nagent: Explore\nbackground: OFF\nmodel: sonnet\neffort: low\ndisallowed-tools: [Grep, Bash]\n---\nInspect $0 and $ARGUMENTS[1].",
    )
    .unwrap();
    let files = ContextFiles::new(&cwd, &[], "skills");
    let cx = ToolContext { cwd: cwd.clone() };
    let request = json!({"name":"skill:investigate","arguments":"first second"});
    let unbound = files.run(request.clone(), &cx).await;
    assert!(unbound.is_error);
    assert!(!unbound.content.contains("Inspect"));
    let files = files.with_fork_handler(move |skill, invocation_cwd| {
        assert_eq!(invocation_cwd, cwd);
        assert_eq!(skill.origin, SkillOrigin::File(path.clone()));
        assert_eq!(skill.name, "investigate");
        assert_eq!(skill.agent, "Explore");
        assert_eq!(skill.body, "Inspect first and second.");
        assert!(!skill.background);
        assert_eq!(skill.model.as_deref(), Some("sonnet"));
        assert_eq!(skill.effort.as_deref(), Some("low"));
        assert_eq!(skill.disallowed_tools, ["Grep", "Bash"]);
        Box::pin(async { ToolOutput::ok("Isolated report") })
    });
    assert_eq!(
        files.run(request, &cx).await,
        ToolOutput::ok("Isolated report")
    );
    let Some(SkillContent::Fork(skill)) = files
        .prepare_skill("inspect", Some("third fourth"))
        .unwrap()
    else {
        panic!("expected the folder-name alias to resolve to the fork");
    };
    assert_eq!(skill.body, "Inspect third and fourth.");
}
