use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use noa_code_core::{Block, Message, ModelClient, Request, Role, StopReason};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::{settings, tui};

pub(crate) const HEADLESS: &str = "/statusline isn't available in this environment.";

const SYSTEM: &str = "Generate a personal status line for a coding agent according to the user's description. Return only a JSON object with action set to configure and script set to a POSIX sh script, or action set to remove if asked to disable it. The script receives a JSON object on standard input, and its standard output is displayed in a terminal. Use jq for JSON if needed. Available fields include model.id, model.display_name, workspace.current_dir, workspace.project_dir, workspace.added_dirs, session_id, session_name, effort.level, fast_mode, thinking.enabled, context_window.used_percentage, context_window.context_window_size, cost.total_cost_usd, cost.total_api_duration_ms, and prompt_cache.warm. COLUMNS and LINES contain the terminal dimensions. Keep it quick. Use read-only local commands, and avoid installing software, making network requests, or contacting the model again.";

pub(crate) fn command(text: &str) -> Option<&str> {
    let (name, argument) = tui::split_command(text);
    (name == "/statusline").then_some(argument)
}

pub(crate) async fn run(
    argument: &str,
    user: Option<&Path>,
    rich: bool,
    client: impl FnOnce() -> Result<Box<dyn ModelClient>, String>,
) {
    let Some(user) = user.filter(|_| io::stdin().is_terminal()) else {
        println!("{HEADLESS}");
        return;
    };
    if let Err(error) = configure(argument, user, client, |text| prompt(text, rich)).await {
        eprintln!("{}", tui::safe_text(&error));
    }
}

async fn configure(
    argument: &str,
    user: &Path,
    client: impl FnOnce() -> Result<Box<dyn ModelClient>, String>,
    mut answer: impl FnMut(&str) -> Result<Option<String>, String>,
) -> Result<(), String> {
    let reply;
    let argument = if argument.is_empty() {
        reply = answer("What should the status line show? (Enter cancels): ")?;
        let Some(argument) = reply
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            return Ok(());
        };
        argument
    } else {
        argument
    };
    let (root, reviewed) = match user.canonicalize() {
        Ok(root) => {
            let reviewed = settings::read_object(&root.join("settings.json"), &root)
                .map_err(|error| format!("Cannot read personal settings: {error}"))?
                .remove("statusLine");
            (root, reviewed)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (user.to_owned(), None),
        Err(error) => return Err(format!("Cannot open personal settings directory: {error}")),
    };
    let script = match argument.to_ascii_lowercase().as_str() {
        "clear" | "delete" | "remove" | "disable" | "remove it" => None,
        _ => {
            println!("Drafting the status line…");
            draft(client()?.as_ref(), argument).await?
        }
    };
    if script.is_none() && reviewed.is_none() {
        println!("No personal status line is configured.");
        return Ok(());
    }
    if let Some(script) = &script {
        check_syntax(script).await?;
        println!(
            "Proposed personal status line script\n{}",
            tui::safe_text(script)
        );
    }
    let question = if script.is_some() {
        "Save this status line? [y/N] "
    } else {
        "Remove the personal status line? [y/N] "
    };
    if !answer(question)?.as_deref().is_some_and(|response| {
        response.trim().eq_ignore_ascii_case("y") || response.trim().eq_ignore_ascii_case("yes")
    }) {
        println!("Status line change cancelled.");
        return Ok(());
    }
    match settings::save_status_line(&root, reviewed.as_ref(), script.as_deref())
        .map_err(|error| format!("Cannot update the personal status line: {error}"))?
    {
        Some(path) => println!(
            "Saved status line script to {}.",
            tui::safe_text(&path.to_string_lossy())
        ),
        None => println!("Removed the personal status line."),
    }
    Ok(())
}

fn prompt(text: &str, rich: bool) -> Result<Option<String>, String> {
    print!("{text}");
    io::stdout().flush().map_err(|error| error.to_string())?;
    crate::terminal_reply(&io::stdin(), rich).map_err(|error| error.to_string())
}

async fn draft(client: &dyn ModelClient, argument: &str) -> Result<Option<String>, String> {
    let messages = [Message {
        role: Role::User,
        blocks: vec![Block::Text(argument.to_owned())],
    }];
    let request = Request {
        system: SYSTEM,
        tools: &[],
        messages: &messages,
    };
    let response =
        tokio::time::timeout(Duration::from_secs(60), client.send(&request, &mut |_| {}))
            .await
            .map_err(|_| "Status line draft timed out.".to_owned())?
            .map_err(|error| format!("Cannot draft the status line: {error}"))?;
    if response.stop != StopReason::EndTurn {
        return Err("The model did not complete the status line draft.".into());
    }
    let text = noa_code_agent::response_text(&response.blocks);
    let text = text.trim();
    let text = text
        .strip_prefix("```json")
        .and_then(|value| value.strip_suffix("```"))
        .unwrap_or(text);
    let action: Value = serde_json::from_str(text)
        .map_err(|error| format!("Invalid status line proposal: {error}"))?;
    match action["action"].as_str() {
        Some("remove") => Ok(None),
        Some("configure") => {
            let script = action["script"]
                .as_str()
                .map(str::trim)
                .filter(|script| {
                    !script.is_empty() && script.len() <= 16_384 && !script.contains('\0')
                })
                .ok_or("The proposed status line script is empty or invalid.")?;
            Ok(Some(format!("{script}\n")))
        }
        _ => Err("The status line proposal must configure or remove a script.".into()),
    }
}

async fn check_syntax(script: &str) -> Result<(), String> {
    let result = async {
        let mut child = tokio::process::Command::new("/bin/sh")
            .arg("-n")
            .env_remove("ENV")
            .env_remove("BASH_ENV")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped script syntax input");
        let write = async move {
            match stdin.write_all(script.as_bytes()).await {
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                result => result,
            }
        };
        let (output, _) = tokio::try_join!(child.wait_with_output(), write)?;
        Ok::<_, io::Error>(output)
    };
    let output = tokio::time::timeout(Duration::from_secs(2), result)
        .await
        .map_err(|_| "Status line syntax check timed out.".to_owned())?
        .map_err(|error| format!("Cannot check the status line script: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Invalid status line script: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct StatusDraft;

    #[noa_code_core::async_trait]
    impl ModelClient for StatusDraft {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<noa_code_core::Response, noa_code_core::ModelError> {
            assert!(request.tools.is_empty());
            assert_eq!(
                request.messages[0].blocks,
                [Block::Text("Show a fixture label".into())]
            );
            Ok(noa_code_core::Response {
                blocks: vec![Block::Text(
                    json!({"action":"configure","script":"printf 'fixture line\\n'"}).to_string(),
                )],
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            })
        }
    }

    #[tokio::test]
    async fn statusline_workflow_only_installs_the_script_after_review() {
        let directory = noa_code_tools::tempdir().unwrap();
        let root = directory.path();
        let setting = root.join("settings.json");
        for approve in ["n", "y"] {
            configure(
                "Show a fixture label",
                root,
                || Ok(Box::new(StatusDraft)),
                |question| {
                    assert_eq!(question, "Save this status line? [y/N] ");
                    assert!(std::fs::read_dir(root).unwrap().next().is_none());
                    Ok(Some(approve.into()))
                },
            )
            .await
            .unwrap();
        }
        let saved = settings::read_object(&setting, root).unwrap();
        let command =
            noa_code_tools::hooks::CommandHook::from_config(&saved["statusLine"]).unwrap();
        assert_eq!(
            command.status_line(root, b"{}", (80, 24)).await.unwrap(),
            "fixture line\n"
        );
        configure(
            "clear",
            root,
            || panic!("clearing must not request a model"),
            |question| {
                assert_eq!(question, "Remove the personal status line? [y/N] ");
                Ok(Some("y".into()))
            },
        )
        .await
        .unwrap();
        assert!(
            !settings::read_object(&setting, root)
                .unwrap()
                .contains_key("statusLine")
        );
    }

    #[tokio::test]
    async fn syntax_check_never_runs_the_script_and_detects_incomplete_commands() {
        let directory = noa_code_tools::tempdir().unwrap();
        let marker = directory.path().join("started");
        check_syntax(&format!("touch '{}'\n", marker.display()))
            .await
            .unwrap();
        assert!(!marker.exists());
        assert!(check_syntax("if true; then\n").await.is_err());
    }

    #[test]
    fn saving_a_reviewed_status_line_keeps_other_settings_and_rejects_stale_edits() {
        let directory = noa_code_tools::tempdir().unwrap();
        let root = directory.path();
        let initial = json!({"type":"command","command":"true","padding":2,"refreshInterval":5});
        settings::update_settings_file(root, "settings.json", |object| {
            object.insert("statusLine".into(), initial.clone());
            object.insert("disableAgentView".into(), true.into());
            Ok(())
        })
        .unwrap();
        let script = settings::save_status_line(root, Some(&initial), Some("printf fixture\n"))
            .unwrap()
            .unwrap();
        let current = settings::read_object(&root.join("settings.json"), root).unwrap();
        assert_eq!(current["statusLine"]["padding"], 2);
        assert_eq!(current["statusLine"]["refreshInterval"], 5);
        assert_eq!(current["disableAgentView"], true);
        assert_eq!(
            std::fs::read_to_string(&script).unwrap(),
            "printf fixture\n"
        );
        assert!(settings::save_status_line(root, Some(&initial), None).is_err());
        assert_eq!(
            settings::read_object(&root.join("settings.json"), root).unwrap(),
            current
        );
    }
}
