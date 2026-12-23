use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use noa_code_tools::ClaudePermissionMode;
use serde_json::{Map, Value};

use super::schedules::{Group, Schedules, Task};
use crate::{scheduled_tasks::Cron, settings, tui::safe_text};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const KINDS: [&str; 3] = ["heartbeat", "scheduled", "remoteControl"];

#[derive(Default)]
struct Configuration {
    heartbeat: usize,
    scheduled: Vec<Group>,
    remote_control: usize,
    unknown: Vec<String>,
}

pub(super) struct Watch {
    path: PathBuf,
    observed: Result<Option<Vec<u8>>, String>,
    heartbeat_count: usize,
    next_heartbeat: Option<Instant>,
    pub schedules: Schedules,
}

impl Watch {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            observed: Ok(None),
            heartbeat_count: 0,
            next_heartbeat: None,
            schedules: Schedules::default(),
        }
    }

    pub(super) fn poll(
        &mut self,
        now: Instant,
        epoch: i64,
        background_workers: usize,
        log: &mut impl Write,
    ) -> io::Result<()> {
        let observed = read(&self.path);
        if observed != self.observed {
            self.observed = observed;
            let configuration = match &self.observed {
                Ok(None) => Ok(Configuration::default()),
                Ok(Some(bytes)) => parse(bytes),
                Err(error) => Err(error.clone()),
            };
            match configuration {
                Ok(configuration) => self.apply(configuration, now, epoch, log)?,
                Err(error) => writeln!(
                    log,
                    "Daemon configuration load failed for {}: {error}",
                    safe_text(&self.path.to_string_lossy())
                )?,
            }
        }
        if self.next_heartbeat.is_some_and(|next| now >= next) {
            writeln!(
                log,
                "Daemon heartbeat: {} configured, {background_workers} background workers.",
                self.heartbeat_count
            )?;
            self.next_heartbeat = Some(now + HEARTBEAT_INTERVAL);
        }
        Ok(())
    }

    fn apply(
        &mut self,
        configuration: Configuration,
        now: Instant,
        epoch: i64,
        log: &mut impl Write,
    ) -> io::Result<()> {
        for name in configuration.unknown {
            writeln!(log, "Unknown daemon configuration key {name:?}.")?;
        }
        if self.heartbeat_count != configuration.heartbeat {
            self.heartbeat_count = configuration.heartbeat;
            self.next_heartbeat = (self.heartbeat_count > 0).then_some(now);
        }
        let report_schedules =
            !configuration.scheduled.is_empty() || self.schedules.configured() != 0;
        self.schedules.replace(
            configuration.scheduled,
            self.path.parent().expect("absolute daemon config path"),
            epoch,
        );
        if report_schedules {
            writeln!(
                log,
                "Daemon scheduled tasks loaded: {} enabled.",
                self.schedules.configured()
            )?;
        }
        if configuration.remote_control > 0 {
            writeln!(
                log,
                "Daemon remoteControl workers are unavailable ({} configured).",
                configuration.remote_control
            )?;
        }
        writeln!(
            log,
            "Daemon configuration loaded: {} heartbeat workers.",
            self.heartbeat_count
        )
    }
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match settings::read_file(path, None) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn parse(bytes: &[u8]) -> Result<Configuration, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "expected valid JSON")?;
    let root = value.as_object().ok_or("expected a JSON object")?;
    let mut counts = [0; KINDS.len()];
    let mut scheduled = Vec::new();
    for (index, kind) in KINDS.into_iter().enumerate() {
        let Some(value) = root.get(kind) else {
            continue;
        };
        let entries = value
            .as_array()
            .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
        for (number, entry) in entries.iter().enumerate() {
            let path = if value.is_array() {
                format!("{kind}[{number}]")
            } else {
                kind.to_owned()
            };
            let entry = entry
                .as_object()
                .ok_or_else(|| format!("{path} must be an object"))?;
            let result = match kind {
                "heartbeat" => known_fields(entry, &[]),
                "scheduled" => parse_schedule(entry).map(|group| scheduled.push(group)),
                "remoteControl" => validate_remote(entry),
                _ => unreachable!("daemon worker kind"),
            };
            result.map_err(|error| format!("{path}: {error}"))?;
        }
        counts[index] = entries.len();
    }
    let [heartbeat, _, remote_control] = counts;
    Ok(Configuration {
        heartbeat,
        scheduled,
        remote_control,
        unknown: root
            .keys()
            .filter(|key| !KINDS.contains(&key.as_str()))
            .map(|key| safe_text(key))
            .collect(),
    })
}

fn known_fields(fields: &Map<String, Value>, known: &[&str]) -> Result<(), String> {
    if let Some(key) = fields.keys().find(|key| !known.contains(&key.as_str())) {
        return Err(format!("unrecognized field {:?}", safe_text(key)));
    }
    Ok(())
}

fn string_field<'a>(fields: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} must be a string"))
}

fn optional(
    fields: &Map<String, Value>,
    key: &str,
    expected: &str,
    valid: impl FnOnce(&Value) -> bool,
) -> Result<(), String> {
    if fields.get(key).is_some_and(|value| !valid(value)) {
        return Err(format!("{key} must be {expected}"));
    }
    Ok(())
}

fn positive_integer(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|value| value > 0.0 && value.fract() == 0.0)
}

fn permission_mode(fields: &Map<String, Value>) -> Result<Option<ClaudePermissionMode>, String> {
    fields
        .get("permissionMode")
        .map(|value| {
            value
                .as_str()
                .and_then(|mode| mode.parse().ok())
                .ok_or_else(|| "permissionMode must be a recognized permission mode".to_owned())
        })
        .transpose()
}

fn parse_schedule(fields: &Map<String, Value>) -> Result<Group, String> {
    known_fields(fields, &["tasks", "maxConcurrent"])?;
    optional(
        fields,
        "maxConcurrent",
        "a positive integer",
        positive_integer,
    )?;
    let mut group = Group {
        limit: fields
            .get("maxConcurrent")
            .and_then(Value::as_f64)
            .map_or(1, |number| number as usize),
        tasks: Vec::new(),
    };
    let Some(tasks) = fields.get("tasks") else {
        return Ok(group);
    };
    let tasks = tasks.as_array().ok_or("tasks must be an array")?;
    let mut ids = BTreeSet::new();
    for (index, task) in tasks.iter().enumerate() {
        let (task, enabled) = task
            .as_object()
            .ok_or_else(|| "expected an object".to_owned())
            .and_then(parse_task)
            .map_err(|error| format!("tasks[{index}]: {error}"))?;
        if !ids.insert(task.id.clone()) {
            return Err(format!("tasks[{index}]: duplicate task ID"));
        }
        if enabled {
            group.tasks.push(task);
        }
    }
    Ok(group)
}

fn parse_task(fields: &Map<String, Value>) -> Result<(Task, bool), String> {
    known_fields(
        fields,
        &[
            "id",
            "cron",
            "prompt",
            "directory",
            "enabled",
            "model",
            "permissionMode",
        ],
    )?;
    let nonempty = |name| {
        let value = string_field(fields, name)?;
        if value.is_empty() {
            return Err(format!("{name} must not be empty"));
        }
        Ok(value)
    };
    let cron =
        Cron::parse(string_field(fields, "cron")?).map_err(|error| format!("cron: {error}"))?;
    optional(fields, "enabled", "a boolean", Value::is_boolean)?;
    optional(fields, "model", "a string", Value::is_string)?;
    Ok((
        Task {
            id: nonempty("id")?.to_owned(),
            cron,
            prompt: nonempty("prompt")?.to_owned(),
            directory: PathBuf::from(nonempty("directory")?),
            model: fields
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned),
            permission_mode: permission_mode(fields)?.unwrap_or(ClaudePermissionMode::DontAsk),
        },
        fields
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    ))
}

fn validate_remote(fields: &Map<String, Value>) -> Result<(), String> {
    known_fields(
        fields,
        &[
            "dir",
            "spawnMode",
            "capacity",
            "name",
            "permissionMode",
            "sandbox",
        ],
    )?;
    string_field(fields, "dir")?;
    optional(fields, "name", "a string", Value::is_string)?;
    optional(fields, "sandbox", "a boolean", Value::is_boolean)?;
    optional(fields, "capacity", "a positive integer", positive_integer)?;
    optional(fields, "spawnMode", "same-dir or worktree", |value| {
        matches!(value.as_str(), Some("same-dir" | "worktree"))
    })?;
    permission_mode(fields).map(|_| ())
}
