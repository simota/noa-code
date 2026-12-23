use super::*;

#[tokio::test]
async fn sandboxed_subagent_language_tools_follow_the_worktree_lease() {
    let area = noa_code_tools::tempdir().unwrap();
    let root = area.path().canonicalize().unwrap();
    let origin = root.join("origin");
    let plugin = root.join("plugin");
    fs::create_dir_all(origin.join("src")).unwrap();
    fs::create_dir(&plugin).unwrap();
    fs::write(origin.join("src/main.lspfixture"), "committed").unwrap();
    fs::write(origin.join("src/private.lspfixture"), "denied").unwrap();
    fs::write(origin.join("src/dependent.lspfixture"), "dependent").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "src"],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "base",
        ],
    ] {
        let output = Command::new("git")
            .current_dir(&origin)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fs::write(origin.join("src/main.lspfixture"), "parent").unwrap();
    fs::write(
        plugin.join("server.py"),
        r#"
import json
import os
from pathlib import Path
import sys

project = Path(sys.argv[1])
origin = Path(os.environ["FIXTURE_ORIGIN"])
assert project == Path(os.environ["CLAUDE_PROJECT_DIR"])
assert Path.cwd() == project / "src"

def receive():
    header = sys.stdin.buffer.readline()
    if header:
        assert sys.stdin.buffer.readline() == b"\r\n"
        return json.loads(sys.stdin.buffer.read(int(header.split(b":", 1)[1])))

def send(**message):
    body = json.dumps({"jsonrpc":"2.0", **message}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()

initialize = receive()
assert initialize["params"]["rootUri"] == (project / "src").as_uri()
send(id=initialize["id"], result={"capabilities":{"textDocumentSync":1}})
assert receive()["method"] == "initialized"
while (message := receive()) is not None:
    method, params = message["method"], message.get("params")
    if method in ("textDocument/didOpen", "textDocument/didChange"):
        document = params["textDocument"]
        uri = document["uri"]
        assert uri == (project / "src/main.lspfixture").as_uri(), uri
        content = document["text"] if method.endswith("didOpen") else params["contentChanges"][0]["text"]
        diagnostics = []
        if content == "worktree edit":
            diagnostics.append({"message": "worktree warning", "severity": 2,
                                "range": {"start": {"line":0, "character":0}, "end":{"line":0, "character":1}}})
        send(method="textDocument/publishDiagnostics",
             params={"uri": uri, "version": document["version"], "diagnostics": diagnostics})
        if diagnostics:
            for path, message in [
                (project / "src/dependent.lspfixture", "dependent warning"),
                (project / "src/private.lspfixture", "denied warning"),
                (origin / "src/dependent.lspfixture", "parent checkout warning"),
            ]:
                send(method="textDocument/publishDiagnostics",
                     params={"uri": path.as_uri(), "diagnostics": [{**diagnostics[0], "message": message}]})
    elif method == "textDocument/hover":
        send(id=message["id"], result={"contents":content,"pid":os.getpid(),"project":str(project)})
    elif method == "textDocument/references":
        send(id=message["id"], result=[{"uri":uri},
                                      {"uri":(origin / "src/main.lspfixture").as_uri()},
                                      {"uri":(project / "src/private.lspfixture").as_uri()}])
    elif method == "shutdown":
        send(id=message["id"], result=None)
    elif method == "exit":
        break
    else:
        raise ValueError(method)
"#,
    )
    .unwrap();
    fs::write(
        plugin.join(".lsp.json"),
        json!({"fixture":{
            "command":"python3",
            "args":["${CLAUDE_PLUGIN_ROOT}/server.py","${CLAUDE_PROJECT_DIR}"],
            "workspaceFolder":"${CLAUDE_PROJECT_DIR}/src",
            "env":{"FIXTURE_ORIGIN":origin},
            "extensionToLanguage":{".lspfixture":"fixture"},
            "requestTimeout":4000,"startupTimeout":4000,"shutdownTimeout":1000
        }})
        .to_string(),
    )
    .unwrap();
    let mut rules = PermissionRules::default();
    rules.add_directory(&origin, &root).unwrap();
    rules
        .add_settings(
            &origin,
            &origin,
            false,
            json!({"permissions":{"deny":["Read(./src/private.lspfixture)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let rules = Arc::new(rules);
    let mut settings = settings::Settings::default();
    settings.permissions = rules.clone();
    let compaction = crate::model_controls::Controls::new(&settings, None, None, None).compaction;
    let language_servers = lsp::Servers::default();
    let (plugins, errors) = LocalPlugin::discover(&[plugin], &rules, |_, _| true);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        language_servers.replace_plugins(&plugins, &origin).await,
        (1, vec![])
    );
    let delegator = Delegator {
        mcp: None,
        catalog: Arc::new(Catalog::new(
            origin.clone(),
            None,
            false,
            Default::default(),
            true,
            false,
            rules.clone(),
        )),
        backend: Backend::Anthropic,
        api: Api::new(String::new(), String::new()),
        model: Arc::default(),
        settings,
        compaction,
        thinking: Default::default(),
        approve: |_| true,
        system_update: Arc::default(),
        primary_instructions: String::new(),
        file_instructions: None,
        max_turns: 1,
        permissions: PermissionMode::WorkspaceWrite,
        protected: Default::default(),
        verification: None,
        context_files: ContextFiles::new(&origin, &[], ".claude/skills"),
        language_servers: language_servers.clone(),
        appendix: String::new(),
        interactive: false,
        live_background: false,
        background_worker: false,
        selection: Selection::defaults(),
        cwd: origin.clone(),
        background: Default::default(),
        shutdown: None,
        shell_background: None,
        monitor_timeout_ms: None,
    };
    let main_lsp = lsp::LanguageTool::new(language_servers.clone(), rules, Arc::default());
    let checkout = |root: &Path| ToolContext {
        cwd: root.to_owned(),
    };
    let hover =
        || json!({"operation":"hover","filePath":"src/main.lspfixture","line":1,"character":1});
    let decode = |out: ToolOutput| {
        assert!(!out.is_error, "{}", out.content);
        serde_json::from_str::<Value>(&out.content).unwrap()
    };
    let main_result = decode(main_lsp.run(hover(), &checkout(&origin)).await);
    assert_eq!(main_result["contents"], "parent");
    let (first, first_lease) = delegator
        .create_worktree(origin.clone(), None)
        .await
        .unwrap();
    let (second, second_lease) = delegator
        .create_worktree(origin.clone(), None)
        .await
        .unwrap();
    let inherited = || {
        let (mut tools, _) = noa_code_tools::default_tools_with_plan_and_shell(
            delegator.permissions,
            delegator.approve,
            Default::default(),
            delegator.settings.permissions.clone(),
            None,
        );
        tools.push(Box::new(main_lsp.clone()));
        tools.into_iter().map(SharedTool::from).collect()
    };
    let first_tools = delegator.worktree_tools(inherited(), &first, false);
    let second_tools = delegator.worktree_tools(inherited(), &second, false);
    let tool = |tools: &[SharedTool], name: &str| {
        tools
            .iter()
            .find(|tool| tool.spec().name == name)
            .unwrap()
            .clone()
    };
    let first_lsp = tool(&first_tools, lsp::NAME);
    let second_lsp = tool(&second_tools, lsp::NAME);
    let first_context = checkout(&first.root);
    let second_context = checkout(&second.root);
    let (first_result, second_result) = tokio::join!(
        first_lsp.run(hover(), &first_context),
        second_lsp.run(hover(), &second_context),
    );
    let first_result = decode(first_result);
    let second_result = decode(second_result);
    assert_eq!(first_result["contents"], "committed");
    assert_eq!(first_result["project"], json!(first.root));
    assert_eq!(second_result["project"], json!(second.root));
    assert_ne!(first_result["pid"], second_result["pid"]);
    assert_ne!(first_result["pid"], main_result["pid"]);
    let out = tool(&first_tools, "write")
        .run(
            json!({"path":"src/main.lspfixture","content":"worktree edit"}),
            &first_context,
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let diagnostics = out.diagnostics.unwrap();
    assert_eq!(
        diagnostics.summary,
        "Found 2 new diagnostic issues in 2 files"
    );
    assert!(diagnostics.details.contains("worktree warning"));
    assert!(diagnostics.details.contains("dependent warning"));
    assert!(!diagnostics.details.contains("denied warning"));
    assert!(!diagnostics.details.contains("parent checkout warning"));
    let mut query = hover();
    query["operation"] = json!("findReferences");
    assert_eq!(
        decode(first_lsp.run(query, &first_context).await)
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for file in [
        origin.join("src/main.lspfixture"),
        first.root.join("src/private.lspfixture"),
    ] {
        let mut query = hover();
        query["filePath"] = json!(file);
        assert!(first_lsp.run(query, &first_context).await.is_error);
    }
    assert_eq!(
        language_servers.replace_plugins(&plugins, &origin).await,
        (1, vec![])
    );
    assert_eq!(
        decode(main_lsp.run(hover(), &checkout(&origin)).await),
        main_result
    );
    assert_eq!(
        decode(second_lsp.run(hover(), &second_context).await),
        second_result
    );
    let mut binding = first_lease.checkout.record(&origin).unwrap();
    finish_worktree(Some(first_lease), false).await;
    let error = first_lsp.run(hover(), &first_context).await;
    assert!(
        error.is_error && error.content.contains("no longer active"),
        "{}",
        error.content
    );
    let reopened = delegator.acquire_worktree(&mut binding).await.unwrap();
    let restarted = decode(first_lsp.run(hover(), &first_context).await);
    assert_eq!(restarted["contents"], "worktree edit");
    assert_ne!(restarted["pid"], first_result["pid"]);
    finish_worktree(Some(reopened), true).await;
    assert!(finish_worktree(Some(second_lease), true).await.1);
    assert_eq!(
        language_servers.replace_plugins(&[], &origin).await,
        (0, vec![])
    );
}

#[tokio::test]
async fn custom_subagent_worktree_is_kept_and_reopened_without_rerunning_hooks() {
    let area = noa_code_tools::tempdir().unwrap();
    let root = area.path().canonicalize().unwrap();
    let origin = root.join("origin");
    fs::create_dir(&origin).unwrap();
    fs::write(origin.join("source.txt"), "parent").unwrap();
    let mut settings = settings::Settings::default();
    let hooks = json!({"hooks":{
        "WorktreeCreate":[{"hooks":[{"type":"command","command":
            "cat > create.json; mkdir -p ../isolated; printf '../isolated\\n'"
        }]}],
        "WorktreeRemove":[{"hooks":[{"type":"command","command":"touch removed"}]}]
    }});
    settings
        .directories
        .configure_hooks(hooks.as_object().unwrap(), true, &origin);
    settings
        .directories
        .start_session(None, Some("parent-session"), false, true)
        .unwrap();
    let rules = settings.permissions.clone();
    let compaction = crate::model_controls::Controls::new(&settings, None, None, None).compaction;
    let delegator = Delegator {
        mcp: None,
        catalog: Arc::new(Catalog::new(
            origin.clone(),
            None,
            false,
            Default::default(),
            true,
            false,
            rules.clone(),
        )),
        backend: Backend::Anthropic,
        api: Api::new(String::new(), String::new()),
        model: Arc::default(),
        settings,
        compaction,
        thinking: Default::default(),
        approve: |_| false,
        system_update: Arc::default(),
        primary_instructions: String::new(),
        file_instructions: None,
        max_turns: 1,
        permissions: PermissionMode::WorkspaceWrite,
        protected: Default::default(),
        verification: None,
        context_files: ContextFiles::new(&origin, &[], ".claude/skills"),
        language_servers: lsp::Servers::default(),
        appendix: String::new(),
        interactive: false,
        live_background: false,
        background_worker: false,
        selection: Selection::defaults(),
        cwd: origin.clone(),
        background: Default::default(),
        shutdown: None,
        shell_background: None,
        monitor_timeout_ms: None,
    };
    let (paths, lease) = delegator
        .create_worktree(origin.clone(), None)
        .await
        .unwrap_or_else(|error| panic!("{}", error.content));
    assert_eq!(paths.root, root.join("isolated"));
    assert_eq!(paths.origin, origin);
    let input_file = origin.join("create.json");
    let input: Value = serde_json::from_slice(&fs::read(&input_file).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "WorktreeCreate");
    assert_eq!(input["session_id"], "parent-session");
    assert_eq!(input["cwd"], json!(origin));
    assert!(input["name"].as_str().unwrap().starts_with("agent-"));

    let (tools, _) = noa_code_tools::default_tools_with_plan_and_shell(
        delegator.permissions,
        delegator.approve,
        Default::default(),
        rules,
        None,
    );
    let tools = delegator.worktree_tools(
        tools.into_iter().map(SharedTool::from).collect(),
        &paths,
        false,
    );
    let bash = tools
        .iter()
        .find(|tool| tool.spec().name == "bash")
        .unwrap()
        .spec();
    assert_eq!(
        bash.description.contains("gh pr create"),
        delegator.settings.git_instructions_enabled()
    );
    let writer = tools
        .iter()
        .find(|tool| tool.spec().name == "write")
        .unwrap();
    let context = ToolContext {
        cwd: paths.root.clone(),
    };
    let inside = writer
        .run(json!({"path":"note.txt","content":"child"}), &context)
        .await;
    assert!(!inside.is_error, "{}", inside.content);
    let outside = writer
        .run(
            json!({"path":origin.join("source.txt"),"content":"outside"}),
            &context,
        )
        .await;
    assert!(outside.is_error);
    assert_eq!(
        fs::read_to_string(origin.join("source.txt")).unwrap(),
        "parent"
    );

    let binding = lease.checkout.record(&origin).unwrap();
    let mut saved = worktree::RecordedCheckout::decode(&binding.encode().unwrap()).unwrap();
    assert!(delegator.acquire_worktree(&mut saved).await.is_err());
    assert!(!finish_worktree(Some(lease), true).await.1);
    fs::remove_file(&input_file).unwrap();
    let reopened = delegator
        .acquire_worktree(&mut saved)
        .await
        .unwrap_or_else(|error| panic!("{}", error.content));
    assert!(!finish_worktree(Some(reopened), true).await.1);
    assert_eq!(
        fs::read_to_string(paths.root.join("note.txt")).unwrap(),
        "child"
    );
    assert!(!input_file.exists());
    assert!(!origin.join("removed").exists());
    assert!(!paths.root.join("removed").exists());

    fs::rename(&paths.root, root.join("previous")).unwrap();
    fs::create_dir(&paths.root).unwrap();
    let replaced = delegator.acquire_worktree(&mut saved).await.err().unwrap();
    assert!(replaced.content.contains("has been replaced"));
}

#[tokio::test]
async fn message_queued_during_final_model_call_continues_the_same_history() {
    let tasks = background_tasks::Tasks::default();
    let id = random_session_id().unwrap();
    let started = Arc::new(Notify::new());
    let reply = Arc::new(Notify::new());
    let model = ChildModel {
        started: started.clone(),
        reply: reply.clone(),
        expected_followup: AGENT_FOLLOWUP,
    };
    let spawn = background_tasks::Spawn {
        id: id.clone(),
        description: "Original task".into(),
        name: None,
        agent_type: "reviewer".into(),
        ancestors: Vec::new(),
        depth: 1,
        limit: Some(1),
        transcript: None,
        skill: None,
    };
    let child_tasks = tasks.clone();
    assert!(
        !tasks
            .launch(spawn, |job| Box::pin(async move {
                let agent = Agent {
                    client: Box::new(model),
                    fallback: None,
                    tools: Vec::new(),
                    system: String::new(),
                    system_update: Default::default(),
                    file_instructions: None,
                    cx: ToolContext {
                        cwd: PathBuf::from("/"),
                    },
                    additional_directories: Vec::new(),
                    max_turns: 1,
                    retry: runtime::retry(),
                };
                let observer = QuietAgent::new(
                    Some(job.interrupt.clone()),
                    Some(job),
                    false,
                    child_tasks,
                    None,
                );
                let result = run_child(
                    &agent,
                    "Start the original task.",
                    (None, "reviewer"),
                    (Vec::new(), None),
                    observer,
                    None,
                )
                .await
                .unwrap();
                report("reviewer", "", &result)
            }))
            .is_error
    );
    started.notified().await;
    let [job]: [background_tasks::Job; 1] = tasks.matching(&id, &[]).try_into().ok().unwrap();
    assert!(!job.deliver("Revise the task.").await.unwrap().is_error);
    reply.notify_one();
    assert!(tasks.wait_for_report().await);
    let reports = tasks.notifications();
    assert_eq!(reports.len(), 1);
    assert!(reports[0].contains("Revised report"));
    assert!(!reports[0].contains("Initial report"));
}

struct ShutdownModel;

#[noa_code_core::async_trait]
impl ModelClient for ShutdownModel {
    async fn send(
        &self,
        request: &Request<'_>,
        _: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        let last = response_text(&request.messages.last().unwrap().blocks);
        let (blocks, stop) = if last.contains("Start the review.") {
            (
                vec![Block::Text("Initial review".into())],
                StopReason::EndTurn,
            )
        } else if let Some((_, envelope)) = last.split_once("<shutdown-request request_id=\"") {
            let (request_id, request) = envelope.split_once("\">").unwrap();
            assert!(request.contains("This request does not grant user permission."));
            let approve = request.contains("<reason>All done</reason>");
            let mut reply = json!({
                "type":"shutdown_response","request_id":request_id,"approve":approve
            });
            if !approve {
                assert!(request.contains("<reason>Pause &lt;review&gt;</reason>"));
                reply["reason"] = json!("Still checking <results>");
            }
            (
                vec![Block::ToolCall {
                    id: format!("response-{request_id}"),
                    name: "SendMessage".into(),
                    input: json!({"to":"team-lead","message":reply}),
                }],
                StopReason::ToolUse,
            )
        } else {
            let [
                Block::ToolResult {
                    content,
                    is_error: false,
                    ..
                },
            ] = request.messages.last().unwrap().blocks.as_slice()
            else {
                panic!("expected a recorded refusal");
            };
            assert!(
                content.contains("Shutdown declined"),
                "Unexpected model call: {content}"
            );
            (
                vec![Block::Text("Ready for a second request".into())],
                StopReason::EndTurn,
            )
        };
        Ok(Response {
            blocks,
            stop,
            cached_input_tokens: None,
        })
    }
}

#[tokio::test]
async fn teammate_can_decline_then_approve_shutdown_and_exits_after_the_tool_result() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let child_cx = ToolContext {
        cwd: workspace.path().to_owned(),
    };
    let tasks = background_tasks::Tasks::default();
    let id = random_session_id().unwrap();
    let spawn = background_tasks::Spawn {
        id: id.clone(),
        description: "Review".into(),
        name: Some("researcher".into()),
        agent_type: "reviewer".into(),
        ancestors: Vec::new(),
        depth: 1,
        limit: Some(1),
        transcript: None,
        skill: None,
    };
    let send_response = tasks.clone();
    let child_tasks = tasks.clone();
    let launched = tasks.launch_teammate(spawn, None, |job| {
        Box::pin(async move {
            let sender = job.id.clone();
            let reply = SendMessage::new(move |message: AgentMessage| {
                let tasks = send_response.clone();
                let sender = sender.clone();
                Box::pin(async move {
                    assert_eq!(message.to, "team-lead");
                    let AgentMessageBody::ShutdownResponse {request_id, approve, reason} = message.body else {
                        panic!("expected a shutdown response");
                    };
                    tasks.respond_to_shutdown(&sender, &request_id, approve, reason.as_deref())
                }) as Delegation
            }, Some(TeamMessageRole::Teammate));
            let agent = Agent {
                client: Box::new(ShutdownModel),
                fallback: None,
                tools: vec![Box::new(reply)],
                system: String::new(),
                system_update: Default::default(),
                file_instructions: None,
                cx: child_cx,
                additional_directories: Vec::new(),
                max_turns: 3,
                retry: runtime::retry(),
            };
            let observer = QuietAgent::new(
                Some(job.interrupt.clone()),
                Some(job),
                false,
                child_tasks,
                None,
            );
            let outcome = run_child(
                &agent,
                "Start the review.",
                (None, "reviewer"),
                (Vec::new(), None),
                observer,
                None,
            ).await.unwrap();
            assert_eq!(outcome.stop, StopReason::EndTurn);
            assert!(outcome.messages.iter().any(|message| message.blocks.iter().any(|block| {
                matches!(block, Block::ToolResult { content, is_error: false, .. } if content.contains("Shutdown approved"))
            })));
            report("reviewer", "", &outcome)
        })
    });
    assert!(!launched.is_error, "{}", launched.content);

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        assert!(tasks.wait_for_report().await);
        assert!(tasks.notifications()[0].contains("Initial review"));
        let ask = |reason| tasks.request_teammate_shutdown("researcher", Some(reason));
        let first = ask("Pause <review>");
        let noa_code_core::ToolDisposition::Completed(Some(first)) = first.disposition else {
            panic!("expected a shutdown request ID");
        };
        let mismatched = tasks.respond_to_shutdown(&id, "another-request", true, None);
        assert!(mismatched.is_error);

        let mut history = String::new();
        while !history.contains("Ready for a second request") {
            assert!(tasks.wait_for_report().await);
            history.push_str(&tasks.notifications().join("\n"));
        }
        assert!(history.contains("researcher declined shutdown"));
        assert!(history.contains("Still checking &lt;results&gt;"));
        assert!(tasks.has_running_tasks());

        let second = ask("All done");
        let noa_code_core::ToolDisposition::Completed(Some(second)) = second.disposition else {
            panic!("expected a second shutdown request ID");
        };
        assert_ne!(first["request_id"], second["request_id"]);
        history.clear();
        while tasks.wait_for_report().await {
            history.push_str(&tasks.notifications().join("\n"));
        }
        assert!(history.contains("researcher approved shutdown"));
        assert!(history.contains("Teammate approved the shutdown request."));
        assert!(!history.contains("is idle"));
        assert!(!tasks.has_running_tasks());
    })
    .await
    .unwrap();
}
