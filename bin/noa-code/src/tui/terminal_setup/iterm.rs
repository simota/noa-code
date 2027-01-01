use std::process::{Command, Stdio};
use std::time::Duration;

const DOMAIN: &str = "com.googlecode.iterm2";
// https://iterm2.com/python-api/preferences.html
const CLIPBOARD: &str = "AllowClipboardAccess";
const CUSTOM_SETTINGS: &str = "LoadPrefsFromCustomFolder";
const MANUAL: &str = "Enable “Applications in terminal may access clipboard” in iTerm2 Settings → General → Selection.";

#[cfg(target_os = "macos")]
pub(super) fn report(program: &str, manual: bool, tmux: bool) -> Option<String> {
    let locale = std::env::var("LC_TERMINAL").unwrap_or_default();
    let pane = std::env::var("TMUX_PANE").unwrap_or_default();
    let client = (tmux && !manual)
        .then(|| tmux_client(&|| noa_code_core::credential_free_command("tmux"), &pane))
        .flatten();
    is_iterm(program, &locale, client.as_deref()).then(|| {
        if manual {
            MANUAL.to_owned()
        } else {
            configure(&|| Command::new("/usr/bin/defaults"))
        }
    })
}

fn is_iterm(program: &str, locale: &str, client: Option<&str>) -> bool {
    if let Some(client) = client {
        return client
            .split([' ', '('])
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("iTerm2"));
    }
    program == "iTerm.app" || (program.is_empty() && locale.eq_ignore_ascii_case("iTerm2"))
}

fn tmux_client(tmux: &dyn Fn() -> Command, pane: &str) -> Option<String> {
    if !crate::team_panes::valid_pane_id(pane) {
        return None;
    }
    let output = command(
        tmux,
        &["display-message", "-p", "-t", pane, "#{client_termtype}"],
    )?;
    let client = std::str::from_utf8(&output).ok()?.trim();
    (!client.is_empty()).then(|| client.to_owned())
}

fn configure(defaults: &dyn Fn() -> Command) -> String {
    if enabled(defaults, CUSTOM_SETTINGS) {
        return format!("iTerm2 loads settings from a custom location.\n{MANUAL}");
    }
    if enabled(defaults, CLIPBOARD) {
        return "iTerm2 terminal clipboard access is already enabled.".to_owned();
    }
    if command(defaults, &["write", DOMAIN, CLIPBOARD, "-bool", "true"]).is_some()
        && enabled(defaults, CLIPBOARD)
    {
        return "Enabled iTerm2 terminal clipboard access for /copy. Restart iTerm2 to apply the setting.".to_owned();
    }
    format!("Could not enable iTerm2 terminal clipboard access.\n{MANUAL}")
}

fn enabled(defaults: &dyn Fn() -> Command, key: &str) -> bool {
    command(defaults, &["read", DOMAIN, key]).is_some_and(|value| value.trim_ascii() == b"1")
}

fn command(program: &dyn Fn() -> Command, args: &[&str]) -> Option<Vec<u8>> {
    super::super::terminal_command_output(
        program().args(args).stdin(Stdio::null()),
        Duration::from_millis(500),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn script(file: std::path::PathBuf, body: &str) -> impl Fn() -> Command {
        fs::write(&file, body).unwrap();
        move || {
            let mut shell = Command::new("/bin/sh");
            shell.arg(&file);
            shell
        }
    }

    #[test]
    fn iterm_setup_recognizes_the_tmux_client_over_inherited_program() {
        let dir = noa_code_tools::tempdir().unwrap();
        let tmux = script(
            dir.path().join("tmux"),
            r#"[ "$#" -eq 5 ] && [ "$*" = 'display-message -p -t %15 #{client_termtype}' ] || exit 1
printf 'iTerm2 3.6.6\n'"#,
        );
        let client = tmux_client(&tmux, "%15").unwrap();
        assert!(is_iterm("vscode", "", Some(&client)));
        assert!(is_iterm("iTerm.app", "", None));
        assert!(is_iterm("", "iTerm2", None));
        assert!(!is_iterm("vscode", "iTerm2", None));
        assert!(!is_iterm("iTerm.app", "iTerm2", Some("Ghostty(1.2)")));
        assert!(tmux_client(&tmux, "%invalid").is_none());
    }

    #[test]
    fn iterm_setup_writes_and_verifies_only_the_clipboard_preference() {
        let dir = noa_code_tools::tempdir().unwrap();
        let defaults = script(
            dir.path().join("defaults"),
            r#"cd -- "$(dirname -- "$0")" || exit 1
[ "$2" = com.googlecode.iterm2 ] || exit 1
case "$1:$3" in
    read:LoadPrefsFromCustomFolder) cat custom ;;
    read:AllowClipboardAccess) cat clipboard ;;
    write:AllowClipboardAccess)
        [ "$#" -eq 5 ] && [ "$4" = -bool ] && [ "$5" = true ] || exit 1
        printf 'write\n' >> writes
        [ -e reject ] || printf '1\n' > clipboard ;;
    *) exit 1 ;;
esac"#,
        );
        let marker = dir.path().join("clipboard");
        fs::write(dir.path().join("custom"), "1\n").unwrap();
        assert!(configure(&defaults).contains(MANUAL));
        assert!(!marker.exists());
        fs::remove_file(dir.path().join("custom")).unwrap();
        assert!(configure(&defaults).contains("Restart iTerm2"));
        assert_eq!(fs::read_to_string(&marker).unwrap(), "1\n");
        assert!(configure(&defaults).contains("already enabled"));
        assert_eq!(
            fs::read_to_string(dir.path().join("writes")).unwrap(),
            "write\n"
        );
        fs::remove_file(marker).unwrap();
        fs::write(dir.path().join("reject"), "").unwrap();
        assert!(configure(&defaults).contains(MANUAL));
    }
}
