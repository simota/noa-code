use std::io::{self, Read};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};

use super::{ANTHROPIC_EXTRA_BODY, CONTEXT_BETA};

type ModelEnvironmentReader<T> = Arc<dyn Fn() -> T + Send + Sync>;

pub(crate) fn supported_beta_flags(mut betas: Vec<String>) -> Vec<String> {
    betas.retain(|beta| {
        let supported = beta == CONTEXT_BETA;
        if !supported {
            eprintln!("noa-code: unsupported --betas value. Supported beta: {CONTEXT_BETA}");
        }
        supported
    });
    betas
}

pub(super) fn configured_betas(value: &str, flags: &[String]) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .chain(flags.iter().map(String::as_str))
        .map(str::to_owned)
        .collect()
}

pub(super) fn live_model_environment<T: Clone + Send + 'static>(
    settings: &crate::settings::Settings,
    key: &'static str,
    initial: Option<String>,
    current: T,
    parse: impl Fn(&str) -> T + Send + 'static,
) -> Option<ModelEnvironmentReader<T>> {
    let read = settings.model_environment_reader(key)?;
    let state = Mutex::new((read, initial, current, parse));
    Some(Arc::new(move || {
        let mut state = state.lock().expect("Anthropic request configuration");
        let (read, initial, current, parse) = &mut *state;
        if let Some(value) = read()
            && initial.as_ref() != Some(&value)
        {
            *current = parse(&value);
            *initial = Some(value);
        }
        current.clone()
    }))
}

pub(super) fn initial_extra_body(
    settings: &crate::settings::Settings,
) -> (Option<String>, Map<String, Value>) {
    if let Some(value) = settings.configured_extra_body() {
        return (Some(value.to_owned()), parse_extra_body(value));
    }
    if let Some(fields) = &settings.carried_extra_body {
        return (None, fields.clone());
    }
    let value = std::env::var(ANTHROPIC_EXTRA_BODY).ok();
    let fields = parse_extra_body(value.as_deref().unwrap_or_default());
    (value, fields)
}

pub(crate) fn extra_body_before_model_selection(
    settings: &crate::settings::Settings,
) -> Map<String, Value> {
    settings
        .model_environment_reader(ANTHROPIC_EXTRA_BODY)
        .and_then(|mut read| read())
        .map_or_else(
            || initial_extra_body(settings).1,
            |value| parse_extra_body(&value),
        )
}

pub(super) fn parse_extra_body(value: &str) -> Map<String, Value> {
    if value.is_empty() {
        return Map::new();
    }
    serde_json::from_str(value).unwrap_or_else(|_| {
        eprintln!("noa-code: {ANTHROPIC_EXTRA_BODY} must be a JSON object");
        Map::new()
    })
}

pub(crate) fn read_extra_body(input: impl Read) -> io::Result<Map<String, Value>> {
    serde_json::from_slice(&read_extra_body_bytes(input)?)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid request body handoff"))
}

pub(crate) fn read_extra_body_bytes(input: impl Read) -> io::Result<Vec<u8>> {
    const LIMIT: usize = crate::settings::MAX_BYTES * 8;
    let mut bytes = Vec::new();
    input.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(io::Error::other(
            "request body handoff exceeded the size limit",
        ));
    }
    Ok(bytes)
}
