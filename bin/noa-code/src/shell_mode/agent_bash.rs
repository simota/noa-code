use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use noa_code_agent::Interrupt;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use noa_code_tools::Bash;
use noa_code_tools::hooks::{
    ShellOutput, with_background_bash_runner, with_shell_directory, with_shell_output,
};
use serde_json::json;

use super::directory::ForegroundDirectory;
use super::{BackgroundKey, Capture, process};
use crate::background_tasks::{CHILD_SHELL, Tasks};

pub(crate) struct AgentBash {
    pub(crate) bash: Bash,
    pub(crate) tasks: Tasks,
    pub(crate) key: BackgroundKey,
    pub(crate) limits: Option<BackgroundLimits>,
    pub(crate) isolated_process: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct BackgroundLimits {
    pub(crate) default: Duration,
    pub(crate) max: Duration,
}

#[noa_code_core::async_trait]
impl Tool for AgentBash {
    fn spec(&self) -> ToolSpec {
        let mut spec = self.bash.spec();
        spec.input_schema["properties"]["run_in_background"] = json!({
            "type": "boolean",
            "description": "Run this command as a background task and return its ID and output file."
        });
        spec
    }

    fn available(&self) -> bool {
        self.bash.available()
    }

    fn result_char_limit(&self, output: &ToolOutput) -> usize {
        self.bash.result_char_limit(output)
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn interruptible(&self) -> bool {
        true
    }

    async fn run(&self, input: serde_json::Value, context: &ToolContext) -> ToolOutput {
        self.run_with_file_access(input, context).await.0
    }

    async fn run_with_file_access(
        &self,
        input: serde_json::Value,
        context: &ToolContext,
    ) -> (ToolOutput, Option<PathBuf>) {
        let prepared = match self.bash.prepare(input, true, context).await {
            Ok(prepared) => prepared,
            Err(error) => return (error, None),
        };
        let capture = match Capture::new() {
            Ok(capture) => Arc::new(capture),
            Err(error) if prepared.starts_in_background() => {
                return (
                    ToolOutput::error(format!("Cannot prepare background Bash output: {error}")),
                    None,
                );
            }
            Err(_) => return prepared.run_with_file_access(context).await,
        };
        let command = prepared.command().to_owned();
        let foreground_timeout = prepared.timeout();
        let auto_background = command.split_ascii_whitespace().next() != Some("sleep");
        let child = CHILD_SHELL.try_with(|owner| owner.is_backgrounded()).ok();
        let early = child == Some(true)
            && self.limits.is_none()
            && auto_background
            && foreground_timeout > Duration::from_secs(180);
        let explicit = prepared.starts_in_background();
        let background_timeout = self.limits.map(|limits| {
            if explicit {
                prepared
                    .requested_timeout()
                    .unwrap_or(limits.default)
                    .min(limits.max)
            } else {
                limits.default
            }
        });
        let backgrounded = Arc::new(AtomicBool::new(explicit));
        let timeout = Interrupt::default();
        let output = {
            let capture = capture.clone();
            let output = ShellOutput::new(move |chunk| capture.write(chunk), backgrounded.clone())
                .with_combined_streams();
            if auto_background {
                let timeout = timeout.clone();
                output.with_timeout_signal(move || timeout.request())
            } else {
                output
            }
        };
        let directory = ForegroundDirectory::current_shell(&backgrounded);
        let cwd = directory
            .as_ref()
            .and_then(|directory| directory.current())
            .filter(|cwd| cwd.is_dir())
            .unwrap_or_else(|| context.cwd.clone());
        let context = ToolContext {
            cwd: context.cwd.clone(),
        };
        let interrupt = Interrupt::default();
        let runner = (child == Some(true) || self.isolated_process && child.is_none()).then(|| {
            Arc::new(process::Runner::new(
                capture.clone(),
                self.tasks.run_directory().map(Path::to_path_buf),
            ))
        });
        let mut work = Box::pin({
            let interrupt = interrupt.clone();
            let runner = runner.clone();
            async move {
                let work = with_shell_directory(
                    directory,
                    with_shell_output(output, prepared.run_with_file_access(&context)),
                );
                interrupt
                    .until(async {
                        match runner {
                            Some(runner) => with_background_bash_runner(runner, work).await,
                            None => work.await,
                        }
                    })
                    .await
                    .unwrap_or_else(|| (ToolOutput::error("Shell command stopped."), None))
            }
        });
        let notice = if explicit {
            "Command started in the background".into()
        } else {
            let timed_out = timeout.until(&mut work);
            let outcome = if child.is_none() {
                let key = self.key.activate();
                key.interrupt.until(timed_out).await
            } else if early {
                tokio::time::timeout(Duration::from_secs(180), timed_out)
                    .await
                    .ok()
            } else {
                Some(timed_out.await)
            };
            match outcome {
                Some(Some(output)) => return output,
                Some(None) => timed_out_notice(foreground_timeout),
                None if early => {
                    "Command was moved to the background after running for 180s".into()
                }
                None => "Command was moved to the background".into(),
            }
        };
        backgrounded.store(true, Ordering::Release);
        capture.keep.store(true, Ordering::Release);
        let description = command.clone();
        let deadline = background_timeout.map(|limit| {
            if let Some(runner) = &runner {
                runner.set_background_deadline(limit);
            }
            tokio::time::Instant::now() + limit
        });
        let finish = async move {
            if let Some(deadline) = deadline {
                match tokio::time::timeout_at(deadline, &mut work).await {
                    Ok((output, _)) => output,
                    Err(_) => ToolOutput::error(format!(
                        "Background command {command:?} was stopped after reaching its background time limit."
                    ))
                    .with_response(json!({"backgroundTimedOut":true})),
                }
            } else {
                (&mut work).await.0
            }
        };
        capture.adopt_background(&self.tasks, description, interrupt, true, runner, finish);
        let path = capture.path.to_string_lossy();
        (
            ToolOutput::ok(format!(
                "{notice}.\nTask ID: {}\nOutput file: {path}\nSession cwd remains {}.",
                capture.id,
                cwd.display(),
            ))
            .with_response(json!({"backgroundTaskId":capture.id,"outputFile":path})),
            None,
        )
    }
}

fn timed_out_notice(foreground_timeout: Duration) -> String {
    let timeout = if foreground_timeout.subsec_millis() == 0 {
        format!("{}s", foreground_timeout.as_secs())
    } else {
        format!("{}ms", foreground_timeout.as_millis())
    };
    format!("Command did not complete within its {timeout} timeout and was moved to the background")
}
