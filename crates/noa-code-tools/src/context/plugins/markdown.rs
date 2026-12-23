use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};

pub(in crate::context) fn expand_plugin_markdown(
    text: &str,
    plugin: &Path,
    project: &Path,
    options: &BTreeMap<String, String>,
) -> String {
    static PATHS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\$\{(?:CLAUDE_(PLUGIN_ROOT|PROJECT_DIR)|user_config\.([A-Za-z_][A-Za-z0-9_]*))\}",
        )
        .expect("valid plugin template pattern")
    });
    PATHS
        .replace_all(text, |fields: &Captures<'_>| {
            match fields.get(1).map(|path| path.as_str()) {
                Some("PLUGIN_ROOT") => plugin.to_string_lossy().into_owned(),
                Some(_) => project.to_string_lossy().into_owned(),
                None => options
                    .get(&fields[2])
                    .cloned()
                    .unwrap_or_else(|| fields[0].to_owned()),
            }
        })
        .into_owned()
}
