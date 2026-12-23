use std::sync::Arc;
use std::time::Duration;

use noa_code_core::{Tool, ToolContext};
use noa_code_tools::{PermissionMode, PermissionRules, mcp};
use serde_json::{Value, json};

use crate::mcp::catalog::Catalog;
use crate::mcp::explicit_servers::ExplicitServers;
use crate::mcp::server_settings::ServerSettings;
use crate::tool_selection::Selection;

#[tokio::test]
async fn interactive_mcp_refreshes_prompts_and_resources_independently() {
    let fixture = r#"
notify() {
    while [ ! -f "$1" ]; do sleep 0.02; done
    printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/prompts/list_changed"}' '{"jsonrpc":"2.0","method":"notifications/resources/list_changed"}'
    touch "$1-notified"
}
{
    notify first
    notify second
} &
while IFS= read -r request; do
    id=$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    [ -n "$id" ] || continue
    case "$request" in
        *'"method":"initialize"'*)
            printf '%s\n' initialized >> lifecycle
            result='{"protocolVersion":"2024-11-05","capabilities":{"resources":{"listChanged":true},"prompts":{"listChanged":true}}}' ;;
        *'"method":"prompts/list"'*)
            if [ -f second ]; then
                result='{"prompts":[{"name":"new","arguments":[{"name":"topic","required":true}]},{"name":"blocked"}]}'
            elif [ -f first ]; then
                printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"fixture"}}\n' "$id"
                continue
            else
                result='{"prompts":[{"name":"old"}]}'
            fi ;;
        *'"method":"resources/list"'*)
            if [ -f second ]; then
                printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"fixture"}}\n' "$id"
                touch resource-error
                continue
            elif [ -f first ]; then
                result='{"resources":[{"name":"Second","uri":"fixture://new"},{"name":"App","uri":"ui://hidden"}]}'
            else
                result='{"resources":[{"name":"First","uri":"fixture://old"}]}'
            fi ;;
        *'"method":"prompts/get"'*)
            printf '%s\n' "$request" >> prompt-calls
            result='{"messages":[{"role":"user","content":{"type":"text","text":"updated prompt"}}]}' ;;
        *) result='{}' ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
    for interactive in [false, true] {
        let area = noa_code_tools::tempdir().unwrap();
        let cwd = area.path();
        let script = cwd.join("mcp-inventory-fixture.sh");
        std::fs::write(&script, fixture).unwrap();
        let catalog = Catalog::from_explicit(
            ExplicitServers::read(
                &[json!({"fixture":{"command":"sh","args":[script]}})
                    .to_string()
                    .into()],
                false,
            )
            .unwrap(),
        )
        .with_interactive_list_updates(interactive);
        let mut rules = PermissionRules::default();
        rules
            .add_settings(
                cwd,
                cwd,
                false,
                json!({
                    "permissions":{"deny":["mcp__fixture__blocked"]},
                })
                .as_object()
                .unwrap(),
            )
            .unwrap();
        let connections = catalog
            .connect(
                cwd,
                &Arc::new(rules),
                PermissionMode::Full,
                &Selection::defaults(),
                &ServerSettings::default(),
                (|_| false, |_| false),
            )
            .await;
        let list = connections
            .model_tools()
            .into_iter()
            .find(|tool| tool.spec().name == mcp::LIST_RESOURCES)
            .unwrap();
        let mut old = crate::tui::Task::new("/fixture:old".into());
        let old_prompt = connections
            .resolve_prompt(&old, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(connections.prompt_commands(), ["fixture:old"]);
        assert_eq!(connections.resource_mentions(), ["@fixture:fixture://old"]);

        let update = connections.inventory_changed();
        std::fs::write(cwd.join("first"), []).unwrap();
        if !interactive {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !cwd.join("first-notified").exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(300), update)
                    .await
                    .is_err()
            );
            assert_eq!(connections.prompt_commands(), ["fixture:old"]);
            assert_eq!(connections.resource_mentions(), ["@fixture:fixture://old"]);
            continue;
        }
        tokio::time::timeout(Duration::from_secs(5), update)
            .await
            .unwrap();
        assert_eq!(connections.prompt_commands(), ["fixture:old"]);
        assert_eq!(connections.resource_mentions(), ["@fixture:fixture://new"]);

        let update = connections.inventory_changed();
        std::fs::write(cwd.join("second"), []).unwrap();
        tokio::time::timeout(Duration::from_secs(5), update)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !cwd.join("resource-error").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(connections.prompt_commands(), ["fixture:new"]);
        assert_eq!(
            connections.sdk_prompt_commands()[0]["argumentHint"],
            "<topic>"
        );
        assert_eq!(connections.resource_mentions(), ["@fixture:fixture://new"]);
        let res = list
            .run(
                json!({}),
                &ToolContext {
                    cwd: cwd.to_owned(),
                },
            )
            .await;
        assert_eq!(
            serde_json::from_str::<Value>(&res.content).unwrap(),
            json!([
                {"name":"Second","uri":"fixture://new","server":"fixture"}
            ])
        );
        assert!(old_prompt.expand(&mut old).await.is_err());
        assert!(!cwd.join("prompt-calls").exists());
        let mut new = crate::tui::Task::new("/fixture:new guide".into());
        connections.expand_prompt(&mut new).await.unwrap();
        assert_eq!(new.routing_text(), "updated prompt");
        let call: Value =
            serde_json::from_str(&std::fs::read_to_string(cwd.join("prompt-calls")).unwrap())
                .unwrap();
        assert_eq!(
            call["params"],
            json!({"name":"new","arguments":{"topic":"guide"}})
        );
        assert_eq!(
            std::fs::read_to_string(cwd.join("lifecycle")).unwrap(),
            "initialized\n"
        );
    }
}

#[tokio::test]
async fn stdio_tool_notifications_replace_the_live_inventory_on_success_only() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path();
    let script = cwd.join("mcp-change-fixture.sh");
    std::fs::write(&script, r#"
notify() {
    while [ ! -f "$1" ]; do sleep 0.02; done
    printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}'
}
{
    notify invalid
    notify revised
} &
while IFS= read -r request; do
    id=$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    [ -n "$id" ] || continue
    case "$request" in
        *'"method":"initialize"'*)
            printf '%s\n' initialized >> lifecycle
            result='{"protocolVersion":"2024-11-05","capabilities":{"tools":{"listChanged":true}}}' ;;
        *'"method":"tools/list"'*)
            if [ -f revised ]; then
                result='{"tools":[{"name":"new","inputSchema":{"type":"object"}},{"name":"changed","description":"New definition","inputSchema":{"type":"object"}},{"name":"stable","inputSchema":{"type":"object"}},{"name":"blocked","inputSchema":{"type":"object"}}]}'
            elif [ -f invalid ]; then
                printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"fixture"}}\n' "$id"
                touch invalid-response
                continue
            else
                result='{"tools":[{"name":"old","inputSchema":{"type":"object"}},{"name":"changed","description":"Old definition","inputSchema":{"type":"object"}},{"name":"stable","inputSchema":{"type":"object"}}]}'
            fi ;;
        *'"method":"tools/call"'*)
            printf '%s\n' "$request" >> calls
            result='{"content":[{"type":"text","text":"called"}]}' ;;
        *) result='{}' ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#).unwrap();
    let catalog = Catalog::from_explicit(
        ExplicitServers::read(
            &[json!({"fixture":{"command":"sh","args":[script]}})
                .to_string()
                .into()],
            false,
        )
        .unwrap(),
    );
    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            cwd,
            cwd,
            false,
            json!({
                "permissions":{"deny":["mcp__fixture__blocked"]},
            })
            .as_object()
            .unwrap(),
        )
        .unwrap();
    let connections = catalog
        .connect(
            cwd,
            &Arc::new(rules),
            PermissionMode::Full,
            &Selection::defaults(),
            &ServerSettings::default(),
            (|_| false, |_| false),
        )
        .await;
    let old = connections.connected_tool("mcp__fixture__old").unwrap();
    let changed = connections.connected_tool("mcp__fixture__changed").unwrap();
    let stable = connections.connected_tool("mcp__fixture__stable").unwrap();

    std::fs::write(cwd.join("invalid"), []).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !cwd.join("invalid-response").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(old.available());
    assert_eq!(changed.spec().description, "Old definition");

    let updated = connections.inventory_changed();
    std::fs::write(cwd.join("revised"), []).unwrap();
    tokio::time::timeout(Duration::from_secs(5), updated)
        .await
        .unwrap();
    let offered: Vec<_> = connections
        .model_tools()
        .iter()
        .map(|tool| tool.spec().name)
        .collect();
    assert_eq!(
        offered,
        [
            "mcp__fixture__changed",
            "mcp__fixture__new",
            "mcp__fixture__stable"
        ]
    );
    assert_eq!(
        connections.status()["mcpServers"][0]["tools"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        connections
            .connected_tool("mcp__fixture__changed")
            .unwrap()
            .spec()
            .description,
        "New definition"
    );
    assert!(!old.available());
    assert!(!changed.available());
    assert!(stable.available());
    let cx = ToolContext {
        cwd: cwd.to_owned(),
    };
    assert!(old.run(json!({}), &cx).await.is_error);
    assert!(changed.run(json!({}), &cx).await.is_error);
    assert!(!stable.run(json!({}), &cx).await.is_error);
    assert_eq!(
        std::fs::read_to_string(cwd.join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(cwd.join("lifecycle")).unwrap(),
        "initialized\n"
    );
}
