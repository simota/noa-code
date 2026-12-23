use std::fs;
use std::path::Path;

pub(crate) fn path_completions(draft: &str, cwd: &Path) -> Vec<String> {
    let Some(input) = draft.strip_prefix('!') else {
        return Vec::new();
    };
    let Some((before, word)) = literal_path_word(input) else {
        return Vec::new();
    };
    let Some((directory, prefix)) = word.rsplit_once('/') else {
        return Vec::new();
    };
    let parent = &word[..directory.len() + 1];
    let home_relative = input[before.len()..].starts_with("~/");
    let directory = if home_relative {
        let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) else {
            return Vec::new();
        };
        std::path::PathBuf::from(home).join(parent[2..].trim_start_matches('/'))
    } else {
        cwd.join(parent)
    };
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.starts_with(prefix)
                && (!name.starts_with('.') || prefix.starts_with('.'))
                && !name.chars().any(char::is_control))
            .then(|| (name, entry.path().is_dir()))
        })
        .collect::<Vec<_>>();
    names.sort_unstable();
    names
        .into_iter()
        .take(8)
        .map(|(name, directory)| {
            let mut candidate = format!("!{before}");
            if home_relative {
                candidate.push_str("~/");
            }
            let parent = if home_relative { &parent[2..] } else { parent };
            for ch in parent.chars().chain(name.chars()) {
                if !ch.is_alphanumeric() && !matches!(ch, '.' | '/' | '_' | '-' | '+') {
                    candidate.push('\\');
                }
                candidate.push(ch);
            }
            if directory {
                candidate.push('/');
            }
            candidate
        })
        .collect()
}

fn literal_path_word(input: &str) -> Option<(&str, String)> {
    let mut chars = input.char_indices().peekable();
    let mut quote = None;
    let mut start = 0;
    let mut word = String::new();
    let mut dynamic = false;
    while let Some((index, ch)) = chars.next() {
        match (quote, ch) {
            (Some(open), close) if open == close => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (Some('\''), _) => word.push(ch),
            (_, '\\') => {
                let &(_, next) = chars.peek()?;
                if quote.is_none() || matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                    chars.next();
                    if next != '\n' {
                        word.push(next);
                    }
                } else {
                    word.push(ch);
                }
            }
            (None, '#') if index == start => {
                let (newline, _) = chars.find(|&(_, ch)| ch == '\n')?;
                start = newline + 1;
            }
            (_, '`') => return None,
            (_, '$')
                if chars
                    .peek()
                    .is_some_and(|&(_, next)| matches!(next, '(' | '\'')) =>
            {
                return None;
            }
            (_, '$') | (None, '*' | '?' | '[' | '{') => {
                dynamic = true;
                word.push(ch);
            }
            (None, ch)
                if ch.is_ascii_whitespace()
                    || matches!(ch, ';' | '|' | '&' | '(' | ')' | '<' | '>') =>
            {
                start = index + 1;
                word.clear();
                dynamic = false;
            }
            (_, ch) => word.push(ch),
        }
    }
    if dynamic
        || word.chars().any(char::is_control)
        || input[start..].starts_with('~') && !input[start..].starts_with("~/")
    {
        return None;
    }
    Some((&input[..start], word))
}
