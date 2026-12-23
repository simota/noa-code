use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub(crate) const CODE_MODE: &str = "codeMode";
pub(crate) const WORKFLOW_AUTO_LAUNCH: &str = "workflowAutoLaunch";

pub(crate) fn path() -> Option<PathBuf> {
    crate::managed_sessions::state_directory()
        .ok()
        .map(|state| state.join("consents.json"))
}

pub(crate) fn given(path: Option<&Path>, key: &str) -> bool {
    path.and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|consents| consents[key] == Value::Bool(true))
}

pub(crate) fn record(path: &Path, key: &str) -> io::Result<()> {
    let mut consents = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
        .unwrap_or_default();
    consents.insert(key.into(), Value::Bool(true));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::settings::replace_file_contents(path, &Value::Object(consents).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consents_are_kept_per_key_in_the_noa_code_state_file() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let path = workspace.path().join("state/noa-code/consents.json");
        assert!(!given(Some(&path), CODE_MODE));
        record(&path, CODE_MODE).unwrap();
        assert!(given(Some(&path), CODE_MODE));
        assert!(!given(Some(&path), WORKFLOW_AUTO_LAUNCH));
        record(&path, WORKFLOW_AUTO_LAUNCH).unwrap();
        assert!(given(Some(&path), CODE_MODE));
        assert!(given(Some(&path), WORKFLOW_AUTO_LAUNCH));
        assert!(!given(None, CODE_MODE));
    }
}
