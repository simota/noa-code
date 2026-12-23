use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::Command as StdCommand;
use std::sync::RwLock;

use serde_json::Value;
use tokio::process::Command as TokioCommand;

static CONFIGURED_WRAPPER: RwLock<Option<Option<String>>> = RwLock::new(None);

pub(crate) fn set_configured(value: Option<String>) {
    *CONFIGURED_WRAPPER.write().expect("process wrapper") = Some(value);
}

pub(crate) fn effective_raw() -> Option<String> {
    if let Some(configured) = CONFIGURED_WRAPPER.read().expect("process wrapper").clone() {
        return configured.filter(|value| !value.trim().is_empty());
    }
    std::env::var("CLAUDE_CODE_PROCESS_WRAPPER")
        .ok()
        .filter(|value| !value.trim().is_empty())
}

pub(crate) fn parse(raw: &str) -> Result<Option<Vec<String>>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.starts_with('[') {
        let value: Value = serde_json::from_str(trimmed)
            .map_err(|error| format!("Invalid processWrapper JSON array: {error}"))?;
        let Value::Array(items) = value else {
            return Err("processWrapper JSON value must be a string array".into());
        };
        let mut argv = Vec::with_capacity(items.len());
        for item in items {
            let Some(text) = item.as_str() else {
                return Err("processWrapper JSON array must contain only strings".into());
            };
            argv.push(text.to_owned());
        }
        if argv.first().is_none_or(|first| first.is_empty()) {
            return Err("processWrapper launcher executable must not be empty".into());
        }
        return Ok(Some(argv));
    }

    let mut argv = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_double_quotes = false;
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_double_quotes {
            match ch {
                '"' => in_double_quotes = false,
                '\\' => {
                    if let Some(&next) = chars.peek()
                        && matches!(next, '"' | '\\')
                    {
                        chars.next();
                        current.push(next);
                    } else {
                        current.push('\\');
                    }
                }
                _ => current.push(ch),
            }
            continue;
        }
        match ch {
            '"' => {
                in_double_quotes = true;
                in_token = true;
            }
            ch if ch.is_whitespace() => {
                if ch == '\n' || ch == '\r' {
                    return Err("processWrapper must not contain unquoted newlines".into());
                }
                if in_token {
                    argv.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            ';' | '|' | '&' | '`' | '<' | '>' => {
                return Err(format!(
                    "processWrapper contains unsupported shell operator {ch:?}"
                ));
            }
            '$' if chars.peek() == Some(&'(') => {
                return Err("processWrapper must not contain shell command substitution".into());
            }
            _ => {
                current.push(ch);
                in_token = true;
            }
        }
    }
    if in_double_quotes {
        return Err("processWrapper has an unclosed double quote".into());
    }
    if in_token {
        argv.push(current);
    }
    if argv.first().is_none_or(|first| first.is_empty()) {
        return Err("processWrapper launcher executable must not be empty".into());
    }
    Ok(Some(argv))
}

pub(crate) fn resolve() -> io::Result<Option<Vec<String>>> {
    let Some(raw) = effective_raw() else {
        return Ok(None);
    };
    parse(&raw).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

pub(crate) fn argv_prefix(executable: &Path) -> io::Result<Vec<OsString>> {
    let mut argv = match resolve()? {
        Some(prefix) => prefix.into_iter().map(OsString::from).collect(),
        None => Vec::with_capacity(1),
    };
    argv.push(executable.as_os_str().to_owned());
    Ok(argv)
}

pub(crate) fn std_command(executable: &Path) -> io::Result<StdCommand> {
    let argv = argv_prefix(executable)?;
    let (program, rest) = argv.split_first().expect("executable path");
    let mut command = StdCommand::new(program);
    command.args(rest);
    Ok(command)
}

pub(crate) fn tokio_command(executable: &Path) -> io::Result<TokioCommand> {
    let argv = argv_prefix(executable)?;
    let (program, rest) = argv.split_first().expect("executable path");
    let mut command = TokioCommand::new(program);
    command.args(rest);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_wrapper_parses_argv_json_and_rejects_shell_syntax() {
        assert_eq!(parse("   ").unwrap(), None);
        assert_eq!(
            parse("/opt/corp/launcher --profile claude").unwrap(),
            Some(vec![
                "/opt/corp/launcher".into(),
                "--profile".into(),
                "claude".into(),
            ])
        );
        assert_eq!(
            parse(r#""/opt/my corp/launcher" 'a b'"#).unwrap(),
            Some(vec![
                "/opt/my corp/launcher".into(),
                "'a".into(),
                "b'".into()
            ])
        );
        assert_eq!(
            parse(r#"["/opt/corp/launcher","--profile","cc"]"#).unwrap(),
            Some(vec![
                "/opt/corp/launcher".into(),
                "--profile".into(),
                "cc".into(),
            ])
        );
        assert!(parse("/opt/corp/launcher; evil").is_err());
        assert!(parse("/opt/corp/launcher $(evil)").is_err());
        assert!(parse("/opt/corp/launcher | cat").is_err());
        assert!(parse(r#"/opt/corp/launcher "unclosed"#).is_err());
    }

    #[test]
    fn process_wrapper_wraps_executable_in_std_command() {
        let dir = noa_code_tools::tempdir().unwrap();
        let launcher = dir.path().join("launcher.sh");
        let log = dir.path().join("invoked.txt");
        noa_code_tools::subprocess::write_executable(
            &launcher,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\nshift\nexec \"$@\"\n",
                noa_code_tools::subprocess::shell_quote(&log.display().to_string())
            ),
        )
        .unwrap();

        let argv = parse(&format!("{} --tag", launcher.display()))
            .unwrap()
            .unwrap();
        let mut command = StdCommand::new(&argv[0]);
        command.args(&argv[1..]).arg("/bin/echo").arg("hello");
        let output = command.output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "hello\n");
        let recorded = std::fs::read_to_string(&log).unwrap();
        assert!(recorded.contains("--tag\n/bin/echo\nhello\n"), "{recorded}");
    }
}
