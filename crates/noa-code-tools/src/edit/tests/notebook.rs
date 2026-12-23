use super::*;

#[tokio::test]
async fn the_default_notebook_tool_replaces_only_the_named_cell() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let notebook = cwd.join("fixture.ipynb");
    let unchanged = json!({"id":"intro","cell_type":"markdown","metadata":{},"source":["Title"]});
    let original = json!({
        "nbformat":4, "nbformat_minor":5, "metadata":{"language_info":{"name":"python"}},
        "cells":[unchanged, {"id":"code","cell_type":"code","metadata":{"tags":["keep"]},
            "source":["print('old')"],"execution_count":4,"outputs":[{"output_type":"stream","name":"stdout","text":"old"}]}]
    });
    std::fs::write(&notebook, original.to_string()).unwrap();
    let tools = crate::default_tools(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    );
    let tool = tools
        .iter()
        .find(|tool| tool.spec().name == "NotebookEdit")
        .expect("default NotebookEdit");
    let store = crate::checkpoints::FileCheckpoints::temporary(
        None,
        cwd.clone(),
        Arc::default(),
        PermissionMode::WorkspaceWrite,
        ProtectedPaths::default(),
    )
    .unwrap();
    let turn = "a0d570a4-cd1e-4dec-94fe-92ec670469f5";
    let checkpoint = store.begin(turn, None).unwrap();
    let result = crate::checkpoints::with_checkpoint(
        Some(checkpoint),
        tool.run(
            json!({
                "notebook_path":"fixture.ipynb","new_source":"print('new')","cell_id":"code"
            }),
            &ToolContext { cwd },
        ),
    )
    .await;
    assert!(!result.is_error, "{}", result.content);
    let updated: Value =
        serde_json::from_str(&std::fs::read_to_string(&notebook).unwrap()).unwrap();
    assert_eq!(updated["cells"][0], unchanged);
    assert_eq!(
        updated["cells"][1],
        json!({
            "id":"code","cell_type":"code","metadata":{"tags":["keep"]},
            "source":["print('new')"],"execution_count":null,"outputs":[]
        })
    );
    let noa_code_core::ToolDisposition::Completed(Some(data)) = result.disposition else {
        panic!("NotebookEdit must supply the SDK result");
    };
    assert_eq!(data["notebook_path"], json!(notebook));
    assert_eq!(data["old_source"], "print('old')");
    assert_eq!(data["new_source"], "print('new')");
    assert_eq!(data["original_file"], original.to_string());
    assert_eq!(
        data["updated_file"],
        std::fs::read_to_string(&notebook).unwrap()
    );
    let restore = store.changes_since(turn, &[turn.into()]).unwrap();
    assert_eq!(store.restore(restore).unwrap().files, 1);
    assert_eq!(
        std::fs::read_to_string(notebook).unwrap(),
        original.to_string()
    );
}

#[tokio::test]
async fn a_notebook_permission_rewrite_cannot_select_an_edit_denied_file() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let notebook = json!({"nbformat":4,"nbformat_minor":5,"metadata":{},"cells":[]}).to_string();
    for path in ["before.ipynb", "blocked.ipynb"] {
        std::fs::write(cwd.join(path), &notebook).unwrap();
    }
    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{
        "defaultMode":"default", "deny":["Edit(./blocked.ipynb)"]
    }});
    rules
        .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
        .unwrap();
    let tool = FileChange::notebook(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    )
    .with_permission_rules(Arc::new(rules));
    let result = crate::with_permission_prompt(
        |request, _, _| {
            assert!(matches!(request, ApprovalRequest::Tool { name:"NotebookEdit", target } if target.ends_with("before.ipynb")));
            Box::pin(async {
                Ok(Some(crate::PermissionReplacement {
                    input: json!({"notebook_path":"blocked.ipynb","new_source":"revised","edit_mode":"insert","cell_type":"code"}),
                    from_hook: false,
                }))
            })
        },
        tool.run(json!({"notebook_path":"before.ipynb","new_source":"fixture","edit_mode":"insert","cell_type":"code"}),
            &ToolContext { cwd: cwd.clone() }),
    ).await;
    assert_eq!(
        result,
        ToolOutput::rejected("denied by Claude Code settings")
    );
    for path in ["before.ipynb", "blocked.ipynb"] {
        assert_eq!(std::fs::read_to_string(cwd.join(path)).unwrap(), notebook);
    }
}
