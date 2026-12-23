use super::*;

#[test]
fn a_subagent_preloads_the_first_32_distinct_available_skill_names() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let skills = cwd.join(".claude/skills");
    let mut names = Vec::new();
    for (name, text) in [
        (
            "disabled",
            "---\ndisable-model-invocation: true\n---\nDisabled body",
        ),
        ("hidden", "---\nuser-invocable: false\n---\nPreloaded body"),
    ] {
        let directory = skills.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("SKILL.md"), text).unwrap();
        names.push(name.to_owned());
    }
    names.extend(["hidden".into(), "missing".into()]);
    for id in 0..31 {
        let name = format!("skill-{id}");
        let directory = skills.join(&name);
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("SKILL.md"), format!("Body for skill {id}")).unwrap();
        names.push(name);
    }
    let context = ContextFiles::new(&cwd, &[], "skills");
    let prompt = context.preload_skills(&names);
    assert!(!prompt.contains("Disabled body"));
    assert_eq!(prompt.matches("Preloaded body").count(), 1);
    assert!(prompt.contains("### Skill: skill-28\n\nBody for skill 28"));
    assert!(!prompt.contains("Body for skill 29"));
    assert!(!prompt.contains("### Skill: missing"));
}

#[test]
fn skill_listing_enforces_max_desc_chars_and_char_budget_while_keeping_names() {
    let workspace = crate::tempdir().unwrap();
    let root = workspace.path();
    for (name, desc) in [
        ("alpha", "a".repeat(2_000)),
        ("beta", "b".repeat(200)),
        ("gamma", "c".repeat(200)),
    ] {
        let dir = root.join(".claude/skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\nBody for {name}\n"),
        )
        .unwrap();
    }
    let files = ContextFiles::with_skill_sources(root, &[], Some("skills"), None);
    let default_spec = files.skill_tool().spec().description;
    assert!(default_spec.contains(&"a".repeat(1_536)));
    assert!(!default_spec.contains(&"a".repeat(1_537)));

    files.set_skill_listing_limits(100, None);
    let capped_desc = files.skill_tool().spec().description;
    assert!(capped_desc.contains(&"a".repeat(100)));
    assert!(!capped_desc.contains(&"a".repeat(101)));

    files.set_skill_listing_limits(100, Some(140));
    let budgeted = files.skill_tool().spec().description;
    assert!(budgeted.contains("\n- alpha — "));
    assert!(budgeted.contains("\n- beta"));
    assert!(!budgeted.contains("\n- beta — "));
    assert!(budgeted.contains("\n- gamma"));
    assert!(!budgeted.contains("\n- gamma — "));
    let bytes: usize = files
        .model_skill_listing_bytes()
        .into_iter()
        .map(|(_, size)| size)
        .sum();
    assert!(
        bytes <= 145,
        "post-budget bytes should reflect cap: {bytes}"
    );
}
