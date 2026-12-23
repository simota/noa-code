use std::collections::BTreeMap;

pub(super) fn ini_section(contents: &str, name: &str) -> Option<BTreeMap<String, String>> {
    let mut section = None;
    let mut active = false;
    let mut nested_indent = None;
    for raw in contents.trim_start_matches('\u{feff}').lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            active = header.split_whitespace().collect::<Vec<_>>().join(" ") == name;
            if active {
                section.get_or_insert_with(BTreeMap::new);
            }
            nested_indent = None;
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        if nested_indent.is_some_and(|parent| indent > parent) {
            continue;
        }
        nested_indent = None;
        if active && let Some((key, value)) = line.split_once('=') {
            let value = value.trim();
            if value.is_empty() {
                nested_indent = Some(indent);
            } else if let Some(section) = section.as_mut() {
                section.insert(key.trim().to_owned(), value.to_owned());
            }
        }
    }
    section
}
