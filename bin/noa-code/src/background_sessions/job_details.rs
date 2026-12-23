use std::fs::File;
use std::sync::Arc;
use std::{fs, io};

use noa_code_agent::Session;
use noa_code_tools::AskUserQuestion;
use serde_json::{Map, Value, json};

use super::record_cache::{
    LINKED_REQUESTS, MAIN_AGENTS, QUEUED_PROMPTS, SEARCH_TRANSCRIPTS, cached_record,
    input_first_prompt,
};
use super::{AgentViewResult, Job, MAIN_AGENT, links, pull_requests, shell_job};
use crate::settings;

impl Job {
    pub(super) fn main_agent(&self) -> io::Result<Option<String>> {
        if let Some(bytes) = settings::read_personal_file(&self.path(MAIN_AGENT), &self.run)? {
            let record: Map<String, Value> = serde_json::from_slice(&bytes)?;
            return Ok(record
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned));
        }
        let Some(path) = self.transcript()? else {
            return Ok(None);
        };
        cached_record(path, &MAIN_AGENTS, Session::read_agent_name)
    }

    pub(super) fn search_transcript(&self) -> Option<Arc<links::Transcript>> {
        let path = self.transcript().ok()??;
        cached_record(path, &SEARCH_TRANSCRIPTS, |path| {
            let saved = Session::read(path)?;
            Ok(Some(Arc::new(links::Transcript::from_saved(&saved))))
        })
        .ok()?
    }

    pub(super) fn first_prompt(
        &self,
        transcript: Option<&links::Transcript>,
    ) -> Option<Arc<links::Prompt>> {
        transcript
            .and_then(|saved| saved.first_prompt.clone())
            .or_else(|| self.first_queued_prompt().ok().flatten())
    }

    pub(super) fn linked_requests(&self) -> Option<Arc<pull_requests::Requests>> {
        cached_record(
            pull_requests::path(&self.directory),
            &LINKED_REQUESTS,
            pull_requests::read,
        )
        .ok()?
    }

    pub(super) fn visible_requests(&self) -> pull_requests::Requests {
        let mut requests = self
            .linked_requests()
            .as_deref()
            .cloned()
            .unwrap_or_default();
        let transcript = self.search_transcript();
        let prompt = self.first_prompt(transcript.as_deref());
        for request in transcript
            .iter()
            .flat_map(|saved| &saved.requests)
            .chain(prompt.iter().flat_map(|prompt| &prompt.requests))
        {
            requests
                .entry(request.clone())
                .or_insert(pull_requests::Status::Unknown);
        }
        requests
    }

    fn first_queued_prompt(&self) -> io::Result<Option<Arc<links::Prompt>>> {
        let mut runs = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let name = entry?.file_name();
            if let Some(generation) = name.to_str().and_then(|name| name.strip_prefix("run-"))
                && let Ok(run) = Self::run_directory(&self.directory, generation)
                && let Ok(started) = run.join("lock").metadata().and_then(|meta| meta.modified())
            {
                runs.push((started, run));
            }
        }
        runs.sort_unstable();
        Ok(std::iter::once(self.directory.join("input"))
            .chain(runs.into_iter().map(|(_, run)| run.join("input")))
            .find_map(|input| {
                cached_record(input, &QUEUED_PROMPTS, input_first_prompt)
                    .ok()
                    .flatten()
            }))
    }

    pub(super) fn status(&self, active: bool) -> io::Result<Value> {
        let mut value = self.metadata()?;
        value["name"] = json!(self.display_name(&value)?);
        if value["kind"] == "shell"
            && let Ok(preview) = shell_job::preview(self)
            && let Some(line) = preview.lines().rfind(|line| !line.trim().is_empty())
        {
            value["detail"] = json!(line);
        }
        if self
            .last_result()
            .is_some_and(|result| result.missing_gateway)
        {
            value["detail"] = json!(crate::providers::NO_LLM_GATEWAY);
        }
        if active {
            value["state"] = json!("working");
            if let Ok(pid) = fs::read_to_string(self.path("worker"))
                && let Ok(pid) = pid.trim().parse::<u32>()
            {
                value["pid"] = json!(pid);
            }
            let activity = fs::read_to_string(self.path("activity"));
            if let Some((_, request)) = self.pending_approval()? {
                value["state"] = json!("blocked");
                value["status"] = json!("waiting");
                value["waitingFor"] = json!(if request["tool_name"] == AskUserQuestion::NAME {
                    "input needed"
                } else {
                    "permission prompt"
                });
            } else if matches!(activity.as_deref(), Ok("idle")) {
                value["status"] = json!("idle");
            } else {
                value["status"] = json!("busy");
            }
        } else {
            value["state"] = json!(self.exit_state().as_deref().unwrap_or("stopped").trim_end());
        }
        Ok(value)
    }

    pub(super) fn exit_state(&self) -> Option<String> {
        fs::read_to_string(self.path("exit")).ok()
    }

    pub(super) fn last_result(&self) -> Option<AgentViewResult> {
        File::open(self.path("last-result.json"))
            .ok()
            .and_then(AgentViewResult::read)
    }
}
