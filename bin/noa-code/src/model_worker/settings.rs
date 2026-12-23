use super::*;

#[derive(Clone)]
pub(crate) struct Settings {
    pub(crate) backend: Backend,
    pub(crate) api: Api,
    pub(crate) model: String,
    pub(crate) effort: String,
    pub(crate) compaction: ClientCompaction,
    pub(crate) thinking: ThinkingConfig,
    pub(crate) cache_ttl: CacheTtl,
}

impl Settings {
    pub(super) fn encode(&self) -> Value {
        let thinking = self.thinking;
        let mut api = self.api.gateway_snapshot().encode();
        api["extra_body"] = Value::Object(self.api.extra_body.clone());
        api["betas"] = json!(self.api.betas);
        self.api.write_model_configuration(&mut api);
        json!({
            "backend": self.backend.name(),
            "api": api,
            "model": self.model,
            "effort": self.effort,
            "trigger": match self.compaction {
                ClientCompaction::Off => Value::Null,
                ClientCompaction::Automatic(None) => json!("default"),
                ClientCompaction::Automatic(Some(tokens)) => json!(tokens),
                ClientCompaction::Local(tokens) => json!({"local":tokens}),
                ClientCompaction::OnOverflow => json!("overflow"),
            },
            "thinking": {
                "mode": match thinking.mode {
                    ThinkingMode::Auto => "auto",
                    ThinkingMode::Adaptive => "adaptive",
                    ThinkingMode::Enabled => "enabled",
                    ThinkingMode::Disabled => "disabled",
                },
                "budget": thinking.budget,
                "display": thinking.display.map(|display| match display {
                    ThinkingDisplay::Summarized => "summarized",
                    ThinkingDisplay::Omitted => "omitted",
                    ThinkingDisplay::Highlights => "highlights",
                }),
                "omit": thinking.omit,
                "fixed_legacy": thinking.fixed_legacy,
            },
            "cache_ttl": match self.cache_ttl {
                CacheTtl::Disabled => "disabled",
                CacheTtl::FiveMinutes => "5m",
                CacheTtl::OneHour => "1h",
            },
        })
    }

    pub(super) fn decode(mut value: Value) -> io::Result<Self> {
        let thinking = &value["thinking"];
        let thinking = ThinkingConfig {
            mode: match thinking["mode"].as_str() {
                Some("auto") => ThinkingMode::Auto,
                Some("adaptive") => ThinkingMode::Adaptive,
                Some("enabled") => ThinkingMode::Enabled,
                Some("disabled") => ThinkingMode::Disabled,
                _ => return Err(invalid_frame()),
            },
            budget: optional_u32(&thinking["budget"])?,
            display: match thinking["display"].as_str() {
                None if thinking["display"].is_null() => None,
                Some("summarized") => Some(ThinkingDisplay::Summarized),
                Some("omitted") => Some(ThinkingDisplay::Omitted),
                Some("highlights") => Some(ThinkingDisplay::Highlights),
                _ => return Err(invalid_frame()),
            },
            omit: thinking["omit"].as_bool().ok_or_else(invalid_frame)?,
            fixed_legacy: thinking["fixed_legacy"]
                .as_bool()
                .ok_or_else(invalid_frame)?,
        };
        let mut api_frame = take(&mut value, "api");
        let mut api = Api::new(String::new(), String::new());
        api.apply_gateway(GatewaySnapshot::decode(&api_frame, None)?);
        api.extra_body = match take(&mut api_frame, "extra_body") {
            Value::Object(fields) => fields,
            Value::Null => Default::default(),
            _ => return Err(invalid_frame()),
        };
        api.betas = decode_betas(take(&mut api_frame, "betas"))?;
        api.read_model_configuration(&api_frame)?;
        Ok(Self {
            backend: match value["backend"].as_str() {
                Some("anthropic") => Backend::Anthropic,
                Some("openai") => Backend::Openai,
                _ => return Err(invalid_frame()),
            },
            api,
            model: string(take(&mut value, "model"))?,
            effort: string(take(&mut value, "effort"))?,
            compaction: match value["trigger"].as_str() {
                Some("default") => ClientCompaction::Automatic(None),
                Some("overflow") => ClientCompaction::OnOverflow,
                _ if value["trigger"].is_object() => ClientCompaction::Local(
                    optional_u32(&value["trigger"]["local"])?.ok_or_else(invalid_frame)?,
                ),
                _ => optional_u32(&value["trigger"])?.map_or(ClientCompaction::Off, |tokens| {
                    ClientCompaction::Automatic(Some(tokens))
                }),
            },
            thinking,
            cache_ttl: match value["cache_ttl"].as_str() {
                Some("disabled") => CacheTtl::Disabled,
                Some("5m") => CacheTtl::FiveMinutes,
                Some("1h") => CacheTtl::OneHour,
                _ => return Err(invalid_frame()),
            },
        })
    }

    pub(crate) fn client(self) -> Box<dyn ModelClient> {
        self.backend.compacting_client(
            self.api,
            self.model,
            self.effort,
            self.compaction,
            self.thinking,
            (self.cache_ttl, None),
        )
    }
}
