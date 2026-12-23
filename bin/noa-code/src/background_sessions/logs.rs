use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::io::{BufRead, BufReader};

use serde_json::Value;

use super::attachment_decisions::{approval_prompt, approval_request};
use super::listing::resolve;
use super::{COMMAND_BINDING_NOTICE, MODEL_CONTROL, SESSION_STATUS, USAGE_REPORT, shell_job};
use crate::tui;

pub(crate) fn logs(target: &str) -> io::Result<()> {
    let job = resolve(target)?;
    if job.is_shell()? {
        print!("{}", shell_job::preview(&job)?);
    } else {
        for line in tail(job.output()?)? {
            render_log(&line);
        }
    }
    for line in tail(BufReader::new(File::open(job.path("diagnostics"))?))? {
        eprintln!("{}", tui::safe_text(&line));
    }
    Ok(())
}

fn tail(input: impl BufRead) -> io::Result<VecDeque<String>> {
    let mut lines = VecDeque::with_capacity(50);
    for line in input.lines() {
        if lines.len() == 50 {
            lines.pop_front();
        }
        lines.push_back(line?);
    }
    Ok(lines)
}

fn render_log(line: &str) {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        println!("{}", tui::safe_text(line));
        return;
    };
    if let Some(text) = value["result"]
        .as_str()
        .filter(|_| value["type"] == "result")
    {
        println!("{}", tui::safe_text(text));
    }
    if let Some(text) = loop_wakeup_notice(&value) {
        println!("{}", tui::safe_text(text));
    }
    if let Some(text) = local_command_notice(&value) {
        println!("{}", tui::safe_text(text));
    }
    if value["type"] == "control_request" && approval_request(&value["request"]) {
        println!("{}", tui::safe_text(&approval_prompt(&value["request"])));
    }
}

pub(crate) fn local_command_notice(value: &Value) -> Option<&str> {
    if value["type"] != "system" {
        return None;
    }
    match value["subtype"].as_str()? {
        MODEL_CONTROL | USAGE_REPORT | SESSION_STATUS | COMMAND_BINDING_NOTICE => {
            value["message"].as_str()
        }
        "goal_status" | "peer_notification" => value["content"].as_str(),
        _ => None,
    }
}

pub(crate) fn loop_wakeup_notice(value: &Value) -> Option<&str> {
    match value["type"].as_str() {
        Some("system") if value["subtype"] == "loop_wakeup_missed" => value["message"].as_str(),
        Some("control_response") if value["response"]["response"]["cancelled_wakeup"] == true => {
            Some("Pending wakeup cancelled")
        }
        _ => None,
    }
}
