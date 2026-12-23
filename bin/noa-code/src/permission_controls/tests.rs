use super::*;
use std::path::Path;
use std::sync::Arc;

use noa_code_core::PlanUpdate;
use noa_code_tools::{ClaudePermissionMode, PermissionMode, PermissionRules, PlanFile};
use serde_json::json;

use crate::tui;

#[test]
fn doctor_auto_default_respects_managed_modes_and_disabled_auto() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    std::fs::create_dir(&user).unwrap();
    std::fs::create_dir(&managed).unwrap();
    for policy in [
        json!({"permissions":{"defaultMode":"default"}}),
        json!({"permissions":{"disableAutoMode":"disable"}}),
    ] {
        std::fs::write(managed.join("managed-settings.json"), policy.to_string()).unwrap();
        let settings = crate::settings::Settings::load_with_managed(
            cwd,
            Some(&user),
            noa_code_agent::InstructionSources::ALL,
            None,
            &managed,
        )
        .unwrap();
        let controls = Controls::new(
            settings.permissions.clone(),
            PermissionMode::WorkspaceWrite,
            "default",
            false,
            (false, false),
            Arc::default(),
            Vec::new(),
        )
        .with_permission_files(settings.permission_files.clone(), Vec::new())
        .with_auto_mode(&settings, Some(&user));
        crate::doctor::offer_auto_default(
            &controls,
            |_| true,
            |_| {
                panic!("managed settings make the personal default unavailable");
            },
        );
        assert!(
            controls
                .save_auto_default(&user.join("settings.json"), None)
                .is_err()
        );
        assert!(!user.join("settings.json").exists());
    }
}

fn planning_controls(start: &'static str, bypass: bool, auto: bool) -> Controls {
    let mut rules = PermissionRules::default();
    if !auto {
        let cwd = Path::new("/workspace");
        rules
            .add_settings(
                cwd,
                cwd,
                false,
                json!({"permissions":{"disableAutoMode":"disable"}})
                    .as_object()
                    .unwrap(),
            )
            .unwrap();
    }
    let controls = Controls::new(
        Arc::new(rules),
        PermissionMode::WorkspaceWrite,
        start,
        bypass,
        (false, false),
        Arc::default(),
        Vec::new(),
    )
    .with_plan_file(Arc::new(PlanFile::default()), true);
    controls
        .restore_session(
            Some(ClaudePermissionMode::Plan),
            Some("Review the fixture."),
        )
        .unwrap();
    controls
}

#[test]
fn plan_approval_uses_auto_when_available_and_preserves_the_manual_choice() {
    let controls = planning_controls("default", false, true);
    let approval = controls
        .review_plan(false, &mut |_| Ok(()), |text, label, clear, _| {
            assert_eq!(text, "Review the fixture.");
            assert_eq!(label, "continue in Auto mode");
            assert!(clear);
            Ok(tui::PlanChoice::Fast)
        })
        .unwrap();
    assert_eq!(controls.active_mode(), Some(ClaudePermissionMode::Auto));
    assert!(
        matches!(approval.plan_update.as_deref(), Some(PlanUpdate::Approved(plan))
            if plan.permission_mode == "auto" && plan.text == "Review the fixture.")
    );
    controls
        .restore_session(
            Some(ClaudePermissionMode::Plan),
            Some("Review the fixture."),
        )
        .unwrap();
    let manual = controls
        .review_plan(false, &mut |_| Ok(()), |_, _, _, _| {
            Ok(tui::PlanChoice::Manual)
        })
        .unwrap();
    assert_eq!(controls.active_mode(), Some(ClaudePermissionMode::Manual));
    assert!(
        matches!(manual.plan_update.as_deref(), Some(PlanUpdate::Approved(plan))
            if plan.permission_mode == "default" && plan.text == "Review the fixture.")
    );
}

#[test]
fn plan_approval_with_context_clear_records_the_selected_mode_and_the_plan() {
    for (start, bypass, allowed, label, expected) in [
        (
            "default",
            true,
            true,
            "continue in Auto mode",
            ClaudePermissionMode::Auto,
        ),
        (
            "bypassPermissions",
            true,
            true,
            "use bypass permissions",
            ClaudePermissionMode::BypassPermissions,
        ),
        (
            "default",
            false,
            false,
            "automatically accept edits",
            ClaudePermissionMode::AcceptEdits,
        ),
    ] {
        let controls = planning_controls(start, bypass, allowed);
        let approval = controls
            .review_plan(false, &mut |_| Ok(()), |_, available, clear, _| {
                assert_eq!(available, label);
                assert!(clear);
                Ok(tui::PlanChoice::ClearContext)
            })
            .unwrap();
        assert_eq!(controls.active_mode(), Some(expected));
        let Some(PlanUpdate::Reset(plan)) = approval.plan_update.as_deref() else {
            panic!("expected approved plan with a fresh context");
        };
        assert_eq!(plan.permission_mode, expected.name());
        assert_eq!(plan.text, "Review the fixture.");
    }
}
