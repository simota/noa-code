use clap::Parser;

use super::*;
use crate::settings;

#[tokio::test]
async fn managed_policy_reports_environment_plugins_and_applies_drop_in_overrides() {
    let directory = noa_code_tools::tempdir().unwrap();
    let fragments = directory.path().join("managed-settings.d");
    std::fs::create_dir(&fragments).unwrap();
    std::fs::write(
        directory.path().join("managed-settings.json"),
        r#"{"disableSideloadFlags":[]}"#,
    )
    .unwrap();
    let arguments = Arguments::try_parse_from(["noa-code"]).unwrap();
    let roots = vec![directory.path().join("plugin")];
    let policy = settings::managed::PluginPolicy::read(directory.path()).unwrap();
    let error = arguments
        .prepare_sideloads(&policy, roots.clone())
        .await
        .err()
        .expect("managed policy should reject the environment plugin path");
    assert!(error.contains("Unset CLAUDE_CODE_PLUGIN_DIRS"));
    std::fs::write(
        fragments.join("10-unlock.json"),
        r#"{"disableSideloadFlags":"false"}"#,
    )
    .unwrap();
    let policy = settings::managed::PluginPolicy::read(directory.path()).unwrap();
    let sideloads = arguments
        .prepare_sideloads(&policy, roots.clone())
        .await
        .unwrap();
    assert_eq!(sideloads.plugins, roots);
}
