use std::fs;
use std::path::Path;
use std::time::Duration;

use noa_code_agent::InstructionSources;
use serde_json::json;

use crate::settings::global_config::legacy_global_settings;
use crate::settings::settings_files::read_override;
use crate::settings::*;

#[tokio::test]
async fn cross_session_inbound_preserves_precedence_and_reloads_saved_settings() {
    use crate::peer_messaging::Inbound;

    let root = noa_code_tools::tempdir().unwrap();
    let cwd = root.path();
    let user = cwd.join("config");
    let project = cwd.join(".claude");
    let managed = cwd.join("policy");
    for dir in [&user, &project, &managed] {
        std::fs::create_dir(dir).unwrap();
    }
    let personal = user.join("settings.json");
    let workspace = project.join("settings.json");
    let policy = managed.join("managed-settings.json");
    let load = |launch: Option<&str>| {
        Settings::load_with_managed(
            cwd,
            Some(&user),
            InstructionSources::ALL,
            launch.map(|mode| {
                (
                    "peer fixture".into(),
                    Map::from_iter([(CROSS_SESSION_INBOUND.into(), json!(mode))]),
                )
            }),
            &managed,
        )
        .unwrap()
    };
    std::fs::write(&workspace, r#"{"crossSessionInbound":"accept"}"#).unwrap();
    assert_eq!(load(None).cross_session_inbound(), (None, false));
    std::fs::write(&personal, r#"{"crossSessionInbound":"hold"}"#).unwrap();
    assert_eq!(
        load(None).cross_session_inbound(),
        (Some(Inbound::Hold), false)
    );
    assert_eq!(
        load(Some("accept")).cross_session_inbound(),
        (Some(Inbound::Accept), true)
    );
    std::fs::write(&policy, r#"{"crossSessionInbound":"refuse"}"#).unwrap();
    assert_eq!(
        load(Some("accept")).cross_session_inbound(),
        (Some(Inbound::Refuse), true)
    );
    std::fs::remove_file(&policy).unwrap();

    let settings = load(None);
    settings
        .save_cross_session_inbound(&user, Inbound::Accept)
        .unwrap();
    assert_eq!(
        settings.cross_session_inbound(),
        (Some(Inbound::Accept), false)
    );
    let _watch = settings.watch_config_changes(cwd, Some(&user), InstructionSources::ALL, None);
    std::fs::write(&workspace, r#"{"crossSessionInbound":"refuse"}"#).unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while settings.cross_session_inbound() != (Some(Inbound::Refuse), false) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    std::fs::remove_file(&workspace).unwrap();
    std::fs::write(&policy, r#"{"crossSessionInbound":"hold"}"#).unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while settings.cross_session_inbound() != (Some(Inbound::Hold), true) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn vim_insert_remaps_accept_only_personal_launch_and_managed_settings() {
    let root = noa_code_tools::tempdir().unwrap();
    let cwd = root.path();
    let project = cwd.join(".claude");
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    for directory in [&project, &user, &managed] {
        fs::create_dir(directory).unwrap();
    }
    fs::write(
        user.join("settings.json"),
        r#"{"vimInsertModeRemaps":{"jj":"<Esc>","bad":"<Esc>","xy":"<CR>"}}"#,
    )
    .unwrap();
    fs::write(
        project.join("settings.json"),
        r#"{"editorMode":"vim","vimInsertModeRemaps":{"qq":"<Esc>"}}"#,
    )
    .unwrap();
    fs::write(
        project.join("settings.local.json"),
        r#"{"vimInsertModeRemaps":{"ll":"<Esc>"}}"#,
    )
    .unwrap();
    fs::write(
        managed.join("managed-settings.json"),
        r#"{"vimInsertModeRemaps":{"kk":"<Esc>"}}"#,
    )
    .unwrap();
    let settings = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        Some(read_override(r#"{"vimInsertModeRemaps":{"fw":"<Esc>"}}"#.as_ref()).unwrap()),
        &managed,
    )
    .unwrap();
    let preferences = settings.vim_preferences();
    assert!(preferences.enabled());
    assert_eq!(
        preferences.insert_remaps,
        [['f', 'w'], ['j', 'j'], ['k', 'k']]
    );
}

#[test]
fn a_settings_file_notification_channel_overrides_the_legacy_global_preference() {
    let work = noa_code_tools::tempdir().unwrap();
    let cwd = work.path();
    let legacy = cwd.join(".claude.json");
    assert!(legacy_global_settings(&legacy).unwrap().is_empty());
    fs::write(&legacy, r#"{"preferredNotifChannel":"terminal_bell"}"#).unwrap();
    let mut settings = Settings {
        legacy_notification_channel:
            legacy_global_settings(&legacy).unwrap()["preferredNotifChannel"]
                .as_str()
                .map(str::to_owned),
        ..Settings::default()
    };
    assert_eq!(
        settings.notification_preference(),
        ("terminal_bell".into(), false)
    );
    settings
        .push(
            cwd,
            cwd,
            false,
            Map::from_iter([(
                "preferredNotifChannel".into(),
                json!("notifications_disabled"),
            )]),
            "test",
        )
        .unwrap();
    assert_eq!(
        settings.notification_preference(),
        ("notifications_disabled".into(), true)
    );
}

#[test]
fn max_prose_width_uses_the_highest_valid_whole_column_count() {
    let mut settings = Settings::default();
    assert_eq!(settings.max_prose_width(), None);
    settings.layers = [json!(80), json!(40.0), json!(39), json!(40.5), json!("100")]
        .into_iter()
        .map(|width| Map::from_iter([("maxProseWidth".into(), width)]))
        .collect();
    assert_eq!(settings.max_prose_width(), Some(40));
}

#[test]
fn spinner_verbs_cycle_between_turns_and_an_empty_replacement_restores_the_default() {
    let mut settings = Settings::default();
    let cwd = Path::new("/work");
    settings
        .push(
            cwd,
            cwd,
            false,
            json!({"spinnerVerbs":{"mode":"replace","verbs":["First", "Second"]},"prefersReducedMotion":true})
                .as_object()
                .unwrap()
                .clone(),
            "test",
        )
        .unwrap();
    let mut renderer = settings.terminal_renderer();
    for expected in ["First", "Second", "First"] {
        let start = renderer.start_working_verb();
        assert_eq!(
            renderer.working_verb(start, Duration::from_secs(30)),
            expected
        );
    }
    settings
        .push(
            cwd,
            cwd,
            false,
            json!({"spinnerVerbs":{"mode":"replace","verbs":[]}})
                .as_object()
                .unwrap()
                .clone(),
            "test",
        )
        .unwrap();
    let mut renderer = settings.terminal_renderer();
    let start = renderer.start_working_verb();
    assert_eq!(
        renderer.working_verb(start, Duration::from_secs(30)),
        "Working"
    );
}

#[test]
fn terminal_progress_preserves_layer_precedence_after_personal_changes() {
    let work = noa_code_tools::tempdir().unwrap();
    let cwd = work.path();
    let mut settings = Settings {
        legacy_terminal_progress: Some(false),
        ..Settings::default()
    };
    assert_eq!(settings.terminal_progress_preference(), (false, false));
    settings.save_terminal_progress(cwd, true).unwrap();
    assert_eq!(settings.terminal_progress_preference(), (true, false));
    settings
        .push(
            cwd,
            cwd,
            false,
            Map::from_iter([(TERMINAL_PROGRESS_BAR.into(), json!(false))]),
            "test",
        )
        .unwrap();
    assert_eq!(settings.terminal_progress_preference(), (false, true));
}

#[test]
fn copy_full_response_lives_in_the_global_config_and_not_in_settings_files() {
    let root = noa_code_tools::tempdir().unwrap();
    let cwd = Path::new("/work");
    let mut settings = Settings {
        focus_config: Some(root.path().join(".claude.json")),
        ..Settings::default()
    };
    let layer = json!({"copyFullResponse": true});
    settings
        .push(
            cwd,
            cwd,
            false,
            layer.as_object().unwrap().clone(),
            "personal",
        )
        .unwrap();
    assert!(!settings.copy_full_response());
    settings.save_copy_full_response(true).unwrap();
    assert!(settings.copy_full_response());
    let saved: Value =
        serde_json::from_slice(&std::fs::read(root.path().join(".claude.json")).unwrap()).unwrap();
    assert_eq!(saved["copyFullResponse"], json!(true));
    settings.save_copy_full_response(false).unwrap();
    assert!(!settings.copy_full_response());
}

#[test]
fn terminal_options_read_settings_env_and_display_keys_from_their_scopes() {
    let cwd = Path::new("/work");
    let mut settings = Settings::default();
    let personal = json!({
        "env": {"CLAUDE_AX_PREPARK_MS": "40", "CLAUDE_CODE_HIDE_CWD": "1"},
        "emojiCompletionEnabled": false,
    });
    settings
        .push(
            cwd,
            cwd,
            false,
            personal.as_object().unwrap().clone(),
            "user",
        )
        .unwrap();
    let project = json!({
        "env": {"CLAUDE_AX_PREPARK_MS": "900", "CLAUDE_CODE_ACCESSIBILITY": "1"},
        "syntaxHighlightingDisabled": true,
    });
    settings
        .push(
            cwd,
            cwd,
            true,
            project.as_object().unwrap().clone(),
            "project",
        )
        .unwrap();
    let options = settings.terminal_options();
    assert_eq!(options.prepark.as_millis(), 40);
    assert!(options.hide_cwd && options.accessibility);
    assert!(!options.emoji_completion);
    assert!(!options.code_highlighting && !options.diff_highlighting);
}

#[test]
fn spellcheck_is_read_from_user_settings_but_not_project_settings() {
    let cwd = Path::new("/work");
    let layer = json!({"spellcheck": {"enabled": true, "language": "en_GB"}});
    let mut project = Settings::default();
    project
        .push(
            cwd,
            cwd,
            true,
            layer.as_object().unwrap().clone(),
            "project",
        )
        .unwrap();
    assert!(project.spellcheck().is_none());
    let mut user = Settings::default();
    user.push(cwd, cwd, false, layer.as_object().unwrap().clone(), "user")
        .unwrap();
    assert!(user.spellcheck().is_some());
}

#[test]
fn time_zone_is_read_from_any_settings_file_with_the_latest_winning() {
    let cwd = Path::new("/work");
    let mut settings = Settings::default();
    assert_eq!(settings.time_zone(), None);
    for (zone, repo) in [("UTC", false), ("Europe/Dublin", true)] {
        let layer = json!({"timeZone": zone});
        settings
            .push(cwd, cwd, repo, layer.as_object().unwrap().clone(), "layer")
            .unwrap();
    }
    assert_eq!(settings.time_zone(), Some("Europe/Dublin"));
}

#[test]
fn plans_directory_invalid_final_settings_use_the_default_location() {
    for path in ["/absolute", "../outside", "docs\\plans", "name\nnew-line"] {
        let settings = Settings {
            layers: vec![
                json!({"plansDirectory":"old"}).as_object().unwrap().clone(),
                json!({"plansDirectory":path}).as_object().unwrap().clone(),
            ],
            ..Settings::default()
        };
        assert!(settings.plans_directory(Path::new("/work")).is_none());
    }
}

#[test]
fn the_plan_context_reset_option_defaults_off_and_uses_the_highest_boolean_setting() {
    let mut settings = Settings::default();
    assert!(!settings.show_clear_context_on_plan_accept());
    settings.layers = [
        json!({"showClearContextOnPlanAccept": true}),
        json!({"showClearContextOnPlanAccept": "false"}),
    ]
    .map(|layer| layer.as_object().unwrap().clone())
    .into();
    assert!(settings.show_clear_context_on_plan_accept());
    settings.layers.push(
        json!({"showClearContextOnPlanAccept": false})
            .as_object()
            .unwrap()
            .clone(),
    );
    assert!(!settings.show_clear_context_on_plan_accept());
}
