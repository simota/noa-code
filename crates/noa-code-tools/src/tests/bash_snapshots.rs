use super::*;

fn snapshot_home(startup: &str, contents: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let marker = home.join("sourced");
    std::fs::write(
            home.join(startup),
            format!(
                "printf 'once\\n' >> {}\nset -- clobbered\necho noise\necho noise >&2\nexport STARTUP_EXPORT=leaked\n{contents}",
                subprocess::shell_quote(&marker.display().to_string())
            ),
        )
        .unwrap();
    (dir, marker)
}

fn snapshot_bash(home: &Path, shell: Option<PathBuf>, head_start: bool) -> (Bash, ShellSnapshot) {
    let snapshot = ShellSnapshot::new(home.to_owned());
    let mut rules = PermissionRules::default();
    rules.set_bash_shell(shell);
    rules.set_shell_snapshot(Some(snapshot.clone()));
    rules.set_shell_head_start(head_start);
    (
        unrestricted_bash().with_permission_rules(Arc::new(rules)),
        snapshot,
    )
}

async fn wait_for_file(path: &Path) {
    for _ in 0..500 {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{} was never written", path.display());
}

#[tokio::test]
async fn bash_applies_aliases_functions_and_options_captured_from_bashrc() {
    let (dir, marker) = snapshot_home(
        ".bashrc",
        "alias greet='printf \"hi %s\\n\"'\nshout() { printf '%s!\\n' \"$1\"; }\nshopt -s extglob\n",
    );
    let workspace = dir.path().canonicalize().unwrap();
    let (bash, _) = snapshot_bash(&workspace, None, false);
    let command = "greet there\nshout loud\n[[ abc == a@(b|x)c ]] && echo extglob\necho \"export:${STARTUP_EXPORT-unset}\"";
    for _ in 0..2 {
        let out = bash.run(json!({"command": command}), &cx(&workspace)).await;
        assert_eq!(
            out.content, "exit: 0\nhi there\nloud!\nextglob\nexport:unset\n",
            "{}",
            out.content
        );
    }
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "once\n");
}

#[tokio::test]
async fn a_bashrc_larger_than_a_pipe_buffer_reaches_the_system_bash_whole() {
    let system_bash = resolve_shell_binary("/bin/bash").expect("bash is installed at /bin/bash");
    let filler: String = (0..2000)
        .map(|index| format!("filler_{index}() {{ echo {}; }}\n", "x".repeat(80)))
        .collect();
    let (dir, _) = snapshot_home(".bashrc", &format!("{filler}alias greet='echo whole'\n"));
    let workspace = dir.path().canonicalize().unwrap();
    let (bash, _) = snapshot_bash(&workspace, Some(system_bash), false);
    let out = bash.run(json!({"command": "greet"}), &cx(&workspace)).await;
    assert_eq!(out.content, "exit: 0\nwhole\n");
}

#[tokio::test]
async fn a_read_only_command_uses_aliases_from_bashrc() {
    let (dir, _) = snapshot_home(".bashrc", "alias greet='echo contained'\n");
    let workspace = dir.path().canonicalize().unwrap();
    let mut rules = PermissionRules::default();
    rules.set_bash_shell(resolve_shell_binary("/bin/bash"));
    rules.set_shell_snapshot(Some(ShellSnapshot::new(workspace.clone())));
    let bash = Bash::new(
        PermissionMode::ReadOnly,
        |_| false,
        ProtectedPaths::default(),
    )
    .with_permission_rules(Arc::new(rules));
    let out = bash.run(json!({"command": "greet"}), &cx(&workspace)).await;
    assert_eq!(out.content, "exit: 0\ncontained\n");
}

#[tokio::test]
async fn zsh_commands_are_parsed_after_the_zshrc_snapshot_is_applied() {
    let zsh = resolve_shell_binary("/bin/zsh").expect("zsh is installed at /bin/zsh");
    let (dir, _) = snapshot_home(
        ".zshrc",
        "alias greet='print -r -- hi'\nshout() { print -r -- \"$1!\"; }\nsetopt extendedglob\n",
    );
    let workspace = dir.path().canonicalize().unwrap();
    let (bash, _) = snapshot_bash(&workspace, Some(zsh), false);
    let out = bash
        .run(
            json!({"command": "greet\nshout \"it's\"\nprint -r -- ^nothing(N[1])"}),
            &cx(&workspace),
        )
        .await;
    assert_eq!(
        out.content, "exit: 0\nhi\nit's!\nsourced\n",
        "{}",
        out.content
    );
}

#[tokio::test]
async fn the_head_start_sources_bashrc_while_the_first_command_streams() {
    let (dir, marker) = snapshot_home(".bashrc", "alias greet='echo early'\n");
    let workspace = dir.path().canonicalize().unwrap();
    let (bash, snapshot) = snapshot_bash(&workspace, None, true);
    bash.on_streaming_call();
    assert!(snapshot.started());
    wait_for_file(&marker).await;
    let out = bash.run(json!({"command": "greet"}), &cx(&workspace)).await;
    assert_eq!(out.content, "exit: 0\nearly\n");
    bash.on_streaming_call();
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "once\n");
}

#[tokio::test]
async fn without_the_head_start_bashrc_waits_for_the_command_to_run() {
    let (dir, marker) = snapshot_home(".bashrc", "alias greet='echo late'\n");
    let workspace = dir.path().canonicalize().unwrap();
    let (bash, snapshot) = snapshot_bash(&workspace, None, false);
    bash.on_streaming_call();
    assert!(!snapshot.started());
    assert!(!marker.exists());
    let out = bash.run(json!({"command": "greet"}), &cx(&workspace)).await;
    assert_eq!(out.content, "exit: 0\nlate\n");
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "once\n");
}
