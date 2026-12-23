use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

#[derive(Clone)]
pub struct RecordedCheckout {
    pub origin: PathBuf,
    pub root: PathBuf,
    pub(super) binding: RecordedBinding,
}

#[derive(Clone)]
pub(super) enum RecordedBinding {
    Git {
        base: String,
        repository: String,
        checkout: Option<String>,
    },
    Hook {
        origin_identity: String,
        root_identity: String,
    },
}

impl RecordedCheckout {
    pub fn encode(&self) -> io::Result<Value> {
        let path = |path: &Path| {
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| io::Error::other("saved worktree paths must be UTF-8"))
        };
        let mut value = json!({
            "origin": path(&self.origin)?,
            "root": path(&self.root)?,
        });
        match &self.binding {
            RecordedBinding::Git {
                base,
                repository,
                checkout,
            } => {
                value["base"] = json!(base);
                value["repository"] = json!(repository);
                value["checkout"] = json!(checkout);
            }
            RecordedBinding::Hook {
                origin_identity,
                root_identity,
            } => {
                value["hook"] =
                    json!({"originIdentity":origin_identity,"rootIdentity":root_identity});
            }
        }
        Ok(value)
    }

    pub fn decode(value: &Value) -> io::Result<Self> {
        fn text<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
            value[field]
                .as_str()
                .filter(|text| !text.is_empty())
                .ok_or_else(|| io::Error::other("invalid saved worktree metadata"))
        }
        let binding = if let Some(hook) = value.get("hook") {
            RecordedBinding::Hook {
                origin_identity: text(hook, "originIdentity")?.into(),
                root_identity: text(hook, "rootIdentity")?.into(),
            }
        } else {
            let base = text(value, "base")?;
            if !matches!(base.len(), 40 | 64) || !base.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(io::Error::other("invalid saved worktree base commit"));
            }
            RecordedBinding::Git {
                base: base.into(),
                repository: text(value, "repository")?.into(),
                checkout: serde_json::from_value(
                    value
                        .get("checkout")
                        .ok_or_else(|| io::Error::other("missing saved worktree checkout state"))?
                        .clone(),
                )?,
            }
        };
        let origin: PathBuf = text(value, "origin")?.into();
        let root: PathBuf = text(value, "root")?.into();
        if !origin.is_absolute() || !root.is_absolute() || origin.starts_with(&root) {
            return Err(io::Error::other("invalid saved worktree directory"));
        }
        Ok(Self {
            origin,
            root,
            binding,
        })
    }

    pub fn mark_removed(&mut self) {
        if let RecordedBinding::Git { checkout, .. } = &mut self.binding {
            *checkout = None;
        }
    }
}
