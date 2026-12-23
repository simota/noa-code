use std::sync::Arc;

use noa_code_core::Tool;

use super::{
    Approval, Bash, FileChangeFeedback, Glob, Grep, PermissionMode, PermissionRules, PlanFile,
    ProtectedPaths, Read, Reader, edit,
};

pub fn read_tools() -> Vec<Box<dyn Tool>> {
    read_tools_with_permissions(Arc::default(), |_| false)
}

pub fn read_tools_with_permissions(
    rules: Arc<PermissionRules>,
    approve: Approval,
) -> Vec<Box<dyn Tool>> {
    let mut tools = session_read_tools(rules.clone(), approve);
    tools.retain(|tool| rules.permits_tool(&tool.spec().name));
    tools
}

pub fn session_read_tools(rules: Arc<PermissionRules>, approve: Approval) -> Vec<Box<dyn Tool>> {
    read_tools_with_plan(rules, approve, None)
}

fn read_tools_with_plan(
    rules: Arc<PermissionRules>,
    approve: Approval,
    plan: Option<Arc<PlanFile>>,
) -> Vec<Box<dyn Tool>> {
    let access = Reader { rules, approve };
    vec![
        Box::new(Read(access.clone(), plan)),
        Box::new(Grep(access.clone())),
        Box::new(Glob(access)),
    ]
}

pub fn default_tools(
    mode: PermissionMode,
    approve: Approval,
    protected: ProtectedPaths,
) -> Vec<Box<dyn Tool>> {
    default_tools_with_permissions(mode, approve, protected, Arc::default())
}

pub fn default_tools_with_permissions(
    mode: PermissionMode,
    approve: Approval,
    protected: ProtectedPaths,
    rules: Arc<PermissionRules>,
) -> Vec<Box<dyn Tool>> {
    default_tools_with_plan(mode, approve, protected, rules, None)
}

pub fn default_tools_with_plan(
    mode: PermissionMode,
    approve: Approval,
    protected: ProtectedPaths,
    rules: Arc<PermissionRules>,
    plan: Option<Arc<PlanFile>>,
) -> Vec<Box<dyn Tool>> {
    default_tools_with_plan_and_shell(mode, approve, protected, rules, plan).0
}

pub fn default_tools_with_plan_and_shell(
    mode: PermissionMode,
    approve: Approval,
    protected: ProtectedPaths,
    rules: Arc<PermissionRules>,
    plan: Option<Arc<PlanFile>>,
) -> (Vec<Box<dyn Tool>>, Option<Bash>) {
    default_tools_with_file_feedback(mode, approve, protected, rules, plan, None)
}

pub fn default_tools_with_file_feedback(
    mode: PermissionMode,
    approve: Approval,
    protected: ProtectedPaths,
    rules: Arc<PermissionRules>,
    plan: Option<Arc<PlanFile>>,
    feedback: Option<Arc<dyn FileChangeFeedback>>,
) -> (Vec<Box<dyn Tool>>, Option<Bash>) {
    let (mut tools, shell) =
        session_tools_with_file_feedback(mode, approve, protected, rules.clone(), plan, feedback);
    tools.retain(|tool| rules.permits_tool(&tool.spec().name));
    let shell = shell.available().then_some(shell);
    (tools, shell)
}

pub fn session_tools_with_file_feedback(
    mode: PermissionMode,
    approve: Approval,
    protected: ProtectedPaths,
    rules: Arc<PermissionRules>,
    plan: Option<Arc<PlanFile>>,
    feedback: Option<Arc<dyn FileChangeFeedback>>,
) -> (Vec<Box<dyn Tool>>, Bash) {
    let mut tools = read_tools_with_plan(rules.clone(), approve, plan.clone());
    let shell = Bash::new(mode, approve, protected.clone()).with_permission_rules(rules.clone());
    tools.push(Box::new(shell.clone()));
    if mode != PermissionMode::ReadOnly {
        tools.push(Box::new(
            edit::FileChange::write(mode, approve, protected.clone())
                .with_permission_rules(rules.clone())
                .with_plan(plan.clone())
                .with_feedback(feedback.clone()),
        ));
        tools.push(Box::new(
            edit::FileChange::notebook(mode, approve, protected.clone())
                .with_permission_rules(rules.clone())
                .with_feedback(feedback.clone()),
        ));
        tools.push(Box::new(
            edit::FileChange::edit(mode, approve, protected)
                .with_permission_rules(rules.clone())
                .with_plan(plan)
                .with_feedback(feedback),
        ));
    }
    (tools, shell)
}
