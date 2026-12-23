use super::*;

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run() -> io::Result<()> {
    let mut input = io::BufReader::new(io::stdin().lock());
    let settings = read_frame(&mut input)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Missing model worker settings",
        )
    })?;
    let mut settings = Settings::decode(settings)?;
    let overrides = Arc::new(RwLock::new(RequestOverrides {
        extra_body: std::mem::take(&mut settings.api.extra_body),
        betas: std::mem::take(&mut settings.api.betas),
        advisor_model: settings.api.advisor_model.take(),
        advisor_availability: settings.api.advisor_availability.clone(),
        gateway: Some(settings.api.gateway_snapshot()),
        ..RequestOverrides::default()
    }));
    let effort = overrides
        .read()
        .expect("model worker overrides")
        .turn_effort
        .clone();
    settings.api.turn_effort = Some(Arc::new(move |_, _| {
        effort.read().expect("turn effort").clone()
    }));
    let read = overrides.clone();
    settings.api.extra_body_reader = Some(Arc::new(move || {
        read.read()
            .expect("model worker overrides")
            .extra_body
            .clone()
    }));
    let read = overrides.clone();
    settings.api.beta_reader = Some(Arc::new(move || {
        read.read().expect("model worker overrides").betas.clone()
    }));
    let read = overrides.clone();
    settings.api.advisor_reader = Some(Arc::new(move |_| {
        read.read()
            .expect("model worker overrides")
            .advisor_model
            .clone()
    }));
    let read = overrides.clone();
    settings.api.gateway_reader = Some(Arc::new(move || {
        Ok(read
            .read()
            .expect("model worker overrides")
            .gateway
            .clone()
            .expect("model worker gateway initialized"))
    }));
    let client = settings.client();
    serve(&mut input, client.as_ref(), &overrides, |reply| {
        let mut output = io::stdout().lock();
        write_frame(&mut output, &reply.encode())?;
        output.flush()
    })
    .await
}

#[derive(Default)]
pub(super) struct RequestOverrides {
    pub(super) extra_body: Map<String, Value>,
    pub(super) betas: Vec<String>,
    pub(super) advisor_model: Option<String>,
    pub(super) advisor_availability: noa_code_anthropic::AdvisorAvailability,
    pub(super) advisor_generation: u64,
    pub(super) gateway: Option<GatewaySnapshot>,
    pub(super) turn_effort: Arc<RwLock<Option<String>>>,
}

impl RequestOverrides {
    pub(super) fn update(&mut self, call: &mut Value) -> io::Result<()> {
        let turn_effort = call
            .get_mut("turn_effort")
            .map(|level| string(level.take()))
            .transpose()?;
        *self.turn_effort.write().expect("turn effort") = turn_effort;
        if let Some(fields) = call.get_mut("extra_body") {
            let Value::Object(fields) = fields.take() else {
                return Err(invalid_frame());
            };
            self.extra_body = fields;
        }
        if let Some(fields) = call.get_mut("betas") {
            self.betas = decode_betas(fields.take())?;
        }
        if let Some(model) = call.get_mut("advisor_model") {
            self.advisor_model =
                serde_json::from_value(model.take()).map_err(|_| invalid_frame())?;
        }
        if let Some(generation) = call.get("advisor_generation") {
            let generation = generation.as_u64().ok_or_else(invalid_frame)?;
            if generation != self.advisor_generation {
                self.advisor_generation = generation;
                self.advisor_availability.reset_pairing();
            }
            if call
                .get("advisor_pairing_rejected")
                .map(boolean)
                .transpose()?
                == Some(true)
            {
                self.advisor_availability.restore_pairing_rejection();
            }
        }
        if let Some(gateway) = call.get("gateway") {
            self.gateway = Some(GatewaySnapshot::decode(gateway, self.gateway.as_ref())?);
        }
        Ok(())
    }
}

pub(super) async fn serve(
    input: &mut impl Read,
    client: &dyn ModelClient,
    overrides: &RwLock<RequestOverrides>,
    mut emit: impl FnMut(Reply) -> io::Result<()> + Send,
) -> io::Result<()> {
    let mut turns = conversation::Conversation::default();
    let mut schedule = TurnSchedule::default();
    let mut history = History::default();
    while let Some(mut call) = read_frame(input)? {
        if let Some(command) = call.get_mut("conversation") {
            let reply = turns
                .handle(command.take(), &mut history)
                .map_or_else(|error| Reply::Error(protocol(error)), Reply::Conversation);
            emit(reply)?;
            continue;
        }
        if let Some(command) = call.get_mut("schedule") {
            let reply = schedule::handle(&mut schedule, command.take())
                .map_or_else(Reply::Error, Reply::Schedule);
            emit(reply)?;
            continue;
        }
        overrides
            .write()
            .expect("model worker overrides")
            .update(&mut call)?;
        let call = Call::decode(call, &mut history)?;
        let advisor = overrides
            .read()
            .expect("model worker overrides")
            .advisor_availability
            .clone();
        let pairing_was_rejected = advisor.pairing_rejected();
        let mut write_error = None;
        let reply = respond(call, history.messages(), client, &mut |update| {
            if write_error.is_none()
                && let Err(error) = emit(match update {
                    ModelUpdate::Text(text) => Reply::Text(text.to_owned()),
                    ModelUpdate::ToolCall { name } => Reply::ToolCall(name.to_owned()),
                    ModelUpdate::ServerTool { model, block } => Reply::ServerTool {
                        model: model.map(str::to_owned),
                        block: block.clone(),
                    },
                })
            {
                write_error = Some(error);
            }
        })
        .await;
        if let Some(error) = write_error {
            return Err(error);
        }
        if !pairing_was_rejected && advisor.pairing_rejected() {
            emit(Reply::AdvisorPairingRejected)?;
        }
        emit(reply)?;
    }
    Ok(())
}

pub(super) fn decode_betas(value: Value) -> io::Result<Vec<String>> {
    serde_json::from_value::<Option<Vec<String>>>(value)
        .map(Option::unwrap_or_default)
        .map_err(|_| invalid_frame())
}

async fn respond(
    call: Call,
    messages: &[Message],
    client: &dyn ModelClient,
    on_update: &mut (dyn for<'t> FnMut(ModelUpdate<'t>) + Send),
) -> Reply {
    let catalog = call
        .catalog
        .as_ref()
        .map(|(name, definitions)| ToolSearchCatalog {
            search_name: name,
            definitions,
        });
    let request = Request {
        system: &call.system,
        tools: &call.tools,
        messages,
    };
    match call.action {
        Action::Count => {
            let result = match catalog {
                Some(catalog) => {
                    client
                        .count_input_tokens_with_tool_search(&request, catalog)
                        .await
                }
                None => client.count_input_tokens(&request).await,
            };
            result.map_or_else(Reply::Error, Reply::Count)
        }
        Action::Send => {
            let result = client
                .stream_with_updates(&request, catalog, on_update)
                .await;
            result.map_or_else(Reply::Error, |(response, usage)| {
                Reply::Response(response, usage)
            })
        }
    }
}
