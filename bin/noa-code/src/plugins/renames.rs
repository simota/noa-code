use std::collections::BTreeSet;

use serde_json::{Map, Value};

pub(super) fn resolve<'a>(
    renames: &'a Map<String, Value>,
    plugins: &[Value],
    old_name: &str,
) -> Result<Option<&'a str>, &'static str> {
    let mut visited = BTreeSet::new();
    let mut name = renames
        .get_key_value(old_name)
        .ok_or("target-missing")?
        .0
        .as_str();
    loop {
        if !visited.insert(name) {
            return Err("cycle");
        }
        match renames.get(name) {
            Some(Value::Null) => return Ok(None),
            Some(Value::String(target)) if valid_target(target) => name = target,
            Some(_) => return Err("invalid-target"),
            None if plugins.iter().any(|entry| entry["name"] == name) => return Ok(Some(name)),
            None => return Err("target-missing"),
        }
    }
}

pub(super) fn valid_target(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}
