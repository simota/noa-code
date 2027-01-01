use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use noa_code_core::InvokedSkillBody;
use serde_json::{Value, json};

use super::{
    FileCheckpointRef, decode_invoked_skill, encode_invoked_skill, field, invalid, take_field,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewBaseline {
    pub tree: String,
    pub untracked: BTreeSet<PathBuf>,
}

impl ReviewBaseline {
    pub(super) fn encode(&self) -> Value {
        let paths: Vec<_> = self
            .untracked
            .iter()
            .map(|path| encode_review_path(path))
            .collect();
        json!({"tree": self.tree, "untracked": paths})
    }

    pub(super) fn decode(mut value: Value) -> io::Result<Self> {
        let tree = take_field(&mut value, "tree")?;
        if !matches!(tree.len(), 40 | 64) || !tree.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid("invalid session review tree ID"));
        }
        let Value::Array(paths) = value["untracked"].take() else {
            return Err(invalid(
                "missing untracked paths in session review baseline",
            ));
        };
        let mut untracked = BTreeSet::new();
        for path in paths {
            untracked.insert(decode_review_path(path)?);
        }
        Ok(Self { tree, untracked })
    }
}

fn encode_review_path(path: &Path) -> Value {
    match path.to_str() {
        Some(path) => json!(path),
        None => json!(path.as_os_str().as_bytes()),
    }
}

fn decode_review_path(value: Value) -> io::Result<PathBuf> {
    let path = match value {
        Value::String(text) => PathBuf::from(text),
        bytes => PathBuf::from(OsString::from_vec(serde_json::from_value(bytes)?)),
    };
    if path.as_os_str().is_empty()
        || path.as_os_str().as_bytes().contains(&0)
        || !path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return Err(invalid("invalid untracked path in session review baseline"));
    }
    Ok(path)
}

#[derive(Clone)]
pub struct SessionConfig {
    pub cwd: PathBuf,
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub permissions: String,
    pub compaction: bool,
    pub system: String,
    pub agent: Option<SessionAgent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionAgent {
    pub name: String,
    pub tools: Option<Vec<String>>,
    pub disallowed_tools: Vec<String>,
}

impl SessionAgent {
    pub(super) fn decode(value: &Value) -> io::Result<Option<Self>> {
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(Self {
            name: field(value, "name")?.to_owned(),
            tools: serde_json::from_value(value["tools"].clone())?,
            disallowed_tools: serde_json::from_value(value["disallowedTools"].clone())?,
        }))
    }

    pub(super) fn encode(&self) -> Value {
        json!({"name": self.name, "tools": self.tools, "disallowedTools": self.disallowed_tools})
    }
}

#[derive(Clone)]
pub struct TaskInput {
    pub text: String,
    pub findings: Option<String>,
    pub handoff: Option<String>,
    pub checkpoint: Option<String>,
    pub message_uuid: Option<String>,
    pub turn_effort: Option<String>,
    pub invoked_skills: Vec<InvokedSkillBody>,
}

impl TaskInput {
    pub fn from_text(text: String) -> Self {
        Self {
            text,
            findings: None,
            handoff: None,
            checkpoint: None,
            message_uuid: None,
            turn_effort: None,
            invoked_skills: Vec::new(),
        }
    }

    pub(super) fn encode(&self) -> Value {
        let mut record = json!({
            "text": self.text, "findings": self.findings, "handoff": self.handoff,
            "checkpoint": self.checkpoint, "message_uuid": self.message_uuid,
        });
        if let Some(effort) = &self.turn_effort {
            record["turn_effort"] = json!(effort);
        }
        if !self.invoked_skills.is_empty() {
            record["invoked_skills"] = Value::Array(
                self.invoked_skills
                    .iter()
                    .map(encode_invoked_skill)
                    .collect(),
            );
        }
        record
    }

    pub(super) fn decode(mut value: Value) -> io::Result<Self> {
        if !value.is_object() {
            return Err(invalid("invalid session task input"));
        }
        let mut field = |key: &str| match value[key].take() {
            Value::Null => Ok(None),
            Value::String(text) => Ok(Some(text)),
            _ => Err(invalid(format!("invalid session task {key}"))),
        };
        let findings = field("findings")?;
        let handoff = field("handoff")?;
        let checkpoint = field("checkpoint")?;
        let message_uuid = field("message_uuid")?;
        let turn_effort = field("turn_effort")?;
        let invoked_skills = match value["invoked_skills"].take() {
            Value::Null => Vec::new(),
            Value::Array(skills) => skills
                .iter()
                .map(decode_invoked_skill)
                .collect::<io::Result<_>>()?,
            _ => return Err(invalid("invalid invoked skills in session task")),
        };
        Ok(Self {
            text: take_field(&mut value, "text")?,
            findings,
            handoff,
            checkpoint,
            message_uuid,
            turn_effort,
            invoked_skills,
        })
    }

    pub fn file_checkpoint(&self) -> Option<FileCheckpointRef> {
        Some(FileCheckpointRef {
            backup: self.checkpoint.clone()?,
            message_uuid: self.message_uuid.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionWorktree {
    pub origin: PathBuf,
    pub root: PathBuf,
    pub name: Option<String>,
    pub origin_identity: String,
    pub root_identity: String,
    pub initial_head: Option<String>,
}

impl SessionWorktree {
    pub(super) fn validate(&self) -> io::Result<()> {
        if !self.origin.is_absolute()
            || !self.root.is_absolute()
            || self.origin.to_str().is_none()
            || self.root.to_str().is_none()
            || self.origin.starts_with(&self.root)
            || self.origin_identity.is_empty()
            || self.root_identity.is_empty()
        {
            return Err(invalid("invalid saved worktree binding"));
        }
        Ok(())
    }

    pub fn encode(&self) -> Value {
        json!({
            "origin":self.origin,
            "root":self.root,
            "name":self.name,
            "originIdentity":self.origin_identity,
            "rootIdentity":self.root_identity,
            "initialHead":self.initial_head,
        })
    }

    pub fn decode(value: &Value) -> io::Result<Self> {
        let worktree = Self {
            origin: field(value, "origin")?.into(),
            root: field(value, "root")?.into(),
            name: serde_json::from_value(value["name"].clone())?,
            origin_identity: field(value, "originIdentity")?.into(),
            root_identity: field(value, "rootIdentity")?.into(),
            initial_head: serde_json::from_value(value["initialHead"].clone())?,
        };
        worktree.validate()?;
        Ok(worktree)
    }
}
