use std::io;

use serde_json::Value;

pub(super) struct Document {
    source: String,
    json: String,
    trailing_comma: bool,
    pub(super) value: Value,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid JSON with comments")
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

impl Document {
    pub(super) fn parse(source: String) -> io::Result<Self> {
        let original = source.as_bytes();
        let mut json = original.to_vec();
        let mut at = 0;
        if source.starts_with('\u{feff}') {
            json[..3].fill(b' ');
            at = 3;
        }
        let mut commas = Vec::new();
        while at < original.len() {
            match &original[at..] {
                [b'"', ..] => {
                    at += 1;
                    while let Some(byte) = original.get(at) {
                        at += 1;
                        match byte {
                            b'"' => break,
                            b'\\' => at += 1,
                            _ => (),
                        }
                    }
                }
                [b'/', b'/', rest @ ..] => {
                    let end = at
                        + 2
                        + rest
                            .iter()
                            .position(|byte| matches!(byte, b'\r' | b'\n'))
                            .unwrap_or(rest.len());
                    json[at..end].fill(b' ');
                    at = end;
                }
                [b'/', b'*', rest @ ..] => {
                    let end = at
                        + 4
                        + rest
                            .windows(2)
                            .position(|pair| pair == b"*/")
                            .ok_or_else(invalid)?;
                    for byte in &mut json[at..end] {
                        if !matches!(*byte, b'\r' | b'\n') {
                            *byte = b' ';
                        }
                    }
                    at = end;
                }
                [b',', ..] => {
                    commas.push(at);
                    at += 1;
                }
                _ => at += 1,
            }
        }
        let close = json.iter().rposition(|byte| !byte.is_ascii_whitespace());
        let mut trailing_comma = false;
        for comma in commas.into_iter().rev() {
            let after = skip_space(&json, comma + 1);
            if matches!(json.get(after), Some(b']' | b'}'))
                && json[..comma]
                    .iter()
                    .rfind(|byte| !byte.is_ascii_whitespace())
                    .is_some_and(|byte| !matches!(byte, b'[' | b'{' | b',' | b':'))
            {
                json[comma] = b' ';
                trailing_comma |= close == Some(after);
            }
        }
        let json = String::from_utf8(json).expect("masked UTF-8 JSON");
        let value = serde_json::from_str(&json).map_err(|_| invalid())?;
        Ok(Self {
            source,
            json,
            trailing_comma,
            value,
        })
    }

    fn append(&self, entries: &str, empty: bool) -> String {
        let close = self.json.trim_end().len() - 1;
        let end = self.json[..close].trim_end().len();
        let mut result = self.source.clone();
        result.insert_str(close, &format!("\n{entries}\n"));
        if !empty && !self.trailing_comma {
            result.insert(end, ',');
        }
        result
    }

    pub(super) fn append_entry(&self, entry: &Value) -> io::Result<String> {
        let entries = self.value.as_array().ok_or_else(invalid)?;
        let item = format!("  {}", serde_json::to_string(entry)?);
        Ok(self.append(&item, entries.is_empty()))
    }

    pub(super) fn set_fields(&self, settings: &[(&str, Value)]) -> io::Result<String> {
        let object = self.value.as_object().ok_or_else(invalid)?;
        let bytes = self.json.as_bytes();
        let mut at = skip_space(bytes, 0) + 1;
        let mut edits = std::collections::BTreeMap::new();
        while bytes[skip_space(bytes, at)] != b'}' {
            at = skip_space(bytes, at);
            let mut names =
                serde_json::Deserializer::from_slice(&bytes[at..]).into_iter::<String>();
            let name = names
                .next()
                .expect("validated settings key")
                .map_err(|_| invalid())?;
            at = skip_space(bytes, at + names.byte_offset()) + 1;
            let begin = skip_space(bytes, at);
            let mut values =
                serde_json::Deserializer::from_slice(&bytes[begin..]).into_iter::<Value>();
            let value = values
                .next()
                .expect("validated settings value")
                .map_err(|_| invalid())?;
            let end = begin + values.byte_offset();
            if let Some((_, desired)) = settings.iter().find(|(key, _)| *key == name) {
                edits.insert(name, (begin..end, value != *desired, desired));
            }
            at = skip_space(bytes, end);
            if bytes[at] == b',' {
                at += 1;
            }
        }
        let missing = settings
            .iter()
            .filter(|(key, _)| !object.contains_key(*key))
            .map(|(key, value)| {
                Ok(format!(
                    "  {}: {}",
                    serde_json::to_string(key)?,
                    serde_json::to_string(value)?
                ))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut result = if missing.is_empty() {
            self.source.clone()
        } else {
            self.append(&missing.join(",\n"), object.is_empty())
        };
        let mut edits = edits
            .into_values()
            .filter(|(_, change, _)| *change)
            .collect::<Vec<_>>();
        edits.sort_by_key(|(range, _, _)| std::cmp::Reverse(range.start));
        for (range, _, value) in edits {
            result.replace_range(range, &serde_json::to_string(value)?);
        }
        Ok(result)
    }
}
