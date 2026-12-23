use std::future::Future;
use std::io;

use super::{SkillShellRuntime, active_shell_runtime};

pub enum SkillEffortRequest {
    Apply {
        level: String,
        reply: tokio::sync::oneshot::Sender<io::Result<()>>,
    },
    Resolve {
        level: Option<String>,
        fork_model: Option<String>,
        reply: tokio::sync::oneshot::Sender<String>,
    },
}

pub(in crate::context) const EFFORT_PLACEHOLDER: &str = "${CLAUDE_EFFORT}";

impl SkillShellRuntime {
    pub(in crate::context) async fn apply_effort(&self, level: String) -> io::Result<()> {
        let Some(requests) = &self.effort_requests else {
            return Ok(());
        };
        let (reply, applied) = tokio::sync::oneshot::channel();
        requests
            .send(SkillEffortRequest::Apply { level, reply })
            .await
            .map_err(|_| io::Error::other("skill turn ended"))?;
        applied
            .await
            .map_err(|_| io::Error::other("skill turn ended"))?
    }
}

pub(in crate::context) async fn resolve_effort(
    body: &str,
    level: Option<&str>,
    fork_model: Option<&str>,
) -> io::Result<Option<String>> {
    if !body.contains(EFFORT_PLACEHOLDER) {
        return Ok(None);
    }
    let Some(requests) = active_shell_runtime().effort_requests else {
        return Ok(None);
    };
    let (reply, resolved) = tokio::sync::oneshot::channel();
    requests
        .send(SkillEffortRequest::Resolve {
            level: level.map(str::to_owned),
            fork_model: fork_model.map(str::to_owned),
            reply,
        })
        .await
        .map_err(|_| io::Error::other("skill turn ended"))?;
    resolved
        .await
        .map(Some)
        .map_err(|_| io::Error::other("skill turn ended"))
}

pub async fn with_skill_effort_requests<T>(
    mut requests: tokio::sync::mpsc::Receiver<SkillEffortRequest>,
    mut apply: impl FnMut(&str) -> io::Result<()>,
    mut resolve: impl FnMut(Option<&str>, Option<&str>) -> String,
    work: impl Future<Output = T>,
) -> T {
    let mut work = std::pin::pin!(work);
    loop {
        tokio::select! {
            output = &mut work => return output,
            request = requests.recv() => {
                match request {
                    Some(SkillEffortRequest::Apply { level, reply }) => {
                        if !reply.is_closed() {
                            let _ = reply.send(apply(&level));
                        }
                    }
                    Some(SkillEffortRequest::Resolve { level, fork_model, reply }) => {
                        if !reply.is_closed() {
                            let _ = reply.send(resolve(level.as_deref(), fork_model.as_deref()));
                        }
                    }
                    None => return work.await,
                }
            }
        }
    }
}
