use std::fs;

use noa_code_tools::PermissionRules;
use serde_json::json;

use super::git_marketplace_document;

#[test]
fn git_marketplace_manifest_pin_is_relative_and_stays_inside_the_checkout() {
    let directory = noa_code_tools::tempdir().unwrap();
    let checkout = directory.path().join("checkout");
    let nested = checkout.join("nested");
    let manifest = nested.join(".claude-plugin/custom.json");
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    fs::write(&manifest, r#"{"name":"fixture","plugins":[]}"#).unwrap();
    let outside = directory.path().join("outside.json");
    fs::copy(&manifest, &outside).unwrap();
    std::os::unix::fs::symlink(outside, checkout.join("linked.json")).unwrap();
    let rules = PermissionRules::default();

    let (root, document) = git_marketplace_document(
        &checkout,
        &json!({"path":"nested/.claude-plugin/custom.json"}),
        &rules,
    )
    .unwrap();
    assert_eq!(root, nested);
    assert_eq!(document["name"], "fixture");
    assert!(git_marketplace_document(&checkout, &json!({"path":"linked.json"}), &rules).is_err());
    assert!(
        git_marketplace_document(&checkout, &json!({"path":"../outside.json"}), &rules).is_err()
    );
}
