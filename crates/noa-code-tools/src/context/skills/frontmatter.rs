use crate::rules::scalar_field;

pub(super) fn document(text: &str) -> (&str, &str) {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return ("", text);
    };
    let mut position = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return (&rest[..position], &rest[position + line.len()..]);
        }
        position += line.len();
    }
    ("", text)
}

pub(super) fn value<'a>(header: &'a str, key: &str) -> Option<&'a str> {
    let raw = header.lines().find_map(|line| {
        let (field, raw) = line.split_once(':')?;
        (field == key).then(|| raw.trim())
    })?;
    for quote in ['"', '\''] {
        if let Some(value) = raw
            .strip_prefix(quote)
            .and_then(|text| text.strip_suffix(quote))
        {
            return Some(value);
        }
    }
    Some(
        raw.split_once(" #")
            .map_or(raw, |(value, _)| value.trim_end()),
    )
}

pub(super) fn boolean(header: &str, key: &str) -> Option<bool> {
    match scalar_field(header, key)?.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}
