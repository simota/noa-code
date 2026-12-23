use super::*;

#[derive(Clone)]
pub(crate) struct Client {
    pub(super) settings: Settings,
    pub(super) worker: Arc<Mutex<Option<Worker>>>,
}

pub(super) struct Worker {
    input: ChildStdin,
    output: ChildStdout,
    _child: Child,
    pub(super) has_schedule: bool,
    pub(super) idle_turn: bool,
    pub(super) history: History,
}

impl Client {
    pub(crate) fn new(settings: Settings) -> Self {
        Self {
            settings,
            worker: Arc::default(),
        }
    }

    pub(super) async fn call(
        &self,
        encode: impl FnOnce(&mut Worker) -> Value + Send,
        on_update: &mut (dyn for<'t> FnMut(ModelUpdate<'t>) + Send),
    ) -> Result<Reply, ModelError> {
        let mut slot = self.worker.lock().await;
        let mut worker = match slot.take() {
            Some(worker) => worker,
            None => Worker::spawn(&self.settings).await?,
        };
        let call = encode(&mut worker);
        let conversation_call = call.get("conversation").is_some();
        let advisor_generation = call["advisor_generation"].as_u64();
        worker.write(&call).await?;
        drop(call);
        loop {
            match worker.reply().await? {
                Reply::Text(text) => on_update(ModelUpdate::Text(&text)),
                Reply::ToolCall(name) => on_update(ModelUpdate::ToolCall { name: &name }),
                Reply::ServerTool { model, block } => on_update(ModelUpdate::ServerTool {
                    model: model.as_deref(),
                    block: &block,
                }),
                Reply::AdvisorPairingRejected => {
                    let generation = advisor_generation.ok_or_else(|| protocol(invalid_frame()))?;
                    self.settings
                        .api
                        .advisor_availability
                        .reject_pairing(generation);
                }
                reply => {
                    if let Reply::Conversation(step) = &reply {
                        worker.idle_turn = matches!(step, ConversationStep::Idle(_));
                        *slot = Some(worker);
                    } else if !conversation_call {
                        *slot = Some(worker);
                    }
                    return match reply {
                        Reply::Error(error) => Err(error.redact(&self.settings.api.key)),
                        reply => Ok(reply),
                    };
                }
            }
        }
    }

    async fn request_count(
        &self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
    ) -> Result<Option<u64>, ModelError> {
        let gateway = self.current_gateway().await?;
        match self
            .call(
                |worker| {
                    self.encode_request(
                        Action::Count,
                        request,
                        catalog,
                        &mut worker.history,
                        gateway.as_ref(),
                    )
                },
                &mut |_| {},
            )
            .await?
        {
            Reply::Count(count) => Ok(count),
            _ => Err(ModelError::Protocol(
                "Unexpected model worker token count.".into(),
            )),
        }
    }

    async fn request_send(
        &self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        on_update: &mut (dyn for<'t> FnMut(ModelUpdate<'t>) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        let gateway = self.current_gateway().await?;
        match self
            .call(
                |worker| {
                    self.encode_request(
                        Action::Send,
                        request,
                        catalog,
                        &mut worker.history,
                        gateway.as_ref(),
                    )
                },
                on_update,
            )
            .await?
        {
            Reply::Response(response, usage) => Ok((response, usage)),
            _ => Err(ModelError::Protocol(
                "Unexpected model worker response.".into(),
            )),
        }
    }

    async fn current_gateway(&self) -> Result<Option<GatewaySnapshot>, ModelError> {
        let api = &self.settings.api;
        let gateway = api
            .gateway_reader
            .as_ref()
            .map(|read| read())
            .transpose()
            .map_err(ModelError::Protocol)?
            .or_else(|| {
                api.key_helper
                    .as_ref()
                    .is_some_and(|helper| helper.is_federated())
                    .then(|| api.gateway_snapshot())
            });
        match gateway {
            Some(gateway) => gateway.with_worker_token().await.map(Some),
            None => Ok(None),
        }
    }

    pub(super) fn encode_request(
        &self,
        action: Action,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        history: &mut History,
        gateway: Option<&GatewaySnapshot>,
    ) -> Value {
        let generation = matches!(action, Action::Send);
        let mut frame = Call::encode(action, request, catalog, history);
        let api = &self.settings.api;
        if generation && api.extra_body_reader.is_some() {
            frame["extra_body"] = Value::Object(api.request_extra_body());
        }
        if let Some(effort) = self.turn_effort() {
            frame["turn_effort"] = json!(effort);
        }
        if api.beta_reader.is_some() {
            frame["betas"] = json!(api.request_betas());
        }
        if let Some(read) = &api.advisor_reader {
            frame["advisor_model"] = json!(read(noa_code_anthropic::pending_advisor_model(
                request.messages
            )));
        }
        if self.settings.backend == Backend::Anthropic {
            let (generation, rejected) = api.advisor_availability.pairing_state();
            frame["advisor_generation"] = json!(generation);
            frame["advisor_pairing_rejected"] = json!(rejected);
        }
        if let Some(gateway) = gateway {
            frame["gateway"] = gateway.encode();
        }
        frame
    }

    fn turn_effort(&self) -> Option<String> {
        self.settings
            .api
            .turn_effort
            .as_ref()
            .and_then(|effort| effort(&self.settings.model, &self.settings.effort))
    }
}

impl Worker {
    pub(super) async fn spawn(settings: &Settings) -> Result<Self, ModelError> {
        let executable = std::env::current_exe().map_err(transport)?;
        let mut child = crate::process_wrapper::tokio_command(&executable)
            .map_err(transport)?
            .arg("team-model-worker")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CLAUDE_CODE_SESSION_ACCESS_TOKEN")
            .env_remove("AWS_BEARER_TOKEN_BEDROCK")
            .env_remove("ANTHROPIC_AWS_API_KEY")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN_FILE")
            .env_remove("ANTHROPIC_FOUNDRY_API_KEY")
            .env_remove("ANTHROPIC_FOUNDRY_AUTH_TOKEN")
            .env_remove("OPENAI_API_KEY")
            .env_remove(crate::providers::ANTHROPIC_EXTRA_BODY)
            .env_remove(crate::providers::ANTHROPIC_BETAS)
            .env_remove(crate::providers::ANTHROPIC_CUSTOM_HEADERS)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(transport)?;
        let mut worker = Self {
            input: child.stdin.take().expect("piped model worker stdin"),
            output: child.stdout.take().expect("piped model worker stdout"),
            _child: child,
            has_schedule: false,
            idle_turn: false,
            history: History::default(),
        };
        worker.write(&settings.encode()).await?;
        Ok(worker)
    }

    pub(super) async fn write(&mut self, value: &Value) -> Result<(), ModelError> {
        write_async_frame(&mut self.input, value).await
    }

    pub(super) async fn reply(&mut self) -> Result<Reply, ModelError> {
        Reply::decode(read_async_frame(&mut self.output).await?).map_err(protocol)
    }
}

#[async_trait]
impl ModelClient for Client {
    fn request_effort(&self) -> Option<String> {
        self.turn_effort()
            .or_else(|| Some(self.settings.effort.clone()))
    }

    fn client_for_local_compaction(&self) -> Option<LocalCompaction> {
        let trigger = match self.settings.compaction {
            ClientCompaction::Off => return None,
            ClientCompaction::Automatic(trigger) => Some(u64::from(trigger.unwrap_or(150_000))),
            ClientCompaction::Local(trigger) => Some(u64::from(trigger)),
            ClientCompaction::OnOverflow => None,
        };
        let mut settings = self.settings.clone();
        settings.compaction = ClientCompaction::Off;
        Some(LocalCompaction {
            trigger,
            client: Box::new(Self::new(settings)),
        })
    }

    fn requires_local_compaction(&self) -> bool {
        matches!(self.settings.compaction, ClientCompaction::Local(_))
    }

    async fn count_input_tokens(&self, request: &Request<'_>) -> Result<Option<u64>, ModelError> {
        self.request_count(request, None).await
    }

    async fn count_input_tokens_with_tool_search(
        &self,
        request: &Request<'_>,
        catalog: ToolSearchCatalog<'_>,
    ) -> Result<Option<u64>, ModelError> {
        self.request_count(request, Some(catalog)).await
    }

    async fn send(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        self.send_with_usage(request, on_text)
            .await
            .map(|(response, _)| response)
    }

    async fn send_with_usage(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.stream_with_updates(request, None, &mut |update| {
            if let ModelUpdate::Text(text) = update {
                on_text(text);
            }
        })
        .await
    }

    async fn send_with_tool_search(
        &self,
        request: &Request<'_>,
        catalog: ToolSearchCatalog<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.stream_with_updates(request, Some(catalog), &mut |update| {
            if let ModelUpdate::Text(text) = update {
                on_text(text);
            }
        })
        .await
    }

    async fn stream_with_updates(
        &self,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        on_update: &mut (dyn for<'t> FnMut(ModelUpdate<'t>) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.request_send(request, catalog, on_update).await
    }
}
