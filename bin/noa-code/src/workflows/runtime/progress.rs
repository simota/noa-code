use std::fmt::Write as _;

use serde_json::Value;

use super::{AgentRecord, RunSnapshot, count_agent_statuses};

pub(super) fn render_run_progress(run: &RunSnapshot, detail: Option<&str>) -> String {
    let mut out = String::new();
    let counts = count_agent_statuses(&run.agents);
    let _ = writeln!(
        out,
        "Workflow {} · {} [{}]",
        run.run_id,
        run.name,
        run.status.as_str()
    );
    if !run.description.is_empty() {
        let _ = writeln!(out, "  {}", run.description);
    }
    let _ = writeln!(
        out,
        "  Agents: {} total ({} running, {} completed, {} failed, {} queued, {} stopped) · {} tokens",
        run.agents.len(),
        counts.running,
        counts.completed,
        counts.failed,
        counts.queued,
        counts.stopped,
        run.total_tokens
    );
    if run.large_workflow_warning {
        let _ = writeln!(
            out,
            "  Warning: Large workflow — run /workflows stop {} to stop it if unintended.",
            run.run_id
        );
    }
    if let Some(path) = &run.script_path {
        let _ = writeln!(out, "  Script: {}", path.display());
    }
    if !run.logs.is_empty() {
        out.push_str("\nLogs\n");
        for entry in &run.logs {
            let _ = writeln!(out, "  {entry}");
        }
    }

    if let Some(target) = detail {
        if let Some(agent) = run
            .agents
            .iter()
            .find(|agent| agent.id == target || agent.label == target)
        {
            out.push_str(&render_agent_detail(agent, true));
            return out.trim_end().to_owned();
        }
        let matching: Vec<&AgentRecord> = run
            .agents
            .iter()
            .filter(|agent| agent.phase.eq_ignore_ascii_case(target))
            .collect();
        if !matching.is_empty() {
            let _ = writeln!(out, "\nPhase: {target}");
            for agent in matching {
                let _ = writeln!(
                    out,
                    "  {}  {}  [{}]  {} tokens",
                    agent.id,
                    agent.display_name(),
                    agent.status.as_str(),
                    agent.tokens
                );
            }
            return out.trim_end().to_owned();
        }
    }

    out.push_str("\nPhases\n");
    if run.phases.is_empty() {
        out.push_str("  (no phases yet)\n");
    } else {
        for phase in &run.phases {
            let phase_agents: Vec<&AgentRecord> =
                run.agents.iter().filter(|a| &a.phase == phase).collect();
            let c =
                count_agent_statuses(&phase_agents.iter().copied().cloned().collect::<Vec<_>>());
            let _ = writeln!(
                out,
                "  {}  ({} agents: {} running, {} completed, {} failed)",
                phase,
                phase_agents.len(),
                c.running,
                c.completed,
                c.failed
            );
            for agent in phase_agents {
                let _ = writeln!(
                    out,
                    "    {}  {}  [{}]  {} tokens",
                    agent.id,
                    agent.display_name(),
                    agent.status.as_str(),
                    agent.tokens
                );
            }
        }
    }
    if let Some(result) = &run.result {
        let rendered = match result {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let preview = if rendered.len() > 240 {
            format!("{}…", &rendered[..240])
        } else {
            rendered
        };
        let _ = writeln!(out, "\nResult: {preview}");
    }
    if let Some(error) = &run.error {
        let _ = writeln!(out, "\nError: {error}");
    }
    out.push_str("\nControls: ↑/↓ select · Enter/→ drill in · Esc/← back · f filter · p pause/resume · x stop · r restart · s save");
    out
}

pub(super) fn render_agent_detail(agent: &AgentRecord, expanded: bool) -> String {
    let mut out = String::new();
    let attempt_note = match &agent.last_attempt_reason {
        Some(reason) if agent.attempt > 1 => format!(" · attempt {} ({reason})", agent.attempt),
        _ if agent.attempt > 1 => format!(" · attempt {}", agent.attempt),
        _ => String::new(),
    };
    let _ = writeln!(
        out,
        "\nAgent {} · {} [{}]{attempt_note} · {} tokens",
        agent.id,
        agent.display_name(),
        agent.status.as_str(),
        agent.tokens
    );
    let prompt_view = if expanded || agent.prompt.len() <= 200 {
        agent.prompt.clone()
    } else {
        format!("{}…", &agent.prompt[..200])
    };
    let _ = writeln!(out, "  Prompt: {prompt_view}");
    if !agent.tool_calls.is_empty() {
        out.push_str("  Tool calls:\n");
        for call in &agent.tool_calls {
            if expanded {
                let _ = writeln!(
                    out,
                    "    {} [{}] input={} result={}",
                    call.name, call.state, call.input_preview, call.result_preview
                );
            } else {
                let _ = writeln!(out, "    {} [{}]", call.name, call.state);
            }
        }
    }
    if let Some(result) = &agent.result {
        let rendered = match result {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        let preview = if expanded || rendered.len() <= 240 {
            rendered
        } else {
            format!("{}…", &rendered[..240])
        };
        let _ = writeln!(out, "  Result: {preview}");
    }
    if let Some(error) = &agent.error {
        let _ = writeln!(out, "  Error: {error}");
    }
    out
}
