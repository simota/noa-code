use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{component, plugin_id};

pub(super) struct Dependency {
    pub id: String,
    pub version: Option<String>,
}

#[derive(Default)]
pub(super) struct ReverseDependencies(BTreeMap<String, BTreeSet<String>>);

impl ReverseDependencies {
    pub(super) fn add(&mut self, required: &str, dependent: &str) {
        self.0
            .entry(required.into())
            .or_default()
            .insert(dependent.into());
    }

    pub(super) fn direct(&self, id: &str) -> impl DoubleEndedIterator<Item = &str> {
        self.0.get(id).into_iter().flatten().map(String::as_str)
    }

    pub(super) fn disable_first(&self, id: &str) -> Vec<String> {
        let mut visited = BTreeSet::new();
        let mut stack = vec![(id, false)];
        let mut order = Vec::new();
        while let Some((current, expanded)) = stack.pop() {
            if expanded {
                if current != id {
                    order.push(current.to_owned());
                }
            } else if visited.insert(current) {
                stack.push((current, true));
                stack.extend(
                    self.direct(current)
                        .rev()
                        .map(|dependent| (dependent, false)),
                );
            }
        }
        order
    }
}

impl Dependency {
    pub(super) fn declared(
        entry: Option<&Value>,
        manifest: Option<&Value>,
        marketplace: &str,
    ) -> Result<Vec<Self>, String> {
        let mut dependencies = Self::read_list(entry, marketplace)?;
        dependencies.extend(Self::read_list(manifest, marketplace)?);
        Ok(dependencies)
    }

    pub(super) fn matches_version(&self, installed: Option<&str>) -> Result<bool, &'static str> {
        let Some(requirement) = self.version.as_deref() else {
            return Ok(true);
        };
        let Some(installed) = installed.and_then(exact_version) else {
            return Ok(false);
        };
        let requirement = requirement.trim();
        if requirement == "*" {
            return Ok(!installed.contains('-'));
        }
        let expected = exact_version(requirement.strip_prefix('=').unwrap_or(requirement))
            .ok_or("semantic-version range resolution is unavailable")?;
        Ok(expected == installed)
    }

    pub(super) fn read_list(value: Option<&Value>, marketplace: &str) -> Result<Vec<Self>, String> {
        let Some(value) = value else {
            return Ok(Vec::new());
        };
        value
            .as_array()
            .ok_or("Plugin dependencies must be an array")?
            .iter()
            .map(|value| Self::parse(value, marketplace))
            .collect()
    }

    fn parse(value: &Value, marketplace: &str) -> Result<Self, String> {
        let (name, market, version) = if let Some(name) = value.as_str() {
            match plugin_id(name) {
                Some((name, market)) => (name, market, None),
                None => (name, marketplace, None),
            }
        } else if let Some(object) = value.as_object() {
            let name = object
                .get("name")
                .and_then(Value::as_str)
                .ok_or("Plugin dependency requires a name")?;
            let field = |key| {
                object
                    .get(key)
                    .map(|value| {
                        value
                            .as_str()
                            .filter(|value| !value.trim().is_empty())
                            .ok_or_else(|| {
                                format!("Plugin dependency {key} must be a nonempty string")
                            })
                    })
                    .transpose()
            };
            (
                name,
                field("marketplace")?.unwrap_or(marketplace),
                field("version")?,
            )
        } else {
            return Err("Plugin dependency must be a name or object".into());
        };
        let id = format!("{name}@{market}");
        if !component(name)
            || (market != "inline" || marketplace != "inline") && plugin_id(&id).is_none()
        {
            return Err("Invalid plugin dependency identifier".into());
        }
        Ok(Self {
            id,
            version: version.map(str::to_owned),
        })
    }
}

fn exact_version(value: &str) -> Option<&str> {
    let value = value.trim().strip_prefix('v').unwrap_or(value.trim());
    let base = value.split('+').next()?;
    let core = base.split('-').next()?;
    let parts: Vec<_> = core.split('.').collect();
    (parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (part.len() == 1 || !part.starts_with('0'))
        })
        && base
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte)))
    .then_some(base)
}
