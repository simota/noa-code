use std::path::PathBuf;

use noa_code_tools::SkillOrigin;
use serde_json::{Value, json};

use super::{Job, Kind, Tasks};
use crate::tui;

pub(crate) struct SubagentTask {
    pub id: String,
    pub label: String,
    pub status: &'static str,
    pub transcript: TaskTranscript,
}

pub(crate) enum TaskTranscript {
    Live(tui::transcript::Live),
    Saved(PathBuf),
}

impl Tasks {
    pub fn hook_tasks(&self) -> Vec<Value> {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .running
            .values()
            .map(|job| {
                let description = job.description.char_indices().nth(1000).map_or_else(
                    || job.description.clone(),
                    |(index, _)| {
                        format!(
                            "{}… [+{} chars]",
                            &job.description[..index],
                            job.description[index..].chars().count()
                        )
                    },
                );
                let status = if job.interrupt.requested() || job.is_shutting_down() {
                    "stopping"
                } else if job
                    .mcp
                    .as_ref()
                    .is_some_and(|task| task.question.is_deferred())
                {
                    "awaiting input"
                } else if job.is_idle() {
                    "idle"
                } else {
                    "running"
                };
                let mut entry = json!({
                    "id": job.id,
                    "type": match job.kind {
                        Kind::Agent => "subagent",
                        Kind::Shell { .. } => "bash",
                        Kind::Monitor => "monitor",
                        Kind::Mcp => "mcp",
                    },
                    "status": status,
                    "description": description,
                });
                if job.kind == Kind::Agent {
                    entry["agent_type"] = json!(job.agent_type);
                }
                if job.is_teammate() {
                    entry["type"] = json!("teammate");
                }
                if let Some(name) = &job.name {
                    entry["name"] = json!(name);
                }
                if let Some(parent) = job.ancestors.last() {
                    entry["parent_task_id"] = json!(parent);
                }
                entry
            })
            .collect()
    }

    pub fn running_skill(&self, origin: &SkillOrigin) -> bool {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .running
            .values()
            .any(|job| job.skill.as_ref() == Some(origin))
    }

    pub(crate) fn subagent_tasks(&self) -> Vec<SubagentTask> {
        let data = self.0.data.lock().expect("background tasks");
        data.running
            .values()
            .filter_map(|job| {
                Some(SubagentTask {
                    id: job.id.clone(),
                    label: job.label.clone(),
                    status: if job.interrupt.requested() {
                        "stopping"
                    } else {
                        "running"
                    },
                    transcript: TaskTranscript::Live(job.subagent.as_ref()?.transcript.clone()),
                })
            })
            .chain(data.finished.iter().rev().filter_map(|job| {
                Some(SubagentTask {
                    id: job.id.clone(),
                    label: job.label.clone(),
                    status: job.status,
                    transcript: TaskTranscript::Live(job.subagent_transcript.clone()?),
                })
            }))
            .collect()
    }

    pub(crate) fn has_live_agent_or_workflow_work(&self) -> bool {
        let data = self.0.data.lock().expect("background tasks");
        data.running.values().any(|job| job.kind == Kind::Agent)
    }

    pub(crate) fn running_subagent_descriptions(&self) -> Vec<(String, String)> {
        let data = self.0.data.lock().expect("background tasks");
        data.running
            .values()
            .filter(|job| job.kind == Kind::Agent)
            .map(|job| (job.id.clone(), job.label.clone()))
            .collect()
    }

    pub(crate) fn running_subagent(&self, id: &str) -> Option<Job> {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .running
            .get(id)
            .filter(|job| job.subagent.is_some())
            .cloned()
    }
}
