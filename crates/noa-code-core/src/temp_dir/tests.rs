use super::*;

#[test]
fn internal_temp_dir_appends_claude_uid_and_shortens_long_sandbox_paths() {
    let base = std::env::temp_dir().join(format!("noa-tmpdir-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let dir = internal_temp_dir_for(Some(&base));
    let expected_name = format!("claude-{}", effective_uid());
    assert_eq!(dir, base.join(&expected_name));
    assert!(dir.is_dir());

    let long_root = base.join("a".repeat(90));
    let sandbox_dir = sandbox_temp_dir_for(Some(&long_root)).unwrap();
    assert_eq!(sandbox_dir, std::env::temp_dir().join(&expected_name));
    let _ = std::fs::remove_dir_all(&base);
}
