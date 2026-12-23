use std::path::{Component, Path, PathBuf};

pub fn number(value: &str) -> Option<u64> {
    let value: String = value.trim().chars().filter(|c| *c != '_').collect();
    if value.is_empty() {
        return None;
    }
    if value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse().ok();
    }
    if !value.contains(['e', 'E'])
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || b"eE.+-".contains(&b))
    {
        return None;
    }
    let parsed: f64 = value.parse().ok()?;
    (parsed.is_finite() && parsed >= 0.0 && parsed.fract() == 0.0 && parsed <= u64::MAX as f64)
        .then_some(parsed as u64)
}

pub fn plain_number(value: &str) -> Option<u64> {
    let value = value.trim();
    (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

pub fn switch(value: &str) -> Option<bool> {
    let value = value.trim();
    let matches = |words: [&str; 4]| words.iter().any(|word| value.eq_ignore_ascii_case(word));
    if matches(["1", "true", "yes", "on"]) {
        Some(true)
    } else if matches(["0", "false", "no", "off"]) {
        Some(false)
    } else {
        None
    }
}

pub fn automount_roots() -> Vec<PathBuf> {
    std::env::var("CLAUDE_CODE_AUTOMOUNT_ROOTS")
        .ok()
        .map(|value| automount_roots_from(&value))
        .unwrap_or_default()
}

pub fn automount_roots_from(raw: &str) -> Vec<PathBuf> {
    let separator = if cfg!(windows) { ';' } else { ':' };
    raw.split(separator)
        .filter_map(|entry| {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                return None;
            }
            let path = Path::new(trimmed);
            if !path.is_absolute() {
                return None;
            }
            let normalized = normalize_lexical(path)?;
            if has_symlink_component(&normalized) {
                return None;
            }
            Some(normalized)
        })
        .collect()
}

pub fn is_automount_root(directory: &Path, cwd: &Path, roots: &[PathBuf]) -> bool {
    if roots.is_empty() || directory == cwd {
        return false;
    }
    let Some(candidate) = normalize_lexical(directory) else {
        return false;
    };
    roots.iter().any(|root| root == &candidate)
}

fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    (!normalized.as_os_str().is_empty()).then_some(normalized)
}

fn has_symlink_component(path: &Path) -> bool {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        if matches!(component, Component::Normal(_))
            && let Ok(meta) = std::fs::symlink_metadata(&current)
            && meta.file_type().is_symlink()
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_accept_scientific_and_separated_spellings() {
        assert_eq!(number("600000"), Some(600_000));
        assert_eq!(number("2e3"), Some(2_000));
        assert_eq!(number("1.5E3"), Some(1_500));
        assert_eq!(number("64_000"), Some(64_000));
        assert_eq!(number(" 0 "), Some(0));
        for invalid in ["", "abc", "-1", "1.5", "1e-3", "inf", "NaN", "1e400"] {
            assert_eq!(number(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn plain_numbers_take_digits_only() {
        assert_eq!(plain_number("500"), Some(500));
        assert_eq!(plain_number("5e2"), None);
        assert_eq!(plain_number("5_00"), None);
        assert_eq!(plain_number(""), None);
    }

    #[test]
    fn switches_take_any_casing() {
        for on in ["1", "TRUE", "Yes", "on"] {
            assert_eq!(switch(on), Some(true));
        }
        for off in ["0", "false", "NO", "Off"] {
            assert_eq!(switch(off), Some(false));
        }
        assert_eq!(switch("maybe"), None);
    }

    #[test]
    fn automount_roots_parse_absolute_non_symlink_paths() {
        let base = std::env::temp_dir().join(format!(
            "noa-code-automount-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).expect("mkdir base");
        let canonical = base.canonicalize().expect("canonical");
        let real = canonical.join("auto");
        std::fs::create_dir(&real).expect("mkdir");
        #[cfg(unix)]
        let link = {
            let link = canonical.join("link");
            std::os::unix::fs::symlink(&real, &link).expect("symlink");
            link
        };
        let sep = if cfg!(windows) { ';' } else { ':' };
        #[cfg(unix)]
        let raw = format!(
            "relative/path{sep}{}/{sep}{}",
            real.display(),
            link.display()
        );
        #[cfg(not(unix))]
        let raw = format!("relative/path{sep}{}/", real.display());
        let roots = automount_roots_from(&raw);
        assert_eq!(roots, vec![real.clone()]);
        let child = real.join("project");
        assert!(is_automount_root(&real, &child, &roots));
        assert!(!is_automount_root(&real, &real, &roots));
        assert!(!is_automount_root(&child, &child, &roots));
        let _ = std::fs::remove_dir_all(&base);
    }
}
