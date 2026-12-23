use super::*;

pub(super) enum Action {
    Send,
    Count,
}

pub(super) struct Call {
    pub(super) action: Action,
    pub(super) system: String,
    pub(super) tools: Vec<ToolSpec>,
    pub(super) catalog: Option<(String, Vec<ToolSpec>)>,
}

impl Call {
    pub(super) fn encode(
        action: Action,
        request: &Request<'_>,
        catalog: Option<ToolSearchCatalog<'_>>,
        history: &mut History,
    ) -> Value {
        let tools = |items: &[ToolSpec]| {
            items
                .iter()
                .map(|item| {
                    json!({
                        "name": item.name,
                        "description": item.description,
                        "input_schema": item.input_schema,
                    })
                })
                .collect::<Vec<_>>()
        };
        json!({
            "action": match action { Action::Count => "Count", Action::Send => "Send" },
            "system": request.system,
            "tools": tools(request.tools),
            "history": history.prepare(request.messages),
            "catalog": catalog.map(|catalog| json!({
                "name": catalog.search_name, "definitions": tools(catalog.definitions),
            })),
        })
    }

    pub(super) fn decode(mut value: Value, history: &mut History) -> io::Result<Self> {
        let tools = |items: Value| {
            array(items)?
                .into_iter()
                .map(|mut item| {
                    Ok(ToolSpec {
                        name: string(take(&mut item, "name"))?,
                        description: string(take(&mut item, "description"))?,
                        input_schema: take(&mut item, "input_schema"),
                    })
                })
                .collect::<io::Result<_>>()
        };
        let catalog = if value["catalog"].is_null() {
            None
        } else {
            let mut catalog = take(&mut value, "catalog");
            Some((
                string(take(&mut catalog, "name"))?,
                tools(take(&mut catalog, "definitions"))?,
            ))
        };
        let call = Self {
            action: match value["action"].as_str() {
                Some("Count") => Action::Count,
                Some("Send") => Action::Send,
                _ => return Err(invalid_frame()),
            },
            system: string(take(&mut value, "system"))?,
            tools: tools(take(&mut value, "tools"))?,
            catalog,
        };
        history.receive(take(&mut value, "history"))?;
        Ok(call)
    }
}

pub(super) enum Reply {
    Text(String),
    ToolCall(String),
    ServerTool { model: Option<String>, block: Value },
    AdvisorPairingRejected,
    Response(Response, TokenUsage),
    Count(Option<u64>),
    Error(ModelError),
    Conversation(ConversationStep),
    Schedule(TurnStep),
}

impl Reply {
    pub(super) fn encode(self) -> Value {
        match self {
            Self::Text(text) => json!({"Text":text}),
            Self::ToolCall(name) => json!({"ToolCall":name}),
            Self::ServerTool { model, block } => {
                json!({"ServerTool":{"model":model,"block":block}})
            }
            Self::AdvisorPairingRejected => json!({"AdvisorPairingRejected":true}),
            Self::Count(count) => json!({"Count":count}),
            Self::Error(error) => json!({"Error":encode_error(error)}),
            Self::Conversation(step) => json!({"Conversation":step.encode()}),
            Self::Schedule(step) => json!({"Schedule":schedule::encode_step(step)}),
            Self::Response(response, usage) => json!({"Response":{
                "message":encode_message(&Message { role: Role::Assistant, blocks: response.blocks }),
                "stop":encode_stop(&response.stop),
                "cached_input_tokens":response.cached_input_tokens,
                "usage":{
                    "input_tokens":usage.input_tokens,
                    "cache_read_input_tokens":usage.cache_read_input_tokens,
                    "cache_write_input_tokens":usage.cache_write_input_tokens,
                    "output_tokens":usage.output_tokens,
                    "web_search_requests":usage.web_search_requests,
                    "web_search_pricing":usage.web_search_pricing.map(noa_code_core::WebSearchPricing::as_str),
                    "speed":usage.fast.then_some("fast"),
                    "one_hour_cache_write_input_tokens":usage.one_hour_cache_write_input_tokens,
                    "inference_geo":usage.inference_geo.map(InferenceGeo::as_str),
                    "advisor_usage":usage.encode_advisor_usage(),
                },
            }}),
        }
    }

    pub(super) fn decode(mut value: Value) -> io::Result<Self> {
        if let Some(text) = value.get_mut("Text") {
            return Ok(Self::Text(string(text.take())?));
        }
        if let Some(name) = value.get_mut("ToolCall") {
            return Ok(Self::ToolCall(string(name.take())?));
        }
        if let Some(update) = value.get_mut("ServerTool") {
            let model =
                serde_json::from_value(take(update, "model")).map_err(|_| invalid_frame())?;
            let block = take(update, "block");
            if !block.is_object() {
                return Err(invalid_frame());
            }
            return Ok(Self::ServerTool { model, block });
        }
        if value["AdvisorPairingRejected"] == true {
            return Ok(Self::AdvisorPairingRejected);
        }
        if let Some(count) = value.get("Count") {
            return Ok(Self::Count(optional_u64(count)?));
        }
        if let Some(error) = value.get_mut("Error") {
            return Ok(Self::Error(decode_error(error.take())?));
        }
        if let Some(step) = value.get_mut("Conversation") {
            return Ok(Self::Conversation(ConversationStep::decode(step.take())?));
        }
        if let Some(step) = value.get_mut("Schedule") {
            return Ok(Self::Schedule(schedule::decode_step(step.take())?));
        }
        let response = value.get_mut("Response").ok_or_else(invalid_frame)?;
        let blocks = decode_message(take(response, "message"))?.blocks;
        let stop = decode_stop(&response["stop"])?.ok_or_else(invalid_frame)?;
        let cached_input_tokens = optional_u64(&response["cached_input_tokens"])?;
        let usage = &response["usage"];
        Ok(Self::Response(
            Response {
                blocks,
                stop,
                cached_input_tokens,
            },
            TokenUsage {
                input_tokens: optional_u64(&usage["input_tokens"])?,
                cache_read_input_tokens: optional_u64(&usage["cache_read_input_tokens"])?,
                cache_write_input_tokens: optional_u64(&usage["cache_write_input_tokens"])?,
                output_tokens: optional_u64(&usage["output_tokens"])?,
                web_search_requests: optional_u64(&usage["web_search_requests"])?,
                web_search_pricing: usage["web_search_pricing"]
                    .as_str()
                    .and_then(noa_code_core::WebSearchPricing::parse),
                fast: usage["speed"] == "fast",
                one_hour_cache_write_input_tokens: optional_u64(
                    &usage["one_hour_cache_write_input_tokens"],
                )?,
                inference_geo: usage["inference_geo"]
                    .as_str()
                    .and_then(InferenceGeo::parse),
                advisor_usage: TokenUsage::decode_advisor_usage(&usage["advisor_usage"])
                    .ok_or_else(invalid_frame)?,
            },
        ))
    }
}

fn encode_error(error: ModelError) -> Value {
    match error {
        ModelError::Http {
            status,
            body,
            retry_after,
        } => json!({"Http":{
            "status":status,"body":body,
            "retry_after":retry_after.map(|delay| [delay.as_secs(), u64::from(delay.subsec_nanos())]),
        }}),
        ModelError::Transport(detail) => json!({"Transport":detail}),
        ModelError::Unavailable(detail) => json!({"Unavailable":detail}),
        ModelError::Protocol(detail) => json!({"Protocol":detail}),
        ModelError::ContextOverflow(detail) => json!({"ContextOverflow":detail}),
        ModelError::BudgetExceeded => json!("BudgetExceeded"),
    }
}

fn decode_error(value: Value) -> io::Result<ModelError> {
    if value == "BudgetExceeded" {
        return Ok(ModelError::BudgetExceeded);
    }
    let Value::Object(fields) = value else {
        return Err(invalid_frame());
    };
    let (kind, mut detail) = fields.into_iter().next().ok_or_else(invalid_frame)?;
    Ok(match kind.as_str() {
        "Http" => ModelError::Http {
            status: detail["status"]
                .as_u64()
                .and_then(|status| u16::try_from(status).ok())
                .ok_or_else(invalid_frame)?,
            body: string(take(&mut detail, "body"))?,
            retry_after: if detail["retry_after"].is_null() {
                None
            } else if let Value::Array(parts) = take(&mut detail, "retry_after")
                && let [seconds, nanos] = parts.as_slice()
            {
                let nanos = nanos
                    .as_u64()
                    .filter(|nanos| *nanos < 1_000_000_000)
                    .ok_or_else(invalid_frame)?;
                Some(Duration::new(
                    seconds.as_u64().ok_or_else(invalid_frame)?,
                    nanos as u32,
                ))
            } else {
                return Err(invalid_frame());
            },
        },
        "Transport" => ModelError::Transport(string(detail)?),
        "Unavailable" => ModelError::Unavailable(string(detail)?),
        "Protocol" => ModelError::Protocol(string(detail)?),
        "ContextOverflow" => ModelError::ContextOverflow(string(detail)?),
        _ => return Err(invalid_frame()),
    })
}
