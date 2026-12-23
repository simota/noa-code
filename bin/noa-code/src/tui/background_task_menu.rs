use super::dialog::read_dialog;
use super::menu::{MenuAction, MenuBindings, read_menu, select_menu_item, select_menu_item_at};
use super::text::safe_text;
use super::transcript;
use crate::background_tasks;
use crate::wall_clock::TimeFormat;
use std::io;

pub(crate) enum BackgroundTaskChoice {
    Summary,
    FollowUp { id: String, text: String },
    ForkSideQuestion(crate::side_questions::Exchange),
    Stop(String),
    StopMcp(String),
    ReopenMcp(String),
}

pub(crate) struct SubagentQuestions<'a> {
    pub(crate) agent: &'a noa_code_agent::Agent,
    pub(crate) threads: &'a mut crate::side_questions::Threads,
    pub(crate) can_fork: bool,
}

pub(crate) async fn choose_background_task(
    tasks: &[background_tasks::SubagentTask],
    saved: &[background_tasks::SubagentTask],
    mcp: &[background_tasks::McpTaskView],
    mut side: Option<SubagentQuestions<'_>>,
    max_prose_width: Option<usize>,
    time_format: &TimeFormat,
) -> io::Result<Option<BackgroundTaskChoice>> {
    let archived = !saved.is_empty();
    let labels: Vec<_> = tasks
        .iter()
        .map(|task| format!("{} · {}", task.label, task.status))
        .chain(
            mcp.iter()
                .map(|task| format!("{} · {}", task.label, task.status())),
        )
        .collect();
    let options: Vec<_> = std::iter::once(("All task statuses", false))
        .chain(labels.iter().map(|label| (label.as_str(), false)))
        .chain(archived.then_some(("Earlier in this session", false)))
        .collect();
    let mut selected = 1;
    while let Some(action) = read_menu(
        (
            "Background tasks\nEnter opens · x stops or dismisses · Esc closes",
            None,
        ),
        &options,
        false,
        selected,
        true,
        MenuBindings::Select,
    )? {
        match action {
            MenuAction::Select(0, _) => return Ok(Some(BackgroundTaskChoice::Summary)),
            MenuAction::Select(index, _) => {
                selected = index;
                let choice = if let Some(task) = tasks.get(index - 1) {
                    open_subagent_task(task, side.as_mut(), max_prose_width, time_format).await?
                } else if let Some(task) = mcp.get(index - 1 - tasks.len()) {
                    open_mcp_task(task)?
                } else {
                    choose_saved_subagent(saved, side.as_mut(), max_prose_width, time_format)
                        .await?
                };
                if choice.is_some() {
                    return Ok(choice);
                }
            }
            MenuAction::Stop(index) => {
                if let Some(index) = index.checked_sub(1) {
                    if let Some(task) = tasks.get(index) {
                        return Ok(Some(BackgroundTaskChoice::Stop(task.id.clone())));
                    }
                    if let Some(task) = mcp.get(index - tasks.len()) {
                        return Ok(Some(BackgroundTaskChoice::StopMcp(task.id.clone())));
                    }
                }
            }
        }
    }
    Ok(None)
}

fn open_mcp_task(task: &background_tasks::McpTaskView) -> io::Result<Option<BackgroundTaskChoice>> {
    let mut title = format!("{} · {}", safe_text(&task.label), task.status());
    if let Some(id) = task.call.server_task_id() {
        title.push_str(&format!("\nServer task {}", safe_text(&id)));
    }
    if let Some(progress) = task.call.progress() {
        title.push_str(&format!("\n{}", safe_text(&progress)));
    }
    let pending = !task.stopping && task.question.is_deferred();
    let action = if pending {
        "Answer pending question"
    } else {
        "Back"
    };
    let result = select_menu_item(&title, &[(action, false)], false)?;
    Ok((pending && result.is_some()).then(|| BackgroundTaskChoice::ReopenMcp(task.id.clone())))
}

async fn choose_saved_subagent(
    tasks: &[background_tasks::SubagentTask],
    mut side: Option<&mut SubagentQuestions<'_>>,
    max_prose_width: Option<usize>,
    time_format: &TimeFormat,
) -> io::Result<Option<BackgroundTaskChoice>> {
    let options: Vec<_> = tasks
        .iter()
        .map(|task| (task.label.as_str(), false))
        .collect();
    let mut selected = 0;
    while let Some((index, _)) = select_menu_item_at(
        "Saved subagents\nEnter opens · Esc goes back",
        &options,
        false,
        selected,
    )? {
        selected = index;
        if let Some(choice) = open_subagent_task(
            &tasks[index],
            side.as_deref_mut(),
            max_prose_width,
            time_format,
        )
        .await?
        {
            return Ok(Some(choice));
        }
    }
    Ok(None)
}

async fn open_subagent_task(
    task: &background_tasks::SubagentTask,
    mut side: Option<&mut SubagentQuestions<'_>>,
    max_prose_width: Option<usize>,
    time_format: &TimeFormat,
) -> io::Result<Option<BackgroundTaskChoice>> {
    let transcript = match &task.transcript {
        background_tasks::TaskTranscript::Live(transcript) => transcript.clone(),
        background_tasks::TaskTranscript::Saved(path) => {
            match noa_code_agent::Session::read(path) {
                Ok(saved) => transcript::Live::from_saved(&saved),
                Err(error) => {
                    eprintln!(
                        "Cannot open the saved subagent's transcript: {}",
                        safe_text(&error.to_string())
                    );
                    return Ok(None);
                }
            }
        }
    };
    let transcript = transcript
        .with_max_prose_width(max_prose_width)
        .with_time_format(time_format.clone());
    match transcript
        .open_agent(Some(&task.label), side.is_some(), async |question| {
            let side = side.as_mut().expect("enabled subagent side questions");
            side.threads
                .subagent(&task.id)
                .ask_subagent(
                    side.agent,
                    transcript.side_context(),
                    question,
                    side.can_fork,
                )
                .await
        })
        .await?
    {
        transcript::AgentViewExit::Close => return Ok(None),
        transcript::AgentViewExit::Fork(exchange) => {
            return Ok(Some(BackgroundTaskChoice::ForkSideQuestion(exchange)));
        }
        transcript::AgentViewExit::FollowUp => {}
    }
    println!(
        "Follow-up for {}",
        safe_text(&task.label).replace(['\n', '\t'], " ")
    );
    Ok(read_dialog()?
        .filter(|text| !text.trim().is_empty())
        .map(|text| BackgroundTaskChoice::FollowUp {
            id: task.id.clone(),
            text,
        }))
}
