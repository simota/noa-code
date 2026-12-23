use super::*;

#[test]
fn disable_explore_plan_agents_removes_builtins_but_keeps_custom_agents() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let rules = Arc::new(PermissionRules::default());

    let default_catalog = Catalog::new(
        cwd.to_path_buf(),
        None,
        true,
        BTreeMap::new(),
        true,
        true,
        rules.clone(),
    );
    let default_defs = default_catalog.refresh(&[]);
    assert!(default_defs.contains_key("Explore"));
    assert!(default_defs.contains_key("Plan"));
    assert!(default_defs.contains_key("general-purpose"));

    let disabled_catalog = Catalog::new(
        cwd.to_path_buf(),
        None,
        true,
        BTreeMap::new(),
        true,
        true,
        rules.clone(),
    )
    .with_explore_plan_disabled(true);
    let disabled_defs = disabled_catalog.refresh(&[]);
    assert!(!disabled_defs.contains_key("Explore"));
    assert!(!disabled_defs.contains_key("Plan"));
    assert!(disabled_defs.contains_key("general-purpose"));

    let agents_dir = cwd.join(".claude/agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("Explore.md"),
        "---\nname: Explore\ndescription: Custom explore agent\n---\nCustom explore prompt.\n",
    )
    .unwrap();
    let custom_defs = disabled_catalog.refresh(&[]);
    assert!(custom_defs.contains_key("Explore"));
    assert_eq!(custom_defs["Explore"].description, "Custom explore agent");
    assert!(!custom_defs.contains_key("Plan"));
}
