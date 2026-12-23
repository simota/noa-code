use crate::support::workspace::Workspace;

pub(super) fn eval_context_workspace(files: &[(&str, &str)]) -> Workspace {
    let workspace = Workspace::new();
    for (relative, content) in [(".claude-plugin/plugin.json", r#"{"name":"fixture"}"#)]
        .into_iter()
        .chain(files.iter().copied())
    {
        let path = workspace.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    workspace
}
