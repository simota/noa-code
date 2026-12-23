use noa_code_agent::InstructionSources;
use noa_code_tools::{PermissionMode, ProtectedPaths};
use serde_json::json;

use super::*;
use crate::{settings::PROMPT_SUGGESTION_ENABLED, tui::notification_channel::NotificationChannel};

#[tokio::test]
async fn verbose_config_updates_a_running_session_and_respects_the_launch_flag() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let settings = Settings::default();
    let live = settings.verbose_output(false);
    let forced = settings.verbose_output(true);
    let mut controls = Controls::new(&settings, Some(&user), true, None, true);
    assert!(!live.enabled());
    assert!(forced.enabled());

    assert_eq!(
        controls
            .apply_settings("verbose=true", async |_| unreachable!())
            .await,
        "Set Verbose output to true"
    );
    assert!(live.enabled());

    assert_eq!(
        controls
            .apply_settings("verbose=false", async |_| unreachable!())
            .await,
        "Set Verbose output to false"
    );
    assert!(!live.enabled());
    assert!(forced.enabled());
}

#[tokio::test]
async fn session_recap_config_updates_the_saved_and_live_preference() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let settings = Settings::default();
    let mut controls = Controls::new(&settings, Some(&user), true, None, true);
    assert_eq!(settings.away_summary_preference(), (true, false));
    assert_eq!(
        controls
            .apply_settings("awaySummaryEnabled=false", async |_| unreachable!())
            .await,
        "Set Session recap to false"
    );
    assert_eq!(settings.away_summary_preference(), (false, false));
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(user.join("settings.json")).unwrap()).unwrap();
    assert_eq!(value["awaySummaryEnabled"], false);
}

#[tokio::test]
async fn prompt_suggestion_config_updates_the_saved_and_live_preference() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let layer = json!({"env":{"CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION":""}});
    let settings = Settings::load(
        root.path(),
        Some(&user),
        InstructionSources::ALL,
        Some(("--settings".into(), layer.as_object().unwrap().clone())),
    )
    .unwrap();
    let mut controls = Controls::new(&settings, Some(&user), true, None, true);
    assert_eq!(settings.prompt_suggestion_preference(), (false, false));
    for enabled in [true, false] {
        let setting = format!("promptSuggestionEnabled={enabled}");
        assert_eq!(
            controls
                .apply_settings(&setting, async |_| unreachable!())
                .await,
            format!("Set Prompt suggestions to {enabled}")
        );
        assert_eq!(settings.prompt_suggestion_preference(), (enabled, false));
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(user.join("settings.json")).unwrap()).unwrap();
        assert_eq!(value[PROMPT_SUGGESTION_ENABLED], enabled);
    }
}

#[tokio::test]
async fn notification_preference_updates_the_terminal_after_a_successful_save() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let settings = Settings::default();
    let notifications = PermissionNotifications::new(
        settings.directories.clone(),
        root.path().to_owned(),
        NotificationChannel::None,
    );
    let mut controls = Controls::new(&settings, Some(&user), true, None, true)
        .with_notifications(Some(&notifications));
    assert_eq!(
        controls
            .apply_settings(
                "preferredNotifChannel=terminal_bell",
                async |_| unreachable!()
            )
            .await,
        "Set Local notifications to Terminal bell"
    );
    assert!(notifications.channel() == NotificationChannel::Bell);
    assert_eq!(settings.notification_preference().0, "terminal_bell");

    assert_eq!(
        controls
            .apply_settings("preferredNotifChannel=invalid", async |_| unreachable!())
            .await,
        "Unknown notification channel \"invalid\". Run /config to see the available channels."
    );
    assert!(notifications.channel() == NotificationChannel::Bell);
    let saved = std::fs::read(user.join("settings.json")).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(value["preferredNotifChannel"], "terminal_bell");

    std::fs::remove_file(user.join("settings.json")).unwrap();
    std::fs::create_dir(user.join("settings.json")).unwrap();
    let report = controls
        .apply_settings(
            "preferredNotifChannel=notifications_disabled",
            async |_| unreachable!(),
        )
        .await;
    assert!(
        report.starts_with("Cannot save Local notifications:"),
        "{report}"
    );
    assert!(notifications.channel() == NotificationChannel::Bell);
    assert_eq!(settings.notification_preference().0, "terminal_bell");
}

#[tokio::test]
async fn plan_classifier_can_be_toggled_in_config() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let managed = root.path().join("managed");
    let settings = Settings::load_with_managed(
        root.path(),
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    let mut controls = Controls::new(&settings, Some(&user), true, None, true);
    assert!(settings.plan_auto_mode_preference().0);
    assert_eq!(
        controls
            .apply_settings("useAutoModeDuringPlan=false", async |_| unreachable!())
            .await,
        "Set Use auto mode during plan to false"
    );
    assert!(!settings.plan_auto_mode_preference().0);
    let reloaded = Settings::load_with_managed(
        root.path(),
        Some(&user),
        InstructionSources::ALL,
        None,
        &managed,
    )
    .unwrap();
    assert!(!reloaded.plan_auto_mode_preference().0);
    assert_eq!(
        controls
            .apply_settings("useAutoModeDuringPlan=true", async |_| unreachable!())
            .await,
        "Set Use auto mode during plan to true"
    );
    assert!(settings.plan_auto_mode_preference().0);
}

#[tokio::test]
async fn idle_compaction_preference_updates_the_active_hour_cache_session() {
    let root = noa_code_tools::tempdir().unwrap();
    let user = root.path().join("user");
    let layer = json!({
        "promptCacheTtl":"1h",
        "env":{"CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS":"12000"}
    });
    let settings = Settings::load(
        root.path(),
        Some(&user),
        InstructionSources::ALL,
        Some(("--settings".into(), layer.as_object().unwrap().clone())),
    )
    .unwrap();
    let mut controls = Controls::new(&settings, Some(&user), true, None, true);
    assert_eq!(controls.idle_compaction_threshold(), Some(100_000));
    assert_eq!(
        controls
            .apply_settings("idleCompaction=false", async |_| unreachable!())
            .await,
        "Set Idle compaction to false"
    );
    assert_eq!(controls.idle_compaction_threshold(), None);
    let file = std::fs::read(user.join("settings.json")).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&file).unwrap();
    assert_eq!(saved["idleCompaction"], false);
    assert_eq!(
        controls
            .apply_settings("idleCompaction=true", async |_| unreachable!())
            .await,
        "Set Idle compaction to true"
    );
    assert_eq!(controls.idle_compaction_threshold(), Some(100_000));
}

#[tokio::test]
async fn thinking_preference_is_saved_and_applies_according_to_session_precedence() {
    use crate::model_controls;

    for (use_personal, always_on, expect_thinking) in [
        (true, None, false),
        (false, None, true),
        (true, Some(true), true),
    ] {
        let root = noa_code_tools::tempdir().unwrap();
        let user = root.path().join("user");
        let sources = InstructionSources {
            user: use_personal,
            ..InstructionSources::ALL
        };
        let mut layer = json!({"env":{"MAX_THINKING_TOKENS":""}});
        if let Some(enabled) = always_on {
            layer["alwaysThinkingEnabled"] = json!(enabled);
        }
        let settings = Settings::load(
            root.path(),
            Some(&user),
            sources,
            Some(("--settings".into(), layer.as_object().unwrap().clone())),
        )
        .unwrap();
        let mut controls = Controls::new(&settings, Some(&user), use_personal, None, true);
        let model = model_controls::Controls::new(&settings, None, None, None);
        assert!(model.thinking().enabled());
        assert_eq!(
            controls
                .apply_settings("thinking=off", async |_| unreachable!())
                .await,
            "Set Thinking mode to false"
        );
        assert_eq!(model.thinking().enabled(), expect_thinking);
        let path = user.join("settings.json");
        let original = std::fs::read(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&original).unwrap();
        assert_eq!(saved["alwaysThinkingEnabled"], false);
        model.set_session_thinking(true);
        assert!(model.thinking().enabled());
        assert_eq!(std::fs::read(path).unwrap(), original);
    }
}

#[tokio::test]
async fn auto_compact_changes_shared_preferences_only_when_personal_settings_apply() {
    for (use_personal, launch, expected) in [
        (true, None, false),
        (false, None, true),
        (true, Some(true), true),
    ] {
        let root = noa_code_tools::tempdir().unwrap();
        let user = root.path().join("user");
        let sources = InstructionSources {
            user: use_personal,
            ..InstructionSources::ALL
        };
        let launch = launch.map(|enabled| {
            let layer = json!({"autoCompactEnabled": enabled});
            ("--settings".into(), layer.as_object().unwrap().clone())
        });
        let settings = Settings::load(root.path(), Some(&user), sources, launch).unwrap();
        let subagent_settings = settings.clone();
        let mut controls = Controls::new(&settings, Some(&user), use_personal, None, true);
        assert!(
            controls
                .apply_settings("--help", async |_| unreachable!())
                .await
                .contains("autoCompact=true|false")
        );
        assert!(!user.join("settings.json").exists());
        assert_eq!(
            controls
                .apply_settings("AUTOCOMPACT=off", async |_| unreachable!())
                .await,
            "Set Auto-compact to false"
        );
        assert_eq!(subagent_settings.auto_compaction_preference().0, expected);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(user.join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["autoCompactEnabled"], false);
    }
}

#[tokio::test]
async fn saving_the_personal_preference_changes_the_active_store_unless_launch_overrides_it() {
    for launch_override in [None, Some(false)] {
        let root = noa_code_tools::tempdir().unwrap();
        let user = root.path().join("user");
        let mut layer = json!({"env":{"CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING":"0"}});
        if let Some(enabled) = launch_override {
            layer["fileCheckpointingEnabled"] = json!(enabled);
        }
        let settings = Settings::load(
            root.path(),
            Some(&user),
            InstructionSources::ALL,
            Some(("--settings".into(), layer.as_object().unwrap().clone())),
        )
        .unwrap();
        let store = FileCheckpoints::new(
            root.path().join("checkpoints"),
            root.path().to_owned(),
            settings.permissions.clone(),
            PermissionMode::WorkspaceWrite,
            ProtectedPaths::default(),
        );
        let mut controls = Controls::new(&settings, Some(&user), true, Some(store), true);
        assert_eq!(controls.store().is_some(), launch_override.is_none());
        assert_eq!(
            controls
                .apply_settings("checkpoints=false", async |_| unreachable!())
                .await,
            "Set Rewind code (checkpoints) to false"
        );
        assert!(controls.store().is_none());
        assert_eq!(
            controls
                .apply_settings("checkpoints=true", async |_| unreachable!())
                .await,
            "Set Rewind code (checkpoints) to true"
        );
        assert_eq!(controls.store().is_some(), launch_override.is_none());
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(user.join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["fileCheckpointingEnabled"], true);
    }
}
