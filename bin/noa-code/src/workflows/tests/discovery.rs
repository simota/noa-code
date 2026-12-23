use super::*;

#[test]
fn workflow_catalog_discovers_precedence_and_blocks_symlinks() {
    let base = std::env::temp_dir().join(format!("noa-code-wf-catalog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let repo = base.join("repo");
    let sub = repo.join("pkg");
    let user = base.join("user");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(sub.join(".claude/workflows")).unwrap();
    std::fs::create_dir_all(user.join("workflows")).unwrap();

    let personal_script =
        "export const meta = { name: 'audit', description: 'personal audit' }\nreturn 1;\n";
    let project_script =
        "export const meta = { name: 'audit', description: 'project audit' }\nreturn 2;\n";
    let bad_script =
        "const x = 'bad'; export const meta = { name: x, description: 'non-literal' }\n";
    std::fs::write(user.join("workflows/audit.js"), personal_script).unwrap();
    std::fs::write(sub.join(".claude/workflows/audit.js"), project_script).unwrap();
    std::fs::write(sub.join(".claude/workflows/bad.js"), bad_script).unwrap();

    let found = catalog::discover_workflows(&sub, Some(&user), &[], true);
    assert!(found.iter().any(|w| w.command_name == "deep-research"));
    let audit = found.iter().find(|w| w.command_name == "audit").unwrap();
    assert_eq!(audit.meta.description, "project audit");
    assert!(!found.iter().any(|w| w.command_name == "bad"));

    let saved = catalog::save_workflow(
        catalog::SaveLocation::Project,
        &sub,
        Some(&user),
        "saved-flow",
        project_script,
    )
    .unwrap();
    assert_eq!(saved, sub.join(".claude/workflows/saved-flow.js"));

    #[cfg(unix)]
    {
        let link_target = base.join("outside.js");
        std::fs::write(&link_target, project_script).unwrap();
        std::os::unix::fs::symlink(&link_target, sub.join(".claude/workflows/link.js")).unwrap();
        let err = catalog::save_workflow(
            catalog::SaveLocation::Project,
            &sub,
            Some(&user),
            "link",
            project_script,
        )
        .unwrap_err();
        assert!(err.contains("symlink"), "{err}");
    }

    let _ = std::fs::remove_dir_all(&base);
}
