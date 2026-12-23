use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute};

use super::progress::render_agent_detail;
use super::{AgentRecord, AgentStatus, RunSnapshot, WorkflowRegistry, count_agent_statuses};
use crate::workflows::catalog::{SaveLocation, save_workflow};

enum ViewLevel {
    Runs,
    Phases(String),
    Agents {
        run_id: String,
        phase: String,
    },
    AgentDetail {
        run_id: String,
        agent_id: String,
        expanded: bool,
        scroll: usize,
    },
}

pub(crate) fn run_interactive_view(
    registry: &WorkflowRegistry,
    cwd: &Path,
    user_config: Option<&Path>,
) -> io::Result<Option<String>> {
    let initial_runs = registry.list();
    if initial_runs.is_empty() {
        return Ok(None);
    }
    let mut view = ViewState {
        level: if initial_runs.len() == 1 {
            ViewLevel::Phases(initial_runs[0].run_id.clone())
        } else {
            ViewLevel::Runs
        },
        selected: 0,
        status_filter: None,
        save_location: SaveLocation::Project,
        notice: String::new(),
    };

    terminal::enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, cursor::Hide)?;

    let result = (|| -> io::Result<Option<String>> {
        let mut last_draw = Instant::now() - Duration::from_secs(1);
        loop {
            if last_draw.elapsed() >= Duration::from_millis(120) {
                draw_interactive_frame(
                    &mut stdout,
                    registry,
                    &view.level,
                    &mut view.selected,
                    view.status_filter,
                    view.save_location,
                    &view.notice,
                )?;
                last_draw = Instant::now();
            }
            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            view.notice.clear();
            if view.handle_key(key.code, registry, cwd, user_config) {
                return Ok(None);
            }
            last_draw = Instant::now() - Duration::from_secs(1);
        }
    })();

    let _ = execute!(stdout, cursor::Show, LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
    result
}

struct ViewState {
    level: ViewLevel,
    selected: usize,
    status_filter: Option<AgentStatus>,
    save_location: SaveLocation,
    notice: String,
}

impl ViewState {
    fn handle_key(
        &mut self,
        code: KeyCode,
        registry: &WorkflowRegistry,
        cwd: &Path,
        user_config: Option<&Path>,
    ) -> bool {
        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc | KeyCode::Left => return self.go_back(registry),
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down => {
                self.selected = self.selected.saturating_add(1);
            }
            KeyCode::Char('j') => {
                if let ViewLevel::AgentDetail { scroll, .. } = &mut self.level {
                    *scroll = scroll.saturating_add(1);
                }
            }
            KeyCode::Char('k') => {
                if let ViewLevel::AgentDetail { scroll, .. } = &mut self.level {
                    *scroll = scroll.saturating_sub(1);
                }
            }
            KeyCode::Enter | KeyCode::Right => self.open(code, registry),
            KeyCode::Char('f') => {
                self.status_filter = match self.status_filter {
                    None => Some(AgentStatus::Running),
                    Some(AgentStatus::Running) => Some(AgentStatus::Completed),
                    Some(AgentStatus::Completed) => Some(AgentStatus::Failed),
                    Some(AgentStatus::Failed) => Some(AgentStatus::Queued),
                    _ => None,
                };
                self.selected = 0;
            }
            KeyCode::Char('p') => {
                if let Some(run_id) = focused_run_id(&self.level, registry, self.selected) {
                    self.notice = match registry.toggle_pause(&run_id) {
                        Ok(msg) | Err(msg) => msg,
                    };
                }
            }
            KeyCode::Char('x') => self.stop(registry),
            KeyCode::Char('r') => self.restart(registry),
            KeyCode::Tab => {
                self.save_location = match self.save_location {
                    SaveLocation::Project => SaveLocation::Personal,
                    SaveLocation::Personal => SaveLocation::Project,
                };
            }
            KeyCode::Char('s') => self.save(registry, cwd, user_config),
            _ => {}
        }
        false
    }

    fn go_back(&mut self, registry: &WorkflowRegistry) -> bool {
        match &self.level {
            ViewLevel::Runs => return true,
            ViewLevel::Phases(_) => {
                if registry.list().len() <= 1 {
                    return true;
                }
                self.level = ViewLevel::Runs;
                self.selected = 0;
            }
            ViewLevel::Agents { run_id, .. } => {
                self.level = ViewLevel::Phases(run_id.clone());
                self.selected = 0;
            }
            ViewLevel::AgentDetail {
                run_id, agent_id, ..
            } => {
                let phase = registry
                    .get(run_id)
                    .and_then(|run| {
                        run.agents
                            .into_iter()
                            .find(|a| a.id == *agent_id)
                            .map(|a| a.phase)
                    })
                    .unwrap_or_else(|| "Default".into());
                self.level = ViewLevel::Agents {
                    run_id: run_id.clone(),
                    phase,
                };
                self.selected = 0;
            }
        }
        false
    }

    fn open(&mut self, code: KeyCode, registry: &WorkflowRegistry) {
        match &mut self.level {
            ViewLevel::Runs => {
                let runs = registry.list();
                if let Some(run) = runs.get(self.selected) {
                    self.level = ViewLevel::Phases(run.run_id.clone());
                    self.selected = 0;
                }
            }
            ViewLevel::Phases(run_id) => {
                if let Some(run) = registry.get(run_id)
                    && let Some(phase) = run.phases.get(self.selected)
                {
                    self.level = ViewLevel::Agents {
                        run_id: run_id.clone(),
                        phase: phase.clone(),
                    };
                    self.selected = 0;
                }
            }
            ViewLevel::Agents { run_id, phase } => {
                if let Some(agent_id) =
                    selected_agent_id(registry, run_id, phase, self.status_filter, self.selected)
                {
                    self.level = ViewLevel::AgentDetail {
                        run_id: run_id.clone(),
                        agent_id,
                        expanded: false,
                        scroll: 0,
                    };
                }
            }
            ViewLevel::AgentDetail { expanded, .. } => {
                if code == KeyCode::Enter {
                    *expanded = !*expanded;
                }
            }
        }
    }

    fn stop(&mut self, registry: &WorkflowRegistry) {
        match &self.level {
            ViewLevel::Agents { run_id, phase } => {
                if let Some(agent_id) =
                    selected_agent_id(registry, run_id, phase, self.status_filter, self.selected)
                {
                    self.notice = match registry.stop_agent(run_id, &agent_id) {
                        Ok(msg) | Err(msg) => msg,
                    };
                }
            }
            ViewLevel::AgentDetail {
                run_id, agent_id, ..
            } => {
                self.notice = match registry.stop_agent(run_id, agent_id) {
                    Ok(msg) | Err(msg) => msg,
                };
            }
            _ => {
                if let Some(run_id) = focused_run_id(&self.level, registry, self.selected) {
                    self.notice = match registry.stop_run(&run_id) {
                        Ok(msg) | Err(msg) => msg,
                    };
                }
            }
        }
    }

    fn restart(&mut self, registry: &WorkflowRegistry) {
        match &self.level {
            ViewLevel::Agents { run_id, phase } => {
                if let Some(agent_id) =
                    selected_agent_id(registry, run_id, phase, self.status_filter, self.selected)
                {
                    self.notice = match registry.restart_agent(run_id, &agent_id) {
                        Ok(msg) | Err(msg) => msg,
                    };
                }
            }
            ViewLevel::AgentDetail {
                run_id, agent_id, ..
            } => {
                self.notice = match registry.restart_agent(run_id, agent_id) {
                    Ok(msg) | Err(msg) => msg,
                };
            }
            _ => {}
        }
    }

    fn save(&mut self, registry: &WorkflowRegistry, cwd: &Path, user_config: Option<&Path>) {
        if let Some(run_id) = focused_run_id(&self.level, registry, self.selected)
            && let Some(run) = registry.get(&run_id)
        {
            self.notice =
                match save_workflow(self.save_location, cwd, user_config, &run.name, &run.script) {
                    Ok(path) => format!("Saved /{} to {}", run.name, path.display()),
                    Err(error) => error,
                };
        }
    }
}

fn selected_agent_id(
    registry: &WorkflowRegistry,
    run_id: &str,
    phase: &str,
    filter: Option<AgentStatus>,
    selected: usize,
) -> Option<String> {
    let run = registry.get(run_id)?;
    let agents = filtered_phase_agents(&run, phase, filter);
    agents.get(selected).map(|agent| agent.id.clone())
}

fn focused_run_id(
    level: &ViewLevel,
    registry: &WorkflowRegistry,
    selected: usize,
) -> Option<String> {
    match level {
        ViewLevel::Runs => registry.list().get(selected).map(|run| run.run_id.clone()),
        ViewLevel::Phases(run_id)
        | ViewLevel::Agents { run_id, .. }
        | ViewLevel::AgentDetail { run_id, .. } => Some(run_id.clone()),
    }
}

fn filtered_phase_agents<'a>(
    run: &'a RunSnapshot,
    phase: &str,
    filter: Option<AgentStatus>,
) -> Vec<&'a AgentRecord> {
    run.agents
        .iter()
        .filter(|agent| agent.phase == phase)
        .filter(|agent| filter.is_none_or(|status| agent.status == status))
        .collect()
}

fn draw_interactive_frame(
    stdout: &mut io::Stdout,
    registry: &WorkflowRegistry,
    level: &ViewLevel,
    selected: &mut usize,
    filter: Option<AgentStatus>,
    save_location: SaveLocation,
    notice: &str,
) -> io::Result<()> {
    use std::io::Write as _;
    execute!(
        stdout,
        terminal::Clear(terminal::ClearType::All),
        cursor::MoveTo(0, 0)
    )?;
    let mut lines = match level {
        ViewLevel::Runs => run_lines(registry, selected),
        ViewLevel::Phases(run_id) => phase_lines(registry, run_id, selected),
        ViewLevel::Agents { run_id, phase } => {
            agent_lines(registry, run_id, phase, filter, selected)
        }
        ViewLevel::AgentDetail {
            run_id,
            agent_id,
            expanded,
            scroll,
        } => detail_lines(registry, run_id, agent_id, *expanded, *scroll),
    };
    if !notice.is_empty() {
        lines.push(String::new());
        lines.push(notice.to_owned());
    }
    let save_target = match save_location {
        SaveLocation::Project => "project",
        SaveLocation::Personal => "personal",
    };
    lines.push(String::new());
    lines.push(format!(
        "↑/↓ select · Enter/→ open · Esc/← back · j/k scroll · f filter · p pause · x stop · r restart · s save ({save_target}, Tab toggle) · q quit"
    ));
    for line in lines {
        write!(stdout, "{line}\r\n")?;
    }
    stdout.flush()
}

fn run_lines(registry: &WorkflowRegistry, selected: &mut usize) -> Vec<String> {
    let mut lines = Vec::new();
    let runs = registry.list();
    if !runs.is_empty() {
        *selected = (*selected).min(runs.len() - 1);
    }
    lines.push("Dynamic Workflows".to_owned());
    for (idx, run) in runs.iter().enumerate() {
        let mark = if idx == *selected { ">" } else { " " };
        let counts = count_agent_statuses(&run.agents);
        lines.push(format!(
            "{mark} {}  {}  [{}]  {} agents ({} running, {} done)  {} tok",
            run.run_id,
            run.name,
            run.status.as_str(),
            run.agents.len(),
            counts.running,
            counts.completed,
            run.total_tokens
        ));
    }
    lines
}

fn phase_lines(registry: &WorkflowRegistry, run_id: &str, selected: &mut usize) -> Vec<String> {
    let mut lines = Vec::new();
    let Some(run) = registry.get(run_id) else {
        return lines;
    };
    if !run.phases.is_empty() {
        *selected = (*selected).min(run.phases.len() - 1);
    }
    lines.push(format!(
        "Workflow {} · {} [{}] · {} tokens",
        run.run_id,
        run.name,
        run.status.as_str(),
        run.total_tokens
    ));
    if run.large_workflow_warning {
        lines.push("Warning: Large workflow".to_owned());
    }
    for log in run.logs.iter().rev().take(3).rev() {
        lines.push(format!("  log: {log}"));
    }
    for (idx, phase) in run.phases.iter().enumerate() {
        let mark = if idx == *selected { ">" } else { " " };
        let count = run.agents.iter().filter(|a| &a.phase == phase).count();
        let running = run
            .agents
            .iter()
            .filter(|a| &a.phase == phase && a.status == AgentStatus::Running)
            .count();
        let completed = run
            .agents
            .iter()
            .filter(|a| &a.phase == phase && a.status == AgentStatus::Completed)
            .count();
        lines.push(format!(
            "{mark} {phase}  ({count} agents: {running} running, {completed} completed)"
        ));
    }
    lines
}

fn agent_lines(
    registry: &WorkflowRegistry,
    run_id: &str,
    phase: &str,
    filter: Option<AgentStatus>,
    selected: &mut usize,
) -> Vec<String> {
    let mut lines = Vec::new();
    let Some(run) = registry.get(run_id) else {
        return lines;
    };
    let agents = filtered_phase_agents(&run, phase, filter);
    if !agents.is_empty() {
        *selected = (*selected).min(agents.len() - 1);
    }
    let filter_label = filter.map_or("all", AgentStatus::as_str);
    lines.push(format!(
        "Workflow {} · Phase: {phase} (filter: {filter_label})",
        run.run_id
    ));
    for (idx, agent) in agents.iter().enumerate() {
        let mark = if idx == *selected { ">" } else { " " };
        lines.push(format!(
            "{mark} {}  {}  [{}]  {} tokens",
            agent.id,
            agent.display_name(),
            agent.status.as_str(),
            agent.tokens
        ));
    }
    lines
}

fn detail_lines(
    registry: &WorkflowRegistry,
    run_id: &str,
    agent_id: &str,
    expanded: bool,
    scroll: usize,
) -> Vec<String> {
    let Some(run) = registry.get(run_id) else {
        return Vec::new();
    };
    let Some(agent) = run.agents.iter().find(|a| a.id == *agent_id) else {
        return Vec::new();
    };
    render_agent_detail(agent, expanded)
        .lines()
        .skip(scroll)
        .map(str::to_owned)
        .collect()
}
