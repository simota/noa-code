use std::fs::{self, DirBuilder};
use std::io::{self, IsTerminal};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{managed_sessions, sessions, settings};

#[cfg(any(target_os = "macos", test))]
mod iterm;
mod jsonc;

use jsonc::Document;

const SHIFT_ENTER: &str = "\x1b\r";
pub(crate) const HEADLESS: &str = "/terminal-setup requires an interactive terminal.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Editor {
    Code,
    Cursor,
    Devin,
    Zed,
}

impl Editor {
    fn detect(program: &str) -> Option<Self> {
        match program {
            "vscode" if std::env::var_os("CURSOR_TRACE_ID").is_some_and(|id| !id.is_empty()) => {
                Some(Self::Cursor)
            }
            "vscode" => Some(Self::Code),
            "cursor" => Some(Self::Cursor),
            "devin" | "devin-desktop" => Some(Self::Devin),
            "zed" => Some(Self::Zed),
            "" if std::env::var_os("ZED_TERM").is_some_and(|flag| flag == "true") => {
                Some(Self::Zed)
            }
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Code => "VS Code",
            Self::Cursor => "Cursor",
            Self::Devin => "Devin Desktop",
            Self::Zed => "Zed",
        }
    }

    fn directory(self, home: &Path) -> PathBuf {
        if self == Self::Zed {
            return std::env::var_os("XDG_CONFIG_HOME")
                .filter(|dir| Path::new(dir).is_absolute())
                .map_or_else(|| home.join(".config"), PathBuf::from)
                .join("zed");
        }
        let folder = match self {
            Self::Code => "Code",
            Self::Cursor => "Cursor",
            Self::Devin => "Devin",
            Self::Zed => unreachable!("Zed uses a separate configuration directory"),
        };
        let parent = if cfg!(target_os = "macos") {
            "Library/Application Support"
        } else {
            ".config"
        };
        home.join(parent).join(folder).join("User")
    }

    fn keymap(self) -> &'static str {
        if self == Self::Zed {
            "keymap.json"
        } else {
            "keybindings.json"
        }
    }

    fn binding(self) -> Value {
        if self == Self::Zed {
            json!({"context":"Terminal","bindings":{"shift-enter":["terminal::SendText",SHIFT_ENTER]}})
        } else {
            json!({"key":"shift+enter","command":"workbench.action.terminal.sendSequence",
                "args":{"text":SHIFT_ENTER},"when":"terminalFocus"})
        }
    }

    fn already_bound(self, entry: &Value) -> bool {
        if self == Self::Zed {
            return entry["bindings"].as_object().is_some_and(|bindings| {
                bindings
                    .keys()
                    .any(|key| key.eq_ignore_ascii_case("shift-enter"))
            }) && terminal_context(entry["context"].as_str(), "Terminal");
        }
        entry["key"]
            .as_str()
            .is_some_and(|key| key.eq_ignore_ascii_case("shift+enter"))
            && terminal_context(entry["when"].as_str(), "terminalFocus")
    }
}

fn terminal_context(context: Option<&str>, name: &str) -> bool {
    context.is_none_or(|context| {
        context.trim().is_empty()
            || context
                .split(|ch: char| ch.is_whitespace() || matches!(ch, '(' | ')' | '&' | '|'))
                .any(|word| word == name)
    })
}

pub(crate) fn command(text: &str) -> bool {
    text.trim() == "/terminal-setup"
}

pub(crate) fn uses_alt_enter() -> bool {
    let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
    program == "Apple_Terminal" || Editor::detect(&program).is_some()
}

pub(crate) fn run() {
    println!("{}", report());
}

pub(super) fn report() -> String {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return HEADLESS.to_owned();
    }
    let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
    let tmux = has_env("TMUX");
    let screen = has_env("STY");
    let remote = has_env("SSH_CONNECTION") || has_env("SSH_TTY");
    #[cfg(target_os = "macos")]
    if let Some(report) = iterm::report(&program, remote || screen, tmux) {
        return report;
    }
    #[cfg(target_os = "macos")]
    if program == "Apple_Terminal" {
        return super::apple_terminal::report(remote || screen || tmux);
    }
    let Some(editor) = Editor::detect(&program) else {
        return "Use Alt+Enter or Ctrl+J to insert a newline. Terminals that send Shift+Enter directly work without setup.".to_owned();
    };
    if tmux || screen || remote {
        return format!(
            "Run /terminal-setup in your local editor terminal to apply {} settings.\n{}",
            editor.title(),
            manual_binding(editor)
        );
    }
    let Some(home) = std::env::home_dir() else {
        return format!(
            "Cannot locate your {} settings.\n{}",
            editor.title(),
            manual_binding(editor)
        );
    };
    match install(editor, &editor.directory(&home)) {
        Ok(report) => report,
        Err(error) => format!(
            "Cannot configure {} Shift+Enter: {}\n{}",
            editor.title(),
            super::safe_text(&error.to_string()),
            manual_binding(editor)
        ),
    }
}

fn has_env(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|value| !value.is_empty())
}

fn manual_binding(editor: Editor) -> String {
    format!(
        "Add this entry to {}:\n{}",
        editor.keymap(),
        serde_json::to_string_pretty(&editor.binding()).expect("terminal key binding")
    )
}

fn install(editor: Editor, directory: &Path) -> io::Result<String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    let directory = directory.canonicalize()?;
    let _lock = settings::lock_personal_file(&directory.join(".noa-code-settings.lock"))?;
    let keymap = directory.join(editor.keymap());
    let existing = read_config(&keymap)?;
    let document = Document::parse(existing.clone().unwrap_or_else(|| "[]".to_owned()))?;
    let bindings = document
        .value
        .as_array()
        .ok_or_else(|| io::Error::other("expected a key bindings array"))?;
    let mut report = if bindings.iter().any(|entry| editor.already_bound(entry)) {
        format!(
            "{} terminal Shift+Enter key binding already configured.",
            editor.title()
        )
    } else {
        let entry = editor.binding();
        let updated = document.append_entry(&entry)?;
        let mut expected = bindings.clone();
        expected.push(entry);
        if Document::parse(updated.clone())?.value != Value::Array(expected) {
            return Err(io::Error::other("cannot verify the updated key bindings"));
        }
        replace_config(&keymap, existing.as_deref(), &updated, !bindings.is_empty())?;
        format!(
            "Installed {} terminal Shift+Enter key binding.\n{}",
            editor.title(),
            super::safe_text(&keymap.display().to_string())
        )
    };
    if editor != Editor::Zed {
        match update_editor_settings(&directory.join("settings.json")) {
            Ok(true) => {
                report.push_str("\nReload the editor window to apply the terminal settings.")
            }
            Ok(false) => (),
            Err(error) => report.push_str(&format!(
                "\nCannot update terminal settings: {}",
                super::safe_text(&error.to_string())
            )),
        }
    }
    Ok(report)
}

fn update_editor_settings(path: &Path) -> io::Result<bool> {
    const WHEEL: &str = "terminal.integrated.mouseWheelScrollSensitivity";
    const GPU: &str = "terminal.integrated.gpuAcceleration";
    let original = read_config(path)?;
    let document = Document::parse(original.clone().unwrap_or_else(|| "{}".to_owned()))?;
    let Some(mut expected) = document.value.as_object().cloned() else {
        return Err(io::Error::other("expected an editor settings object"));
    };
    let mut changes = vec![(GPU, json!("off"))];
    if !expected.contains_key(WHEEL) {
        changes.push((WHEEL, json!(3)));
    }
    let updated = document.set_fields(&changes)?;
    expected.extend(
        changes
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value)),
    );
    if Document::parse(updated.clone())?.value != Value::Object(expected) {
        return Err(io::Error::other(
            "cannot verify the updated editor settings",
        ));
    }
    if original.as_deref() == Some(&updated) {
        return Ok(false);
    }
    replace_config(path, original.as_deref(), &updated, false)?;
    Ok(true)
}

fn read_config(path: &Path) -> io::Result<Option<String>> {
    settings::read_personal_file(path, path.parent().expect("editor configuration directory"))?
        .map(|bytes| String::from_utf8(bytes).map_err(io::Error::other))
        .transpose()
}

fn replace_config(
    path: &Path,
    original: Option<&str>,
    updated: &str,
    backup: bool,
) -> io::Result<()> {
    if updated.len() >= settings::MAX_BYTES {
        return Err(io::Error::other("editor configuration exceeds 2 MiB"));
    }
    let name = path
        .file_name()
        .expect("editor configuration filename")
        .to_string_lossy();
    let id = managed_sessions::random_session_id()?;
    let temp = path.with_file_name(format!(".{name}.{id}.tmp"));
    sessions::write_private(&temp, updated).inspect_err(|error| {
        if error.kind() != io::ErrorKind::AlreadyExists {
            let _ = fs::remove_file(&temp);
        }
    })?;
    let result = (|| {
        if read_config(path)?.as_deref() != original {
            return Err(io::Error::other(
                "editor configuration changed during setup",
            ));
        }
        if let Some(original) = original {
            fs::set_permissions(&temp, path.metadata()?.permissions())?;
            if backup {
                sessions::write_private(
                    &path.with_file_name(format!("{name}.{}.bak", &id[..8])),
                    original,
                )?;
            }
            fs::rename(&temp, path)
        } else {
            fs::hard_link(&temp, path)
        }
    })();
    let _ = fs::remove_file(temp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_setup_preserves_json_comments_editor_bindings_and_custom_scroll_speed() {
        let dir = noa_code_tools::tempdir().unwrap();
        let root = dir.path();
        let keys = root.join("keybindings.json");
        let original = "[\n  // Editor binding, records \"a,b\"\n  {\"key\":\"shift+enter\",\"when\":\"editorTextFocus\",\"command\":\"fixture\"},\n]\n";
        fs::write(&keys, original).unwrap();
        let prefs = root.join("settings.json");
        fs::write(&prefs, "{\n  /* accélération */\n  \"terminal.integrated.gpuAcceleration\": \"auto\",\n  \"terminal.integrated.mouseWheelScrollSensitivity\": 8,\n}\n").unwrap();

        assert!(install(Editor::Code, root).unwrap().contains("Installed"));
        let bindings = fs::read_to_string(&keys).unwrap();
        assert!(bindings.contains("// Editor binding, records \"a,b\""));
        let updated = Document::parse(bindings.clone()).unwrap();
        assert_eq!(updated.value[0]["command"], "fixture");
        assert_eq!(updated.value[1], Editor::Code.binding());
        let backup = fs::read_dir(root)
            .unwrap()
            .map(|item| item.unwrap().path())
            .find(|path| path.extension().is_some_and(|extension| extension == "bak"))
            .unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), original);
        let settings = fs::read_to_string(&prefs).unwrap();
        assert!(settings.contains("/* accélération */"));
        let parsed = Document::parse(settings).unwrap().value;
        assert_eq!(parsed["terminal.integrated.gpuAcceleration"], "off");
        assert_eq!(parsed["terminal.integrated.mouseWheelScrollSensitivity"], 8);
        assert!(
            install(Editor::Code, root)
                .unwrap()
                .contains("already configured")
        );
        assert_eq!(fs::read_to_string(&keys).unwrap(), bindings);
    }

    #[test]
    fn zed_setup_reuses_an_existing_terminal_binding_and_leaves_a_symlink_alone() {
        let dir = noa_code_tools::tempdir().unwrap();
        let root = dir.path();
        let keymap = root.join("keymap.json");
        let custom = r#"[{"context":"Terminal && !vi_mode","bindings":{"shift-enter":["terminal::SendText","custom"]}}]"#;
        fs::write(&keymap, custom).unwrap();
        assert!(
            install(Editor::Zed, root)
                .unwrap()
                .contains("already configured")
        );
        assert_eq!(fs::read_to_string(&keymap).unwrap(), custom);
        let target = root.join("other.json");
        fs::rename(&keymap, &target).unwrap();
        std::os::unix::fs::symlink(&target, &keymap).unwrap();
        assert!(install(Editor::Zed, root).is_err());
        assert!(keymap.symlink_metadata().unwrap().is_symlink());
        assert_eq!(fs::read_to_string(target).unwrap(), custom);
    }

    #[test]
    fn setup_leaves_a_malformed_keymap_untouched() {
        let dir = noa_code_tools::tempdir().unwrap();
        let keymap = dir.path().join("keymap.json");
        for malformed in ["[,]", "[1,,]", "[ /* open", "[\"\" \"\"]"] {
            fs::write(&keymap, malformed).unwrap();
            assert!(install(Editor::Zed, dir.path()).is_err(), "{malformed}");
            assert_eq!(fs::read_to_string(&keymap).unwrap(), malformed);
        }
    }
}
