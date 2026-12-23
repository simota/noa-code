use std::io;
use std::path::Path;

pub fn api_key(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => return Ok(value),
        Ok(_) => return Err(format!("{name} is empty")),
        Err(std::env::VarError::NotUnicode(_)) => return Err(format!("{name} must be UTF-8")),
        Err(std::env::VarError::NotPresent) => {}
    }
    let Some(path) = crate::private_config::directory().map(|directory| directory.join("env"))
    else {
        return Err(format!(
            "{name} is not set. Export {name} in your shell, then start noa-code again."
        ));
    };
    if let Some(value) =
        read_key(&path, name).map_err(|error| format!("cannot read {}: {error}", path.display()))?
    {
        return Ok(value);
    }
    Err(missing_key(name, &path))
}

fn missing_key(name: &str, path: &Path) -> String {
    format!(
        "{name} is not set. Export {name} in your shell, or add the line {name}=<key> to {} (a file only you can read, mode 0600), then start noa-code again.",
        path.display()
    )
}

fn read_key(path: &Path, name: &str) -> io::Result<Option<String>> {
    let Some(contents) = crate::private_config::read(path)? else {
        return Ok(None);
    };
    let mut key = None;
    for (index, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (field, value) = line
            .split_once('=')
            .ok_or_else(|| io::Error::other(format!("expected KEY=value on line {}", index + 1)))?;
        if field.trim() == name {
            if key.is_some() || value.trim().is_empty() {
                return Err(io::Error::other(format!(
                    "duplicate or empty {name} on line {}",
                    index + 1
                )));
            }
            key = Some(value.trim().to_owned());
        }
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn only_private_regular_files_supply_literal_values() {
        let workspace = noa_code_noa::WorkerFiles::prepare("").unwrap();
        let path = workspace.task().with_file_name("env");
        let name = "OPENAI_API_KEY";
        assert_eq!(read_key(&path, name).unwrap(), None);
        fs::write(
            &path,
            "# fixture\r\n\nOPENAI_MODEL=unused\nOPENAI_API_KEY=literal=$HOME#value\r\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            read_key(&path, name).unwrap().as_deref(),
            Some("literal=$HOME#value")
        );
        assert_eq!(read_key(&path, "ANTHROPIC_API_KEY").unwrap(), None);
        let link = path.with_file_name("link");
        symlink(&path, &link).unwrap();
        assert!(read_key(&link, name).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(
            read_key(&path, name)
                .unwrap_err()
                .to_string()
                .contains("0600")
        );
    }

    #[test]
    fn a_missing_key_names_the_variable_and_the_file_that_can_hold_it() {
        let path = Path::new("/home/fixture/.config/noa-code/env");
        let message = missing_key("ANTHROPIC_API_KEY", path);
        assert!(message.starts_with("ANTHROPIC_API_KEY is not set."));
        assert!(message.contains("Export ANTHROPIC_API_KEY"));
        assert!(message.contains("ANTHROPIC_API_KEY=<key> to /home/fixture/.config/noa-code/env"));
        assert!(message.contains("0600"));
    }

    #[test]
    fn malformed_files_report_the_line_without_its_contents() {
        let workspace = noa_code_noa::WorkerFiles::prepare("").unwrap();
        let path = workspace.task();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        for input in [
            "OPENAI_API_KEY=a\nprivate-fixture",
            "OPENAI_API_KEY=a\nOPENAI_API_KEY=private-fixture",
        ] {
            fs::write(&path, input).unwrap();
            let error = read_key(&path, "OPENAI_API_KEY").unwrap_err().to_string();
            assert!(error.contains("line 2"));
            assert!(!error.contains("private-fixture"));
        }
    }
}
