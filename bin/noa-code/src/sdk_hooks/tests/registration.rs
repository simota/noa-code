use super::*;

#[test]
fn sdk_callback_registration_uses_wire_timeout_and_failure_defaults() {
    let hooks = Hooks::parse(&json!({
        "PreModelSwitch":[
            {"hookCallbackIds":[""],"timeout":0,"onFailure":null},
            {"hookCallbackIds":["interactive"],"timeout":"0.25","onFailure":"continue"},
            {"hookCallbackIds":["unknown-policy"],"timeout":true,"onFailure":false},
            {"hookCallbackIds":["expired"],"timeout":-1},
            {"hookCallbackIds":["unparseable"],"timeout":"later"}
        ],
        "PostModelSwitch":[{"hookCallbackIds":["post"]}]
    }))
    .unwrap();
    let defaults = &hooks.pre_model_switch[0];
    assert_eq!(defaults.id, "");
    assert_eq!(defaults.timeout, Duration::from_secs(30));
    assert!(!defaults.block_on_failure);
    assert_eq!(
        hooks.pre_model_switch[1].timeout,
        Duration::from_millis(250)
    );
    assert!(!hooks.pre_model_switch[1].block_on_failure);
    assert_eq!(hooks.pre_model_switch[2].timeout, Duration::from_secs(1));
    assert!(hooks.pre_model_switch[2].block_on_failure);
    assert_eq!(hooks.pre_model_switch[3].timeout, Duration::from_millis(1));
    assert_eq!(hooks.pre_model_switch[4].timeout, Duration::from_millis(1));
    assert_eq!(hooks.post_model_switch[0].timeout, Duration::from_secs(30));
}

#[test]
fn sdk_accepts_permission_denied_for_auto_mode_callbacks() {
    let hooks = Hooks::parse(&json!({"PermissionDenied":[{
        "matcher":"Bash","hookCallbackIds":["log-denial"]
    }]}));
    assert!(
        hooks.is_ok(),
        "PermissionDenied callback registration failed"
    );
}
