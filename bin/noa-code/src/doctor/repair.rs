use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use noa_code_agent::InstructionSources;
use noa_code_tools::{PermissionMode, PermissionRules, ProtectedPaths};
use serde_json::{Map, Value};

use super::{duplicates, label};
use crate::settings;

pub(crate) struct Repair {
    pub(super) path: PathBuf,
    pub(super) change: RepairChange,
}

pub(super) enum RepairChange {
    RemoveModel(Value),
    TrailingCommas {
        expected: String,
        replacement: String,
        removed: usize,
    },
    InstructionDuplicates(duplicates::InstructionRepair),
}

impl Repair {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn kind(&self) -> &'static str {
        match self.change {
            RepairChange::InstructionDuplicates(_) => "instruction repair",
            _ => "settings repair",
        }
    }

    pub(crate) fn references_allowed(&self, directories: &settings::DirectorySettings) -> bool {
        match &self.change {
            RepairChange::InstructionDuplicates(repair) => {
                directories.instructions().is_some_and(|loader| {
                    loader.permits(&self.path) && repair.references_allowed(loader)
                })
            }
            _ => true,
        }
    }

    pub(crate) fn proposal(&self) -> String {
        let path = label(&self.path);
        match &self.change {
            RepairChange::RemoveModel(_) => format!("Remove the invalid model value from {path}"),
            RepairChange::TrailingCommas { removed, .. } => {
                let comma = if *removed == 1 { "comma" } else { "commas" };
                format!(
                    "Remove {removed} trailing {comma} from {path} so the settings can take effect"
                )
            }
            RepairChange::InstructionDuplicates(repair) => repair.proposal(&self.path),
        }
    }

    pub(crate) fn apply(&self) -> io::Result<()> {
        match &self.change {
            RepairChange::RemoveModel(model) => self.remove_model(model),
            RepairChange::TrailingCommas {
                expected,
                replacement,
                ..
            } => settings::repair_settings_syntax(&self.path, expected, replacement),
            RepairChange::InstructionDuplicates(repair) => repair.apply(&self.path),
        }
    }

    fn remove_model(&self, model: &Value) -> io::Result<()> {
        let directory = self.path.parent().expect("settings file directory");
        let name = self
            .path
            .file_name()
            .and_then(OsStr::to_str)
            .expect("settings filename");
        let update = |settings: &mut Map<String, Value>| {
            if settings.get("model") != Some(model) {
                return Err(io::Error::other(
                    "model changed after the repair was proposed",
                ));
            }
            settings.remove("model");
            Ok(())
        };
        settings::update_project_object(directory, name, update)
    }
}

pub(crate) fn repairs(
    cwd: &Path,
    user: Option<&Path>,
    sources: InstructionSources,
    rules: &PermissionRules,
    mode: PermissionMode,
    protected: &ProtectedPaths,
) -> Vec<Repair> {
    let mut repairs = Vec::new();
    settings::inspect_file_layers(cwd, user, sources, |path, root| {
        let proposal = (|| {
            let path = std::path::absolute(path).ok()?;
            if !rules.permits_confirmed_file_update(cwd, &path, mode, protected) {
                return None;
            }
            let parent = path.parent()?;
            let anchored = parent.canonicalize().ok()?;
            if root.is_some() && anchored != parent {
                return None;
            }
            let bytes = settings::read_personal_file(&path, root.unwrap_or(&anchored)).ok()??;
            let path = anchored.join(path.file_name()?);
            let change = match serde_json::from_slice::<Map<String, Value>>(&bytes) {
                Ok(mut value) => RepairChange::RemoveModel(
                    value.remove("model").filter(|model| !model.is_string())?,
                ),
                Err(_) => {
                    let expected = String::from_utf8(bytes).ok()?;
                    let (replacement, removed) = remove_trailing_commas(&expected)?;
                    RepairChange::TrailingCommas {
                        expected,
                        replacement,
                        removed,
                    }
                }
            };
            Some(Repair { path, change })
        })();
        repairs.extend(proposal);
    });
    repairs
}

pub(super) fn remove_trailing_commas(text: &str) -> Option<(String, usize)> {
    let mut quoted = false;
    let mut escaped = false;
    let mut significant = None;
    let mut commas = Vec::new();
    for (offset, byte) in text.bytes().enumerate() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else if !byte.is_ascii_whitespace() {
            if let Some((comma, b',')) = significant
                && matches!(byte, b'}' | b']')
                && text.as_bytes()[..comma]
                    .iter()
                    .rev()
                    .find(|byte| !byte.is_ascii_whitespace())
                    .is_some_and(|byte| !matches!(byte, b'{' | b'[' | b',' | b':'))
            {
                commas.push(comma);
            }
            significant = Some((offset, byte));
            quoted = byte == b'"';
        }
    }
    if commas.is_empty() {
        return None;
    }
    let mut replacement = String::with_capacity(text.len() - commas.len());
    let mut start = 0;
    for &comma in &commas {
        replacement.push_str(&text[start..comma]);
        start = comma + 1;
    }
    replacement.push_str(&text[start..]);
    serde_json::from_str::<Map<String, Value>>(&replacement).ok()?;
    Some((replacement, commas.len()))
}
