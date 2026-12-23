use std::fs;
use std::sync::Arc;

use noa_code_core::ToolContext;
use serde_json::json;

use super::*;
use crate::PermissionRules;

#[test]
fn marketplace_fields_extend_components_and_preserve_manifest_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    fs::create_dir(root.join(".claude-plugin")).unwrap();
    for component in [
        "agents",
        "other-agents",
        "styles",
        "other-styles",
        "skills",
        "other-skills",
    ] {
        fs::create_dir(root.join(component)).unwrap();
    }
    fs::write(
        root.join(MANIFEST),
        json!({
            "name":"demo","defaultEnabled":true,
            "agents":"./agents","outputStyles":"./styles",
            "hooks":{"SessionStart":[{"matcher":"startup"}], "Stop":[{"matcher":"manifest"}]},
            "mcpServers":{"manifest":{"command":"unused"}}
        })
        .to_string(),
    )
    .unwrap();
    let entry = json!({
        "name":"alias","version":"2.0.0","defaultEnabled":false,
        "agents":"./other-agents","outputStyles":"./other-styles","skills":"./other-skills",
        "hooks":{"Stop":[]},
        "mcpServers":{"entry":{"command":"unused"}},
        "lspServers":false,"userConfig":false
    });
    let rules = PermissionRules::default();
    let plugin =
        LocalPlugin::load_marketplace(&root, "alias", Some(&entry), &rules, false).unwrap();
    assert_eq!(plugin.name(), "demo");
    assert_eq!(plugin.version(), Some("2.0.0"));
    assert!(!plugin.default_enabled());
    assert_eq!(
        plugin.skills,
        [root.join("skills"), root.join("other-skills")]
    );
    assert_eq!(
        plugin.agents,
        [root.join("agents"), root.join("other-agents")]
    );
    assert_eq!(
        plugin.output_styles(),
        [root.join("styles"), root.join("other-styles")]
    );
    assert_eq!(
        plugin.hooks()["SessionStart"],
        json!([{"matcher":"startup"}])
    );
    assert_eq!(plugin.hooks()["Stop"], json!([]));
    assert_eq!(
        plugin
            .mcp_servers()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["manifest"]
    );
    assert!(plugin.lsp_servers().is_empty());
    assert!(plugin.user_config_fields().is_empty());
    let hooks_only =
        LocalPlugin::load_marketplace(&root, "alias", Some(&entry), &rules, true).unwrap();
    assert_eq!(hooks_only.hooks(), plugin.hooks());
    assert!(hooks_only.agents.is_empty());
    assert!(hooks_only.mcp_servers().is_empty());
}

#[test]
fn plugin_markdown_substitutes_public_values_and_masks_sensitive_options() {
    let directory = crate::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir(root.join(".claude-plugin")).unwrap();
    fs::create_dir(root.join("agents")).unwrap();
    let content = "Target ${user_config.target} · token ${user_config.privateValue}";
    fs::write(root.join(MANIFEST), json!({
        "name":"fixture",
        "userConfig":{
            "target":{"type":"string","title":"Target","description":"Fixture"},
            "privateValue":{"type":"string","title":"Private option","description":"Fixture","sensitive":true}
        },
        "commands":{"show":{"content":content}},
    }).to_string()).unwrap();
    fs::write(root.join("agents/explain.md"), content).unwrap();
    let rules = Arc::new(PermissionRules::default());
    let mut plugin = LocalPlugin::load_installed(root, "fixture", &rules).unwrap();
    let settings =
        json!({"target":"literal $ARGUMENTS ${CLAUDE_PROJECT_DIR}","privateValue":"fixture"});
    plugin.apply_user_config(settings.as_object().unwrap());
    let expected = "Target literal $ARGUMENTS ${CLAUDE_PROJECT_DIR} · token [sensitive option]";
    let agents =
        crate::context::agents::plugin_agent_files(root, std::slice::from_ref(&plugin), &rules);
    assert_eq!(agents["fixture:explain"].prompt, expected);
    let files = ContextFiles::with_permission_rules(root, &[], None, None, rules)
        .with_plugins(vec![plugin].into());
    assert_eq!(
        files.render_skill("fixture:show", "").unwrap().as_deref(),
        Some(expected)
    );
}
use crate::{AgentSource, ContextFiles, plugin_agent_files};

#[tokio::test]
async fn local_plugin_exposes_namespaced_instructions_without_changing_workspace_access() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    fs::create_dir(cwd.join(".git")).unwrap();
    let root = cwd.join("tool box");
    for component in [
        ".claude-plugin",
        "skills/check",
        "extra-skill",
        "commands",
        "extra",
        "agents/review",
    ] {
        fs::create_dir_all(root.join(component)).unwrap();
    }
    for (path, text) in [
        (
            ".claude-plugin/plugin.json",
            r#"{"name":"toolbox","commands":"./extra/about.md","skills":"./extra-skill"}"#,
        ),
        (
            "skills/check/SKILL.md",
            "Check ${CLAUDE_PLUGIN_ROOT}/examples for $ARGUMENTS.",
        ),
        (
            "extra-skill/SKILL.md",
            "---\nname: extra\n---\nExtra skill.",
        ),
        ("commands/ignored.md", "Default command."),
        ("extra/about.md", "About the plugin."),
        (
            "agents/review/audit.md",
            "---\nname: audit\ndescription: Audit examples\npermissionMode: bypassPermissions\n---\nRead ${CLAUDE_PLUGIN_ROOT}/examples under ${CLAUDE_PROJECT_DIR}.",
        ),
    ] {
        fs::write(root.join(path), text).unwrap();
    }
    let rules = Arc::new(PermissionRules::default());
    let (plugins, errors) =
        LocalPlugin::discover(std::slice::from_ref(&root), &rules, |_, default| default);
    assert!(errors.is_empty(), "{errors:?}");
    let agents = plugin_agent_files(&cwd, &plugins, &rules);
    let audit = &agents["toolbox:review:audit"];
    assert!(audit.source == AgentSource::Plugin);
    assert_eq!(audit.permission_mode, None);
    assert_eq!(
        audit.prompt,
        format!("Read {}/examples under {}.", root.display(), cwd.display())
    );
    let files = ContextFiles::with_permission_rules(&cwd, &[], None, None, rules.clone())
        .with_plugins(plugins.into());
    assert!(rules.additional_directories().is_empty());
    assert_eq!(files.user_skill_source("toolbox:check"), Some("plugin"));
    assert_eq!(
        files.load_skill("toolbox:about").unwrap(),
        "About the plugin."
    );
    assert!(files.load_skill("toolbox:ignored").is_err());
    assert!(files.load_skill("check").is_err());
    assert!(files.user_skill("toolbox:extra"));
    assert!(
        files
            .preload_skills(&["toolbox:check".into()])
            .contains(&format!("{}/examples", root.display()))
    );
    let output = files
        .skill_tool()
        .run(
            json!({"skill":"toolbox:check","args":"fixtures"}),
            &ToolContext { cwd },
        )
        .await;
    assert_eq!(
        output.content,
        format!("Check {}/examples for fixtures.", root.display())
    );
}

#[test]
fn command_map_requires_one_source_and_keeps_paths_inside_the_plugin() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().join("plugin");
    fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    fs::write(workspace.path().join("external.md"), "Outside").unwrap();
    std::os::unix::fs::symlink(workspace.path().join("external.md"), root.join("link.md")).unwrap();
    for (entry, expected) in [
        (json!({"description":"No body"}), "exactly one"),
        (
            json!({"content":"Inline","source":"./link.md"}),
            "exactly one",
        ),
        (json!({"source":"../external.md"}), "plugin-relative path"),
        (json!({"source":"./link.md"}), "path escapes the plugin"),
    ] {
        fs::write(
            root.join(MANIFEST),
            json!({"name":"example","commands":{"status":entry}}).to_string(),
        )
        .unwrap();
        let (plugins, errors) = LocalPlugin::discover(
            std::slice::from_ref(&root),
            &PermissionRules::default(),
            |_, default| default,
        );
        assert!(plugins.is_empty());
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains(expected), "{errors:?}");
    }
}

#[tokio::test]
async fn command_map_uses_manifest_names_metadata_and_the_shared_skill_path() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    fs::create_dir(root.join(".claude-plugin")).unwrap();
    fs::create_dir(root.join("commands")).unwrap();
    fs::write(root.join("commands/default.md"), "Ignored.").unwrap();
    fs::write(
        root.join("details.md"),
        "---\ndescription: Markdown description\n---\nInspect $ARGUMENTS.",
    )
    .unwrap();
    fs::write(
        root.join(MANIFEST),
        json!({"name":"example","commands":{
            "status":{
                "source":"./details.md",
                "description":"Manifest description",
                "argumentHint":"[env]"
            },
            "about":{"content":"Check ${CLAUDE_PLUGIN_ROOT} for $0."},
            "private":{"content":"---\ndisable-model-invocation: true\n---\nOnly for users."},
            "audit":{"content":"---\ncontext: fork\nmodel: sonnet\n---\nAudit $ARGUMENTS.","model":"haiku"}
        }}).to_string(),
    ).unwrap();
    let rules = Arc::new(PermissionRules::default());
    let (plugins, errors) =
        LocalPlugin::discover(std::slice::from_ref(&root), &rules, |_, default| default);
    assert!(errors.is_empty(), "{errors:?}");
    let files = ContextFiles::with_permission_rules(&root, &[], None, None, rules)
        .with_plugins(plugins.into());
    assert_eq!(files.user_skill_source("example:status"), Some("plugin"));
    assert_eq!(
        files.skill_argument_hint("example:status").as_deref(),
        Some("[env]")
    );
    assert!(
        files
            .summary()
            .contains("example:status — Manifest description")
    );
    assert_eq!(
        files
            .render_skill("example:status", "prod")
            .unwrap()
            .as_deref(),
        Some("Inspect prod.")
    );
    assert_eq!(
        files
            .render_skill("example:private", "")
            .unwrap()
            .as_deref(),
        Some("Only for users.")
    );
    assert!(!files.user_skill("example:details"));
    assert!(!files.user_skill("example:default"));
    let tool = files.skill_tool();
    let cx = ToolContext { cwd: root.clone() };
    let output = tool
        .run(json!({"skill":"example:about","args":"fixtures"}), &cx)
        .await;
    assert_eq!(
        output.content,
        format!("Check {} for fixtures.", root.display())
    );
    let output = tool.run(json!({"skill":"example:private"}), &cx).await;
    assert!(output.is_error);
    let Some(crate::SkillContent::Fork(audit)) =
        files.prepare_skill("example:audit", Some("prod")).unwrap()
    else {
        panic!("expected a forked command");
    };
    assert_eq!(audit.body, "Audit prod.");
    assert_eq!(audit.model.as_deref(), Some("haiku"));
}

#[test]
fn plugin_collection_skips_escaping_components_without_losing_valid_siblings() {
    let directory = tempfile::tempdir().unwrap();
    let collection = directory.path().join("plugins");
    let good = collection.join("good");
    let bad = collection.join("bad");
    let disabled = collection.join("disabled");
    let external = directory.path().join("external");
    for root in [&good, &bad, &disabled] {
        fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    }
    fs::create_dir(&external).unwrap();
    std::os::unix::fs::symlink(&external, bad.join("other-skills")).unwrap();
    fs::write(good.join(MANIFEST), r#"{"name":"good"}"#).unwrap();
    fs::write(
        bad.join(MANIFEST),
        r#"{"name":"bad","skills":"./other-skills"}"#,
    )
    .unwrap();
    fs::write(
        disabled.join(MANIFEST),
        r#"{"name":"disabled","defaultEnabled":false,"skills":"./missing"}"#,
    )
    .unwrap();
    let (plugins, errors) =
        LocalPlugin::discover(&[collection], &PermissionRules::default(), |_, default| {
            default
        });
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].name, "good");
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0].contains("skills path escapes the plugin"),
        "{errors:?}"
    );
}

#[test]
fn plugin_monitor_definitions_are_loaded_only_for_full_plugins() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let rules = PermissionRules::default();
    fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    fs::create_dir_all(root.join("monitors")).unwrap();
    fs::write(
        root.join(MANIFEST),
        r#"{"name":"fixture","experimental":{"monitors":"./other.json"}}"#,
    )
    .unwrap();
    fs::write(root.join("monitors/monitors.json"), "invalid ignored JSON").unwrap();
    fs::write(
            root.join("other.json"),
            r#"[{"name":"local-log","description":"Look for updates","command":"printf ready","when":"on-skill-invoke:check"}]"#,
        )
        .unwrap();

    let active = LocalPlugin::load_installed(&root, "fixture", &rules).unwrap();
    assert!(active.monitor_error().is_none());
    let [monitor] = active.monitors() else {
        panic!("expected one monitor");
    };
    assert_eq!(monitor.name, "local-log");
    assert_eq!(monitor.command, "printf ready");
    assert_eq!(monitor.description, "Look for updates");
    assert_eq!(monitor.when, "on-skill-invoke:check");

    let hooks_only = LocalPlugin::load_installed_hooks(&root, "fixture", &rules).unwrap();
    assert!(hooks_only.monitors().is_empty());
    assert!(hooks_only.monitor_error().is_none());
}

#[test]
fn a_mod_plugin_lists_its_hooks_module_without_settings_hooks() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap().join("first-mod");
    let rules = PermissionRules::default();
    fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    fs::create_dir_all(root.join("hooks")).unwrap();
    fs::write(root.join(MANIFEST), r#"{"name":"first-mod"}"#).unwrap();
    fs::write(
        root.join("hooks/hooks.json"),
        r#"{"description":"The first-mod hooks module","modules":["./register.js"]}"#,
    )
    .unwrap();
    fs::write(
        root.join("hooks/register.js"),
        "export function register(on) {}\n",
    )
    .unwrap();
    let plugin = LocalPlugin::load_installed(&root, "first-mod", &rules).unwrap();
    assert!(plugin.hooks().is_empty());
    assert_eq!(plugin.mod_modules(), [root.join("hooks/register.js")]);

    fs::write(
        root.join("hooks/hooks.json"),
        r#"{"modules":["../../outside.js"]}"#,
    )
    .unwrap();
    fs::write(workspace.path().join("outside.js"), "").unwrap();
    let error = LocalPlugin::load_installed(&root, "first-mod", &rules)
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("is not a file inside the plugin"),
        "{error}"
    );
}
