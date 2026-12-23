use std::future::Future;
use std::sync::Arc;

use crate::Bash;
use crate::context::SkillHooks;

use super::{SkillEffortRequest, SkillShellGuard};

#[derive(Clone, Default)]
pub struct SkillShellRuntime {
    pub bash: Option<Bash>,
    pub disabled: bool,
    pub guard: Option<Arc<dyn SkillShellGuard>>,
    pub register_hooks: Option<Arc<SkillHookRegistrar>>,
    pub effort_requests: Option<tokio::sync::mpsc::Sender<SkillEffortRequest>>,
}

pub type SkillHookRegistrar = dyn Fn(&SkillHooks) + Send + Sync;

tokio::task_local! {
    static SKILL_SHELL_RUNTIME: SkillShellRuntime;
}

pub async fn with_skill_shell_runtime<T>(
    mut runtime: SkillShellRuntime,
    work: impl Future<Output = T>,
) -> T {
    runtime.disabled |= SKILL_SHELL_RUNTIME
        .try_with(|parent| parent.disabled)
        .unwrap_or_default();
    SKILL_SHELL_RUNTIME.scope(runtime, work).await
}

pub async fn without_skill_shell<T>(work: impl Future<Output = T>) -> T {
    with_inline_skill_hooks(None, None, work).await
}

pub async fn with_inline_skill_hooks<T>(
    register_hooks: Option<Arc<SkillHookRegistrar>>,
    effort_requests: Option<tokio::sync::mpsc::Sender<SkillEffortRequest>>,
    work: impl Future<Output = T>,
) -> T {
    with_skill_shell_runtime(
        SkillShellRuntime {
            register_hooks,
            effort_requests,
            ..SkillShellRuntime::default()
        },
        work,
    )
    .await
}

pub(in crate::context) fn active_shell_runtime() -> SkillShellRuntime {
    SKILL_SHELL_RUNTIME
        .try_with(Clone::clone)
        .unwrap_or_default()
}
