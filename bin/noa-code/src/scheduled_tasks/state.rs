use super::Cron;
use super::durable;
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::DYNAMIC;
use crate::managed_sessions::random_session_id;

#[derive(Default)]
pub(super) struct State {
    pub(super) enabled: bool,
    pub(super) bundled_loop: bool,
    pub(super) keepalive: bool,
    pub(super) defaults: Vec<(PathBuf, PathBuf)>,
    pub(super) jobs: BTreeMap<String, Job>,
    pub(super) project: Option<durable::Store>,
    pub(super) turn: Option<Dynamic>,
    pub(super) mcp_wakeup: Option<McpWakeup>,
}

pub(super) struct McpWakeup {
    pub(super) id: String,
    pub(super) scheduled_for: i64,
    pub(super) next_fire_at: f64,
    pub(super) prompt: String,
}

pub(super) struct Job {
    pub(super) next: i64,
    pub(super) prompt: String,
    pub(super) schedule: Schedule,
}

pub(super) enum Schedule {
    Cron { cron: Cron, expires: Option<i64> },
    Wakeup(Dynamic),
}

#[derive(Clone)]
pub(super) struct Dynamic {
    pub(super) id: String,
    pub(super) expires: i64,
    pub(super) original: String,
    pub(super) iteration: u64,
    pub(super) kept_alive: bool,
}

impl Dynamic {
    fn record(&self) -> Value {
        json!({
            "id":self.id,"expires":self.expires,"original":self.original,
            "iteration":self.iteration,"kept_alive":self.kept_alive,
        })
    }

    pub(super) fn from_record(record: &Value) -> Option<Self> {
        Some(Self {
            id: record["id"]
                .as_str()
                .filter(|id| valid_job_id(id))?
                .to_owned(),
            expires: record["expires"].as_i64()?,
            original: record["original"].as_str()?.to_owned(),
            iteration: record["iteration"]
                .as_u64()
                .filter(|number| (1..u64::MAX).contains(number))?,
            kept_alive: record["kept_alive"].as_bool()?,
        })
    }
}

impl State {
    pub(super) fn snapshot(&self, include_loop: bool) -> Vec<Value> {
        let jobs = self
            .jobs
            .iter()
            .filter_map(|(id, job)| match &job.schedule {
                Schedule::Cron { cron, expires } => Some(json!({
                    "id": id, "cron": cron.expression, "prompt": job.prompt,
                    "next": job.next, "expires": expires,
                })),
                Schedule::Wakeup(dynamic) => {
                    include_loop.then(|| json!({"wakeup": dynamic.record(), "next": job.next}))
                }
            });
        let turn = self.turn.as_ref().filter(|_| include_loop);
        jobs.chain(turn.map(|dynamic| json!({"loop_turn": dynamic.record()})))
            .collect()
    }

    pub(super) fn add_wakeup(&mut self, dynamic: Dynamic, next: i64) {
        self.jobs.insert(
            dynamic.id.clone(),
            Job {
                next,
                prompt: if dynamic.original.is_empty() {
                    DYNAMIC.into()
                } else {
                    dynamic.original.clone()
                },
                schedule: Schedule::Wakeup(dynamic),
            },
        );
    }
}

pub(super) fn valid_job_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn new_id(state: &State) -> io::Result<String> {
    loop {
        let random = random_session_id()?;
        let id = &random[..8];
        if !state.jobs.contains_key(id)
            && state.mcp_wakeup.as_ref().is_none_or(|job| job.id != id)
            && state
                .project
                .as_ref()
                .is_none_or(|project| !project.jobs.contains_key(id))
        {
            return Ok(id.into());
        }
    }
}

pub(super) fn hook_job(id: &str, cron: &str, prompt: &str, recurring: bool) -> Value {
    let prompt = prompt.char_indices().nth(1000).map_or_else(
        || prompt.to_owned(),
        |(index, _)| {
            format!(
                "{}… [+{} chars]",
                &prompt[..index],
                prompt[index..].chars().count()
            )
        },
    );
    json!({"id":id,"schedule":cron,"prompt":prompt,"recurring":recurring})
}
