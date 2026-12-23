pub fn rule_parts(text: &str) -> (&str, Vec<String>) {
    let Some((header, body)) = frontmatter(text) else {
        return (text, Vec::new());
    };
    let paths = header_field(header, "paths").map_or_else(Vec::new, |(value, _, _)| {
        if matches!(
            value.to_ascii_lowercase().as_str(),
            "null" | "~" | "false" | "true"
        ) || value.starts_with('{')
            || value.parse::<f64>().is_ok()
        {
            Vec::new()
        } else {
            list_field(header, "paths")
                .unwrap_or_default()
                .into_iter()
                .filter(|path| !path.trim().is_empty())
                .collect()
        }
    });
    (body, paths)
}

pub fn frontmatter(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start_matches('\u{feff}');
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let mut end = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Some((&rest[..end], &rest[end + line.len()..]));
        }
        end += line.len();
    }
    None
}

pub fn set_frontmatter_plain_scalar(text: &mut String, field: &str, value: &str) -> bool {
    let Some((header, _)) = frontmatter(text) else {
        return false;
    };
    let opening_len = text.find('\n').expect("frontmatter opening line") + 1;
    let line_ending = if text[..opening_len].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let indentation = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let mut offset = opening_len;
    let mut lines = header
        .split_inclusive('\n')
        .map(|raw| {
            let start = offset;
            offset += raw.len();
            (start, offset, raw.trim_end_matches(['\r', '\n']))
        })
        .filter(|(_, _, line)| !without_comment(line).is_empty())
        .peekable();
    let indent = if let Some((_, _, line)) = lines.peek() {
        if structured_pair(without_comment(line)).is_none() {
            return false;
        }
        indentation(line)
    } else {
        0
    };
    let existing = lines.find_map(|(start, end, line)| {
        let (key, raw_value) = structured_pair(line.trim_start())?;
        (indentation(line) == indent
            && without_comment(key) == key.trim()
            && scalar(key).as_deref() == Some(field))
        .then_some((start + line.len() - raw_value.len(), end, raw_value))
    });
    if let Some((start, line_end, raw_value)) = existing {
        let old = without_comment(raw_value);
        let suffix = if old.is_empty() {
            raw_value
        } else {
            &raw_value[raw_value.len() - raw_value.trim_start().len() + old.len()..]
        };
        let end = lines
            .take_while(|(_, _, line)| {
                indentation(line) > indent
                    || old.is_empty()
                        && indentation(line) == indent
                        && line.trim_start_matches(' ').starts_with("- ")
            })
            .last()
            .map_or(line_end, |(_, end, _)| end);
        let replacement = format!(" {value}{suffix}{line_ending}");
        if text[start..end] == replacement {
            return false;
        }
        text.replace_range(start..end, &replacement);
    } else {
        text.insert_str(
            opening_len + header.len(),
            &format!("{blank:indent$}{field}: {value}{line_ending}", blank = ""),
        );
    }
    true
}

fn header_field<'a>(header: &'a str, field: &str) -> Option<(&'a str, usize, &'a str)> {
    let indentation = |line: &str| line.len() - line.trim_start().len();
    let base = header
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with(['#', '-']))
        .map(indentation)
        .min();
    let mut offset = 0;
    for raw in header.split_inclusive('\n') {
        offset += raw.len();
        let line = raw.trim_end_matches(['\r', '\n']);
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if Some(indentation(line)) != base || scalar(key).as_deref() != Some(field) {
            continue;
        }
        return Some((without_comment(value), indentation(line), &header[offset..]));
    }
    None
}

pub fn has_field(header: &str, field: &str) -> bool {
    header_field(header, field).is_some()
}

pub fn scalar_field(header: &str, field: &str) -> Option<String> {
    let (value, _, rest) = header_field(header, field)?;
    if matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
        let separator = if value.starts_with('|') { "\n" } else { " " };
        return Some(
            rest.lines()
                .take_while(|line| line.is_empty() || line.starts_with(char::is_whitespace))
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(separator),
        );
    }
    scalar(value)
}

pub fn list_field(header: &str, field: &str) -> Option<Vec<String>> {
    let (value, _, rest) = header_field(header, field)?;
    let split_space = matches!(field, "allowed-tools" | "disallowed-tools");
    let tool_list = split_space || matches!(field, "tools" | "disallowedTools");
    Some(if value.is_empty() {
        rest.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map_while(|line| line.strip_prefix("- "))
            .filter_map(scalar)
            .collect()
    } else if let Some(flow) = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    {
        split_list(flow, tool_list, false)
            .into_iter()
            .filter_map(scalar)
            .collect()
    } else {
        scalar(value).map_or_else(Vec::new, |value| {
            split_list(&value, tool_list, split_space)
                .into_iter()
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect()
        })
    })
}

pub fn structured_list_field(header: &str, field: &str) -> Option<Vec<serde_json::Value>> {
    match structured_field(header, field)? {
        serde_json::Value::Array(entries) => Some(entries),
        _ => None,
    }
}

pub fn structured_map_field(
    header: &str,
    field: &str,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    match structured_field(header, field)? {
        serde_json::Value::Object(entries) => Some(entries),
        _ => None,
    }
}

pub fn structured_mapping(text: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    let mut lines = StructuredLines(
        text.trim_start_matches('\u{feff}')
            .split_inclusive('\n')
            .peekable(),
    );
    let Some((indent, _)) = lines.peek() else {
        return Some(serde_json::Map::new());
    };
    let serde_json::Value::Object(fields) = structured_block(&mut lines, indent, 0)? else {
        return None;
    };
    lines.peek().is_none().then_some(fields)
}

fn structured_field(header: &str, field: &str) -> Option<serde_json::Value> {
    let (value, field_indent, rest) = header_field(header, field)?;
    if !value.is_empty() {
        return structured_value(value, 0);
    }
    let mut lines = StructuredLines(rest.split_inclusive('\n').peekable());
    let (indent, line) = lines.peek()?;
    if indent > field_indent || indent == field_indent && line.starts_with("- ") {
        structured_block(&mut lines, indent, 0)
    } else {
        None
    }
}

struct StructuredLines<'a>(std::iter::Peekable<std::str::SplitInclusive<'a, char>>);

impl<'a> StructuredLines<'a> {
    fn peek(&mut self) -> Option<(usize, &'a str)> {
        loop {
            let raw = *self.0.peek()?;
            let line = without_comment(raw);
            if !line.is_empty() {
                return Some((raw.len() - raw.trim_start().len(), line));
            }
            self.0.next();
        }
    }
}

fn structured_block(
    lines: &mut StructuredLines<'_>,
    indent: usize,
    depth: usize,
) -> Option<serde_json::Value> {
    use serde_json::{Map, Value};

    if depth > 8 {
        return None;
    }
    if lines.peek()?.1.starts_with("- ") {
        let mut entries = Vec::new();
        while let Some((current, line)) = lines.peek() {
            if current < indent {
                break;
            }
            let Some(entry) = line.strip_prefix("- ").filter(|_| current == indent) else {
                break;
            };
            lines.0.next();
            if let Some((key, value)) = structured_pair(entry) {
                let key_indent = indent + line.len() - entry.len();
                let value = structured_map_value(lines, key_indent, depth, value)?;
                let mut mapping = Map::from_iter([(scalar(key)?, value)]);
                if lines.peek().is_some_and(|(next, _)| next == key_indent) {
                    let Value::Object(fields) = structured_block(lines, key_indent, depth + 1)?
                    else {
                        return None;
                    };
                    for (key, value) in fields {
                        if mapping.insert(key, value).is_some() {
                            return None;
                        }
                    }
                }
                entries.push(Value::Object(mapping));
            } else {
                entries.push(structured_map_value(lines, indent, depth, entry)?);
            }
            if lines.peek().is_some_and(|(next, _)| next > indent) {
                return None;
            }
        }
        return Some(Value::Array(entries));
    }
    let mut entries = Map::new();
    while let Some((current, line)) = lines.peek() {
        if current < indent {
            break;
        }
        if current != indent {
            return None;
        }
        let (key, value) = structured_pair(line)?;
        let key = scalar(key)?;
        lines.0.next();
        let value = structured_map_value(lines, indent, depth, value)?;
        if entries.insert(key, value).is_some() {
            return None;
        }
    }
    Some(Value::Object(entries))
}

fn structured_map_value(
    lines: &mut StructuredLines<'_>,
    indent: usize,
    depth: usize,
    value: &str,
) -> Option<serde_json::Value> {
    let value = value.trim();
    if value.starts_with(['|', '>']) {
        return BlockScalar::parse(value)?
            .read(lines, indent)
            .map(serde_json::Value::String);
    }
    if !value.is_empty() {
        return structured_value(value, depth + 1);
    }
    match lines.peek() {
        Some((next, line)) if next > indent || next == indent && line.starts_with("- ") => {
            structured_block(lines, next, depth + 1)
        }
        _ => Some(serde_json::Value::Null),
    }
}

enum Chomping {
    Strip,
    Clip,
    Keep,
}

struct BlockScalar {
    folded: bool,
    indentation: Option<usize>,
    chomping: Chomping,
}

impl BlockScalar {
    fn parse(value: &str) -> Option<Self> {
        let (style, indicators) = value.as_bytes().split_first()?;
        let mut indentation = None;
        let mut chomping = None;
        for &indicator in indicators {
            match indicator {
                b'1'..=b'9' if indentation.is_none() => {
                    indentation = Some(usize::from(indicator - b'0'));
                }
                b'-' if chomping.is_none() => chomping = Some(Chomping::Strip),
                b'+' if chomping.is_none() => chomping = Some(Chomping::Keep),
                _ => return None,
            }
        }
        Some(Self {
            folded: *style == b'>',
            indentation,
            chomping: chomping.unwrap_or(Chomping::Clip),
        })
    }

    fn read(&self, lines: &mut StructuredLines<'_>, parent: usize) -> Option<String> {
        let mut indentation = self.indentation.map(|offset| parent + offset);
        let mut leading_spaces = 0;
        let mut previous_plain = None;
        let mut breaks = 0;
        let mut text = String::new();
        while let Some(&raw) = lines.0.peek() {
            let line = raw.trim_end_matches(['\r', '\n']);
            let unindented = line.trim_start_matches(' ');
            let spaces = line.len() - unindented.len();
            if unindented.is_empty() {
                leading_spaces = leading_spaces.max(spaces);
            } else if spaces <= parent {
                break;
            } else {
                if spaces < indentation.unwrap_or(leading_spaces) {
                    if unindented.starts_with('#') {
                        break;
                    }
                    return None;
                }
                indentation.get_or_insert(spaces);
            }
            lines.0.next();
            let content = indentation.map_or("", |indent| &line[spaces.min(indent)..]);
            if !content.is_empty() {
                let plain = !content.starts_with([' ', '\t']);
                if self.folded && previous_plain == Some(true) && plain {
                    if breaks == 1 {
                        text.push(' ');
                    } else {
                        text.extend(std::iter::repeat_n('\n', breaks - 1));
                    }
                } else {
                    text.extend(std::iter::repeat_n('\n', breaks));
                }
                text.push_str(content);
                previous_plain = Some(plain);
                breaks = 0;
            }
            breaks += usize::from(raw.ends_with('\n'));
        }
        let trailing = match self.chomping {
            Chomping::Keep => breaks,
            Chomping::Clip if previous_plain.is_some() => breaks.min(1),
            _ => 0,
        };
        text.extend(std::iter::repeat_n('\n', trailing));
        Some(text)
    }
}

fn structured_pair(value: &str) -> Option<(&str, &str)> {
    mapping_pair(value, false)
}

fn mapping_pair(value: &str, flow: bool) -> Option<(&str, &str)> {
    let mut split = None;
    scan_patterns(value, |index, ch, quoted, top_level| {
        if ch == ':' && !quoted && top_level && split.is_none() {
            let key = &value[..index];
            let after = &value[index + 1..];
            if after.is_empty()
                || after.starts_with(char::is_whitespace)
                || flow && (after.starts_with(['[', '{']) || key.starts_with(['\'', '"']))
            {
                split = Some((key, after));
            }
        }
    });
    split
}

fn flow_field(key: &str, value: &str, depth: usize) -> Option<(String, serde_json::Value)> {
    let key = key.trim();
    if key.starts_with(['[', '{', '*', '&', '!', '|', '>']) {
        return None;
    }
    let value = value.trim();
    let value = if value.is_empty() {
        serde_json::Value::Null
    } else {
        structured_value(value, depth)?
    };
    Some((scalar(key)?, value))
}

fn structured_value(value: &str, depth: usize) -> Option<serde_json::Value> {
    use serde_json::{Map, Value};

    if depth > 8 {
        return None;
    }
    if let Ok(json) = serde_json::from_str(value) {
        return Some(json);
    }
    if let Some(object) = value
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
    {
        let mut fields = Map::new();
        let object = object.trim();
        if !object.is_empty() {
            for entry in split_patterns(object.strip_suffix(',').unwrap_or(object), false) {
                let entry = entry.trim();
                let (key, value) = mapping_pair(entry, true).unwrap_or((entry, ""));
                let (key, value) = flow_field(key, value, depth + 1)?;
                if fields.insert(key, value).is_some() {
                    return None;
                }
            }
        }
        return Some(Value::Object(fields));
    }
    if let Some(list) = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    {
        return split_patterns(list, false)
            .into_iter()
            .filter(|item| !item.trim().is_empty())
            .map(|item| {
                let item = item.trim();
                if let Some((key, value)) = mapping_pair(item, true) {
                    let field = flow_field(key, value, depth + 2)?;
                    Some(Value::Object(Map::from_iter([field])))
                } else {
                    structured_value(item, depth + 1)
                }
            })
            .collect::<Option<Vec<_>>>()
            .map(Value::Array);
    }
    if value.starts_with(['{', '[', '|', '>', '&', '*', '!', '"'])
        || value.starts_with('\'') && !value.ends_with('\'')
    {
        return None;
    }
    scalar(value).map(Value::String)
}

fn scan_patterns(value: &str, mut visit: impl FnMut(usize, char, bool, bool)) {
    let (mut quote, mut escaped, mut braces, mut classes) = (None, false, 0usize, 0usize);
    for (index, ch) in value.char_indices() {
        let quoted = quote.is_some() || escaped;
        if escaped {
            escaped = false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
        } else if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() {
            match ch {
                '\'' | '"' => quote = Some(ch),
                '[' => classes += 1,
                ']' => classes = classes.saturating_sub(1),
                '{' if classes == 0 => braces += 1,
                '}' if classes == 0 => braces = braces.saturating_sub(1),
                _ => {}
            }
        }
        visit(index, ch, quoted, braces == 0 && classes == 0);
    }
}

fn without_comment(value: &str) -> &str {
    let mut end = value.len();
    scan_patterns(value, |index, ch, quoted, _| {
        if ch == '#' && !quoted && (index == 0 || value[..index].ends_with(char::is_whitespace)) {
            end = end.min(index);
        }
    });
    value[..end].trim()
}

fn split_patterns(value: &str, preserve_parentheses: bool) -> Vec<&str> {
    split_list(value, preserve_parentheses, false)
}

fn split_list(value: &str, preserve_parentheses: bool, split_space: bool) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut parentheses = 0usize;
    scan_patterns(value, |index, ch, quoted, top_level| {
        if !quoted && top_level {
            match ch {
                '(' if preserve_parentheses => parentheses += 1,
                ')' if preserve_parentheses => parentheses = parentheses.saturating_sub(1),
                ch if parentheses == 0 && (ch == ',' || split_space && ch.is_whitespace()) => {
                    parts.push(&value[start..index]);
                    start = index + ch.len_utf8();
                }
                _ => {}
            }
        }
    });
    parts.push(&value[start..]);
    parts
}

fn scalar(value: &str) -> Option<String> {
    let value = without_comment(value);
    if let Some(quoted) = value
        .strip_prefix('\'')
        .and_then(|part| part.strip_suffix('\''))
    {
        return Some(quoted.replace("''", "'"));
    }
    if value.starts_with('"') {
        return serde_json::from_str(value).ok();
    }
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{structured_list_field, structured_map_field};

    #[test]
    fn structured_hook_maps_read_indented_handlers_and_stop_at_other_fields() {
        let header = concat!(
            "description: Fixture\n",
            "hooks:\n",
            "  PreToolUse:\n",
            "    - matcher: Bash\n",
            "      hooks:\n",
            "        - type: command\n",
            "          command: 'printf \"%s\" \"fixture: text # literal\"'\n",
            "          timeout: 5\n",
            "name: check\n",
        );
        let hooks = structured_map_field(header, "hooks").unwrap();
        assert_eq!(
            hooks["PreToolUse"],
            json!([{"matcher":"Bash","hooks":[{"type":"command",
              "command":"printf \"%s\" \"fixture: text # literal\"","timeout":5}]}])
        );
        assert_eq!(hooks.len(), 1);
        assert!(structured_map_field("hooks:\nStop: []\n", "hooks").is_none());
    }

    #[test]
    fn structured_flow_mappings_support_nested_hook_handlers() {
        let header = concat!(
            "hooks: {PreToolUse: [{matcher: Write, hooks: [",
            "{type: command, command: /bin/sh, args: ['-c', 'printf ''a,b:#c'''], ",
            "\"once\":false, timeout: 3, ignored:},],}],} # fixture\n",
            "name: fixture\n",
        );
        let hooks = structured_map_field(header, "hooks").unwrap();
        assert_eq!(
            hooks["PreToolUse"],
            json!([{"matcher":"Write","hooks":[{
                "type":"command","command":"/bin/sh","args":["-c","printf 'a,b:#c'"],
                "once":false,"timeout":3,"ignored":null
            }]}])
        );
    }

    #[test]
    fn structured_flow_sequences_accept_named_server_objects() {
        let header = "mcpServers: [billing, reports: {type: stdio, command: reports, args:[--out, http://fixture.test/a]}]";
        assert_eq!(
            structured_list_field(header, "mcpServers").unwrap(),
            [
                json!("billing"),
                json!({"reports":{"type":"stdio","command":"reports","args":["--out","http://fixture.test/a"]}})
            ]
        );
    }

    #[test]
    fn structured_flow_mappings_reject_duplicate_and_empty_entries() {
        for header in [
            "hooks: {name: one, 'name': two}",
            "hooks: {,}",
            "hooks: {name: one,, timeout: 3}",
            "hooks: {PreToolUse: [{type: command, command: 'unclosed}]}",
        ] {
            assert!(
                structured_map_field(header, "hooks").is_none(),
                "{header:?}"
            );
        }
    }

    #[test]
    fn structured_literal_scalars_preserve_the_script_and_apply_chomping() {
        let header = concat!(
            "hooks:\r\n",
            "  script: |- # strip the final line break\r\n",
            "    printf '%s' '# value'\r\n",
            "\r\n",
            "    # this comment belongs to the script\r\n",
            "      echo second  \r\n",
            "\r\n",
            "   # this comment belongs to YAML\r\n",
            "  clip: |\r\n",
            "    echo clip\r\n",
            "\r\n",
            "  keep: |+2\r\n",
            "      echo keep\r\n",
            "\r\n",
            "  timeout: 5\r\n",
            "name: fixture\r\n",
        );
        let hooks = structured_map_field(header, "hooks").unwrap();
        assert_eq!(
            hooks["script"],
            "printf '%s' '# value'\n\n# this comment belongs to the script\n  echo second  "
        );
        assert_eq!(hooks["clip"], "echo clip\n");
        assert_eq!(hooks["keep"], "  echo keep\n\n");
        assert_eq!(hooks["timeout"], 5);
        assert_eq!(hooks.len(), 4);
    }

    #[test]
    fn structured_folded_scalars_keep_paragraphs_and_indented_lines() {
        let header = concat!(
            "entries:\n",
            "- >-\n",
            "  one\n",
            "  two\n",
            "\n",
            "  three\n",
            "    indented\n",
            "\n",
            "  four\n",
            "- |2-\n",
            "   extra indent\n",
            "- next\n",
        );
        assert_eq!(
            structured_list_field(header, "entries").unwrap(),
            [
                json!("one two\nthree\n  indented\n\nfour"),
                json!(" extra indent"),
                json!("next")
            ]
        );
    }

    #[test]
    fn structured_block_scalars_handle_empty_content_eof_and_invalid_indentation() {
        let header =
            "hooks:\n  empty: |\n\n  keep: >+\n    \n   # outside the scalar\n  eof: |\n    end";
        let hooks = structured_map_field(header, "hooks").unwrap();
        assert_eq!(hooks["empty"], "");
        assert_eq!(hooks["keep"], "\n");
        assert_eq!(hooks["eof"], "end");

        for header in [
            "hooks:\n  value: |3\n    too little\n",
            "hooks:\n  value: |\n      first\n    too little\n",
            "hooks:\n  value: |\n      \n    first\n",
            "hooks:\n  value: >2+3\n    invalid indicator\n",
        ] {
            assert!(
                structured_map_field(header, "hooks").is_none(),
                "{header:?}"
            );
        }
    }
}
