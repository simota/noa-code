use serde_json::Value;

pub(crate) fn attr_str<'a>(attrs: &'a [Value], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|kv| kv["key"].as_str() == Some(key))
        .and_then(|kv| kv["value"]["stringValue"].as_str())
}

pub(crate) fn attr_int(attrs: &[Value], key: &str) -> Option<i64> {
    attrs
        .iter()
        .find(|kv| kv["key"].as_str() == Some(key))
        .and_then(|kv| kv["value"]["intValue"].as_str()?.parse().ok())
}

pub(crate) fn attr_bool(attrs: &[Value], key: &str) -> Option<bool> {
    attrs
        .iter()
        .find(|kv| kv["key"].as_str() == Some(key))
        .and_then(|kv| kv["value"]["boolValue"].as_bool())
}

pub(crate) fn has_attr(attrs: &[Value], key: &str) -> bool {
    attrs.iter().any(|kv| kv["key"].as_str() == Some(key))
}
