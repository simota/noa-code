use std::os::unix::fs::MetadataExt;

pub(super) fn try_install_ide_extension() -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    try_install_ide_extension_in_path(&path_var)
}

pub(super) fn try_install_ide_extension_in_path(path_var: &std::ffi::OsStr) -> Option<String> {
    for (editor_name, binary) in [
        ("VS Code", "code"),
        ("Cursor", "cursor"),
        ("Devin Desktop", "devin"),
    ] {
        let Some(cli) = std::env::split_paths(path_var)
            .map(|dir| dir.join(binary))
            .find(|candidate| {
                candidate
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
            })
        else {
            continue;
        };
        if let Ok(output) = std::process::Command::new(&cli)
            .args(["--install-extension", "anthropic.claude-code"])
            .output()
            && output.status.success()
        {
            return Some(format!(
                "Installed the Claude Code IDE extension for {editor_name}."
            ));
        }
    }
    None
}
