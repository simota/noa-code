use std::fmt::Write as _;
use std::path::Path;

use noa_code_tools::LocalPlugin;

use super::progress::render_run_progress;
use super::{WorkflowRegistry, count_agent_statuses};
use crate::workflows::catalog::{SaveLocation, discover_workflows, save_workflow};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Command<'a> {
    List,
    Show {
        run_id: &'a str,
        detail: Option<&'a str>,
    },
    Pause(&'a str),
    Resume(&'a str),
    Stop {
        run_id: &'a str,
        agent_id: Option<&'a str>,
    },
    Restart {
        run_id: &'a str,
        agent_id: &'a str,
    },
    Save {
        run_id: &'a str,
        location: SaveLocation,
        name: Option<&'a str>,
    },
    Run {
        name: &'a str,
        args: &'a str,
    },
    Usage,
}

impl<'a> Command<'a> {
    pub(crate) fn parse(input: &'a str) -> Option<Self> {
        let (head, rest) = crate::tui::split_command(input);
        if head != "/workflows" {
            return None;
        }
        let rest = rest.trim();
        if rest.is_empty() {
            return Some(Self::List);
        }
        let mut parts = rest.split_whitespace();
        let first = parts.next()?;
        match first {
            "pause" => match (parts.next(), parts.next()) {
                (Some(id), None) => Some(Self::Pause(id)),
                _ => Some(Self::Usage),
            },
            "resume" => match (parts.next(), parts.next()) {
                (Some(id), None) => Some(Self::Resume(id)),
                _ => Some(Self::Usage),
            },
            "stop" => match (parts.next(), parts.next(), parts.next()) {
                (Some(run_id), agent_id, None) => Some(Self::Stop { run_id, agent_id }),
                _ => Some(Self::Usage),
            },
            "restart" => match (parts.next(), parts.next(), parts.next()) {
                (Some(run_id), Some(agent_id), None) => Some(Self::Restart { run_id, agent_id }),
                _ => Some(Self::Usage),
            },
            "save" => {
                let Some(run_id) = parts.next() else {
                    return Some(Self::Usage);
                };
                let (location, name) = match (parts.next(), parts.next(), parts.next()) {
                    (None, None, None) => (SaveLocation::Project, None),
                    (Some("project"), name, None) => (SaveLocation::Project, name),
                    (Some("personal"), name, None) => (SaveLocation::Personal, name),
                    (Some(name), None, None) => (SaveLocation::Project, Some(name)),
                    _ => return Some(Self::Usage),
                };
                Some(Self::Save {
                    run_id,
                    location,
                    name,
                })
            }
            "run" => {
                let after = rest["run".len()..].trim();
                let (name, args) = after
                    .split_once(char::is_whitespace)
                    .map(|(n, a)| (n, a.trim()))
                    .unwrap_or((after, ""));
                if name.is_empty() {
                    Some(Self::Usage)
                } else {
                    Some(Self::Run { name, args })
                }
            }
            run_id => {
                let detail = rest[run_id.len()..].trim();
                Some(Self::Show {
                    run_id,
                    detail: (!detail.is_empty()).then_some(detail),
                })
            }
        }
    }
}

impl WorkflowRegistry {
    pub(crate) fn render_command(
        &self,
        command: Command<'_>,
        cwd: &Path,
        (user_config, plugins, project_trusted): (Option<&Path>, &[LocalPlugin], bool),
        workflows_disabled: bool,
    ) -> String {
        if workflows_disabled {
            return "Dynamic workflows are disabled.".into();
        }
        match command {
            Command::List => {
                let runs = self.list();
                if runs.len() == 1 {
                    return render_run_progress(&runs[0], None);
                }
                let available = discover_workflows(cwd, user_config, plugins, project_trusted);
                let mut out = String::new();
                if runs.is_empty() {
                    out.push_str("No workflow runs in this session.\n");
                } else {
                    out.push_str("Workflow runs\n");
                    for run in &runs {
                        let counts = count_agent_statuses(&run.agents);
                        let _ = writeln!(
                            out,
                            "  {}  {}  [{}]  {} agents ({} running, {} completed, {} failed)  {} tokens{}",
                            run.run_id,
                            run.name,
                            run.status.as_str(),
                            run.agents.len(),
                            counts.running,
                            counts.completed,
                            counts.failed,
                            run.total_tokens,
                            if run.large_workflow_warning {
                                "  [Large workflow]"
                            } else {
                                ""
                            }
                        );
                    }
                    out.push_str(
                        "Use /workflows <run-id>, /workflows pause|resume|stop|save <run-id>.\n",
                    );
                }
                if !available.is_empty() {
                    out.push_str("\nAvailable workflows\n");
                    for item in available {
                        let _ = writeln!(out, "  /{}  {}", item.command_name, item.meta.description);
                    }
                }
                out.trim_end().to_owned()
            }
            Command::Show { run_id, detail } => match self.get(run_id) {
                Some(run) => render_run_progress(&run, detail),
                None => format!("Workflow run `{run_id}` was not found."),
            },
            Command::Pause(run_id) => match self.pause_run(run_id) {
                Ok(msg) | Err(msg) => msg,
            },
            Command::Resume(run_id) => match self.resume_run(run_id) {
                Ok(msg) | Err(msg) => msg,
            },
            Command::Stop { run_id, agent_id } => match agent_id {
                Some(agent) => match self.stop_agent(run_id, agent) {
                    Ok(msg) | Err(msg) => msg,
                },
                None => match self.stop_run(run_id) {
                    Ok(msg) | Err(msg) => msg,
                },
            },
            Command::Restart { run_id, agent_id } => match self.restart_agent(run_id, agent_id) {
                Ok(msg) | Err(msg) => msg,
            },
            Command::Save {
                run_id,
                location,
                name,
            } => {
                let Some(run) = self.get(run_id) else {
                    return format!("Workflow run `{run_id}` was not found.");
                };
                let target_name = name.unwrap_or(&run.name);
                match save_workflow(location, cwd, user_config, target_name, &run.script) {
                    Ok(path) => format!(
                        "Saved workflow /{target_name} to {}.",
                        path.display()
                    ),
                    Err(error) => error,
                }
            }
            Command::Run { name, .. } => format!("Workflow `{name}` was not found."),
            Command::Usage => {
                "Usage: /workflows [run-id [phase|agent] | pause <id> | resume <id> | stop <id> [agent] | restart <id> <agent> | save <id> [project|personal] [name] | run <name> [args]]".into()
            }
        }
    }
}
