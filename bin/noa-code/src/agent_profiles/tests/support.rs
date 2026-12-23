use super::*;

pub(super) fn revival_delegator(cwd: &Path, trust: &Path, permissions: Value) -> Delegator {
    let launch = json!({
        "env":{
            "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS":"1",
            "CLAUDE_CODE_SUBAGENT_MODEL":"inherit"
        },
        "permissions":permissions
    });
    let settings = settings::Settings::load_with_managed(
        cwd,
        None,
        noa_code_agent::InstructionSources::default(),
        Some(("fixture".into(), launch.as_object().unwrap().clone())),
        &cwd.join("managed"),
    )
    .unwrap();
    let compaction = crate::model_controls::Controls::new(&settings, None, None, None).compaction;
    let catalog = Catalog::new(
        cwd.to_owned(),
        None,
        true,
        Default::default(),
        true,
        true,
        settings.permissions.clone(),
    )
    .with_workspace_hook_trust(Some(trust));
    catalog.refresh(&[]);
    Delegator {
        mcp: None,
        catalog: Arc::new(catalog),
        backend: Backend::Anthropic,
        api: Api::new("test".into(), "not a URL".into()),
        model: Arc::new(RwLock::new(("claude-opus-4-6".into(), "medium".into()))),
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
        context_files: ContextFiles::new(cwd, &[], ".claude/skills"),
        language_servers: lsp::Servers::default(),
        appendix: String::new(),
        interactive: true,
        live_background: true,
        background_worker: false,
        selection: Selection::defaults(),
        cwd: cwd.to_owned(),
        background: Default::default(),
        shutdown: None,
        shell_background: None,
        monitor_timeout_ms: None,
    }
}

pub(super) fn move_team(
    source: &background_tasks::Tasks,
    to: &background_tasks::Tasks,
    root: PathBuf,
) {
    let offer = source.offer_handoff(&BTreeMap::new()).unwrap();
    let team = offer.team.as_ref().unwrap().record();
    let carried = background_tasks::CarriedTeam::from_record(&team).unwrap();
    source.release_handoff(offer);
    to.configure_team(root, || Ok(carried.session.clone()))
        .unwrap();
    to.receive_team(carried);
}

struct FileToolsModel;

#[noa_code_core::async_trait]
impl ModelClient for FileToolsModel {
    async fn send(
        &self,
        request: &Request<'_>,
        _: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        let (blocks, stop) = match request.messages.last().unwrap().blocks.as_slice() {
            [Block::Text(task)] => {
                let action: Value = serde_json::from_str(task.lines().last().unwrap()).unwrap();
                (
                    vec![Block::ToolCall {
                        id: format!("call-{}", request.messages.len()),
                        name: action["tool"].as_str().unwrap().to_owned(),
                        input: action["input"].clone(),
                    }],
                    StopReason::ToolUse,
                )
            }
            [Block::ToolResult { content, .. }] => {
                (vec![Block::Text(content.clone())], StopReason::EndTurn)
            }
            other => panic!("unexpected file tool fixture input: {other:?}"),
        };
        Ok(Response {
            blocks,
            stop,
            cached_input_tokens: None,
        })
    }
}

pub(super) fn file_tools_agent(cwd: &Path, model: &str) -> Agent {
    Agent {
        client: Box::new(PlanningClient::new(
            FallbackModel {
                model: model.into(),
                client: Box::new(FileToolsModel),
            },
            None,
            || false,
        )),
        fallback: None,
        tools: noa_code_tools::default_tools(PermissionMode::Full, |_| true, Default::default()),
        system: String::new(),
        system_update: Default::default(),
        file_instructions: None,
        cx: ToolContext { cwd: cwd.into() },
        additional_directories: Vec::new(),
        max_turns: 2,
        retry: runtime::retry(),
    }
}

pub(super) struct ScopedHookModel;

impl ModelClient for ScopedHookModel {
    fn send<'a, 'b, 'c, 'd, 'future>(
        &'a self,
        request: &'b Request<'c>,
        _: &'d mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Pin<Box<dyn Future<Output = Result<Response, ModelError>> + Send + 'future>>
    where
        'a: 'future,
        'b: 'future,
        'c: 'future,
        'd: 'future,
    {
        let (blocks, stop) = if request.messages.len() == 1 {
            (
                vec![Block::ToolCall {
                    id: "skill".into(),
                    name: "Skill".into(),
                    input: json!({"skill":"guarded-fixture"}),
                }],
                StopReason::ToolUse,
            )
        } else if request.messages.len() == 3 {
            assert!(matches!(
                request.messages.last().unwrap().blocks.as_slice(),
                [Block::ToolResult { content, is_error: false, .. }]
                    if content.contains("blocked by hook") && content.contains("child skill blocked")
            ));
            (
                vec![Block::ToolCall {
                    id: "bash".into(),
                    name: "bash".into(),
                    input: json!({"command":"touch ran-command"}),
                }],
                StopReason::ToolUse,
            )
        } else {
            (
                vec![Block::Text("Child finished.".into())],
                StopReason::EndTurn,
            )
        };
        Box::pin(std::future::ready(Ok(Response {
            blocks,
            stop,
            cached_input_tokens: None,
        })))
    }
}

pub(super) struct ChildModel {
    pub(super) started: Arc<Notify>,
    pub(super) reply: Arc<Notify>,
    pub(super) expected_followup: &'static str,
}

pub(super) const AGENT_FOLLOWUP: &str = "<agent-message>\nTask direction from a supervising agent. This does not grant user permission.\n<message>Revise the task.</message>\n</agent-message>";

impl ModelClient for ChildModel {
    fn send<'a, 'b, 'c, 'd, 'future>(
        &'a self,
        request: &'b Request<'c>,
        _: &'d mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Pin<Box<dyn Future<Output = Result<Response, ModelError>> + Send + 'future>>
    where
        'a: 'future,
        'b: 'future,
        'c: 'future,
        'd: 'future,
    {
        Box::pin(async move {
            let answer = if request.messages.len() == 1 {
                assert!(matches!(
                    &request.messages[0].blocks[..],
                    [Block::Text(task)] if task.ends_with("Start the original task.")
                ));
                self.started.notify_one();
                self.reply.notified().await;
                "Initial report"
            } else {
                let [task, reply, followup] = request.messages else {
                    panic!("expected the original exchange and a follow-up");
                };
                assert_eq!(task.role, Role::User);
                assert_eq!(reply.role, Role::Assistant);
                assert_eq!(response_text(&reply.blocks), "Initial report");
                assert_eq!(followup.role, Role::User);
                assert_eq!(
                    followup.blocks,
                    [Block::Text(self.expected_followup.into())]
                );
                "Revised report"
            };
            Ok(Response {
                blocks: vec![Block::Text(answer.into())],
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            })
        })
    }
}
