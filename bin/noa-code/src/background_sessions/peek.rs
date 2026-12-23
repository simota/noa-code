use std::fs::File;
use std::io;
use std::io::{BufReader, Read, Seek, SeekFrom};

use noa_code_tools::AskUserQuestion;
use serde_json::{Value, json};

use super::logs::local_command_notice;
use super::{Job, shell_job};

pub(crate) struct PeekQuestion {
    pub(crate) id: String,
    pub(crate) options: Vec<String>,
}

pub(crate) fn preview(id: &str) -> io::Result<String> {
    peek(id).map(|(text, _)| text)
}

pub(crate) fn peek(id: &str) -> io::Result<(String, Option<PeekQuestion>)> {
    let job = Job::open(id)?;
    if job.is_shell()? {
        return shell_job::preview(&job).map(|text| (text, None));
    }
    if job.active()?
        && let Some((id, request)) = job.pending_approval()?
    {
        let description = permission_description(&request);
        return Ok(if request["tool_name"] == AskUserQuestion::NAME {
            let question = single_question(&request["input"])
                .and_then(|question| question["options"].as_array())
                .and_then(|options| {
                    options
                        .iter()
                        .map(|option| option["label"].as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
                .map(|options| PeekQuestion { id, options });
            (description, question)
        } else {
            (format!("{description}\nOpen the session to answer."), None)
        });
    }
    let recent = read_recent(job.output()?)?;
    for line in recent.lines().rev() {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            if let Some(message) = local_command_notice(&value) {
                return Ok((message.to_owned(), None));
            }
            if let Some(result) = value["result"].as_str().filter(|text| !text.is_empty()) {
                return Ok((result.to_owned(), None));
            }
            if value["type"] == "assistant"
                && let Some(blocks) = value["message"]["content"].as_array()
            {
                let text = blocks
                    .iter()
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.is_empty() {
                    return Ok((text, None));
                }
            }
        }
    }
    Ok((
        read_recent(BufReader::new(File::open(job.path("diagnostics"))?))?
            .lines()
            .rev()
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned(),
        None,
    ))
}

fn read_recent(mut input: BufReader<File>) -> io::Result<String> {
    const WINDOW: u64 = 64 * 1024;
    let end = input.get_ref().metadata()?.len();
    let start = end.saturating_sub(WINDOW);
    input.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    input.take(end - start).read_to_end(&mut bytes)?;
    let start = if start == 0 {
        0
    } else {
        bytes
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(bytes.len(), |index| index + 1)
    };
    let end = bytes
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(start, |index| (index + 1).max(start));
    Ok(String::from_utf8_lossy(&bytes[start..end]).into_owned())
}

pub(super) fn permission_description(request: &Value) -> String {
    if request["subtype"] == crate::peer_messaging::ATTACHED_REVIEW {
        let preview = request["preview"].as_str().unwrap_or_default();
        return format!("Allow this peer message?\n{preview}");
    }
    let target = if request["tool_name"] == AskUserQuestion::NAME
        && let Some(questions) = request["input"]["questions"].as_array()
    {
        questions
            .iter()
            .filter_map(|question| {
                let mut text = question["question"].as_str()?.to_owned();
                if let Some(options) = question["options"].as_array() {
                    for (index, option) in options.iter().enumerate() {
                        if let Some(label) = option["label"].as_str() {
                            text.push_str(&format!("\n  {}. {label}", index + 1));
                        }
                    }
                }
                Some(text)
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        format!(
            "Permission requested for {} {}",
            request["tool_name"].as_str().unwrap_or_default(),
            request["input"]
        )
    };
    if let Some(reason) = request["decision_reason"]
        .as_str()
        .filter(|reason| !reason.trim().is_empty())
    {
        format!("{reason}\n{target}")
    } else {
        target
    }
}

pub(super) fn question_answer(original: &Value, text: &str) -> io::Result<Value> {
    let choice = text
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|number| number.checked_sub(1))
        .and_then(|index| question_option(original, index));
    question_response(original, text, choice)
}

fn single_question(input: &Value) -> Option<&Value> {
    let [question] = input["questions"].as_array()?.as_slice() else {
        return None;
    };
    Some(question)
}

pub(super) fn question_option(input: &Value, index: usize) -> Option<(&str, &str)> {
    let question = single_question(input)?;
    let label = question["options"].get(index)?["label"].as_str()?;
    Some((question["question"].as_str()?, label))
}

pub(super) fn question_response(
    original: &Value,
    text: &str,
    choice: Option<(&str, &str)>,
) -> io::Result<Value> {
    let mut answer = original.clone();
    if let Some((question, label)) = choice {
        answer["answers"] = json!({question: label});
    } else {
        answer["response"] = json!(text.trim());
    }
    let answer = AskUserQuestion::accepted_answer(original, answer).map_err(io::Error::other)?;
    Ok(json!({"behavior":"allow","updatedInput":answer}))
}
