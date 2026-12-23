use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use serde_json::{Map, Value};

use super::{Action, Choice, Palette, Theme, ThemeFile, Themes, Token, choose_theme, parse_color};
use crate::{settings, tui};

impl Themes<'_> {
    pub(super) fn edit_theme(
        &self,
        source: Option<&Theme>,
        base: &str,
        rich: bool,
    ) -> io::Result<Option<String>> {
        let root = self
            .personal
            .expect("theme editor requires personal settings");
        let source_file = source.and_then(|theme| theme.file.as_deref());
        let original = source
            .filter(|theme| theme.plugin.is_none())
            .and(source_file);
        let mut document = source_file.map_or_else(Map::new, |file| file.contents.clone());
        if source_file.is_none() {
            document.insert("base".into(), Value::String(base.to_owned()));
        }
        let title = match source {
            Some(theme) if original.is_some() => format!("Edit {}", theme.name),
            Some(theme) => format!("Copy {} to personal themes", theme.name),
            None => "New custom theme".into(),
        };
        let mut name = source.map(|theme| theme.name.clone()).unwrap_or_default();
        if original.is_none() {
            let Some(chosen) = read_name(&title, &name)? else {
                return Ok(None);
            };
            name = chosen;
            document.insert("name".into(), Value::String(name.clone()));
        }
        let mut selected = 0;
        let mut notice = None;
        loop {
            let palette = Palette::custom(&document);
            let mut fields = palette;
            let tokens: Vec<_> = fields
                .tokens()
                .map(|(token, _)| token)
                .into_iter()
                .chain(Token::NAMES)
                .collect();
            let mut choices = vec![Choice::action(&format!("Name · {name}"), palette)];
            for &token in &tokens {
                let value = document
                    .get("overrides")
                    .and_then(|overrides| overrides.get(token))
                    .and_then(Value::as_str)
                    .filter(|value| parse_color(value).is_some())
                    .unwrap_or("base");
                choices.push(Choice::action(&format!("{token} · {value}"), palette));
            }
            choices.push(Choice::action("Save theme", palette));
            let heading = notice.as_deref().unwrap_or(title.as_str());
            let Some(action) = choose_theme(heading, &choices, selected, rich)? else {
                return Ok(None);
            };
            notice = None;
            let Action::Select(index) = action else {
                unreachable!("editor menu only selects fields");
            };
            selected = index;
            if index == 0 {
                if let Some(chosen) = read_name("Theme name", &name)? {
                    name = chosen;
                    document.insert("name".into(), Value::String(name.clone()));
                }
            } else if let Some(token) = tokens.get(index - 1) {
                if let Some(value) = read_color(token)? {
                    set_override(&mut document, token, value);
                }
            } else {
                match self.save_theme(root, &name, &document, original) {
                    Ok(key) => {
                        let report = self.apply_choice(&Theme {
                            key,
                            name,
                            plugin: None,
                            palette,
                            file: None,
                        });
                        return Ok(Some(format!("Saved custom theme. {report}")));
                    }
                    Err(error) => {
                        notice = Some(format!(
                            "{title}\nCannot save custom theme: {}",
                            tui::safe_text(&error.to_string())
                        ));
                    }
                }
            }
        }
    }

    fn save_theme(
        &self,
        root: &Path,
        name: &str,
        document: &Map<String, Value>,
        original: Option<&ThemeFile>,
    ) -> io::Result<String> {
        let filename = original.map_or_else(
            || theme_slug(name).map(|slug| format!("{slug}.json")),
            |file| Ok(file.filename.clone()),
        )?;
        DirBuilder::new().recursive(true).mode(0o700).create(root)?;
        let dir = root.canonicalize()?.join("themes");
        let path = dir.join(&filename);
        if !self.rules.permits_context_file(&dir) || !self.rules.permits_context_file(&path) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Theme file is excluded by the active file rules.",
            ));
        }
        if let Some(original) = original {
            settings::update_project_object(&dir, &filename, |current| {
                if *current != original.contents || !path.symlink_metadata()?.is_file() {
                    return Err(io::Error::other(
                        "Theme changed on disk. Reopen it to edit the current version.",
                    ));
                }
                current.clone_from(document);
                Ok(())
            })?;
        } else {
            DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
            if dir.canonicalize()? != dir {
                return Err(io::Error::other(
                    "The themes directory must not be a symlink.",
                ));
            }
            let stage = noa_code_tools::tempdir_in(&dir)?;
            let staged = stage.path().join("theme");
            settings::replace_object(&staged, document)?;
            fs::hard_link(&staged, &path).map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    io::Error::new(
                        error.kind(),
                        "A theme with this filename already exists. Choose a different name.",
                    )
                } else {
                    error
                }
            })?;
            fs::File::open(dir)?.sync_all()?;
        }
        let slug = filename
            .strip_suffix(".json")
            .expect("theme filename has a JSON extension");
        Ok(format!("custom:{slug}"))
    }
}

fn read_name(title: &str, default: &str) -> io::Result<Option<String>> {
    eprintln!("{}", tui::safe_text(title));
    let prompt = if default.is_empty() {
        "Theme name: ".into()
    } else {
        format!("Theme name [{}]: ", tui::safe_text(default))
    };
    loop {
        let Some(reply) = tui::read_dialog_line(&prompt)? else {
            return Ok(None);
        };
        let reply = reply.trim();
        let name = if reply.is_empty() { default } else { reply };
        match theme_slug(name) {
            Ok(_) => return Ok(Some(name.to_owned())),
            Err(error) => eprintln!("{error}"),
        }
    }
}

fn theme_slug(name: &str) -> io::Result<String> {
    let slug = name
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase();
    if slug.is_empty() || name.len() > 120 || slug.len() > 120 || name.chars().any(char::is_control)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Enter a theme name with letters or numbers, at most 120 bytes.",
        ));
    }
    Ok(slug)
}

fn read_color(token: &str) -> io::Result<Option<Option<String>>> {
    let prompt = format!("Color for {token} (#hex, rgb, ansi256, ansi:name, or default): ");
    loop {
        let Some(reply) = tui::read_dialog_line(&prompt)? else {
            return Ok(None);
        };
        let value = reply.trim();
        if value.is_empty() {
            return Ok(None);
        }
        if value.eq_ignore_ascii_case("default") {
            return Ok(Some(None));
        }
        if parse_color(value).is_some() {
            return Ok(Some(Some(value.into())));
        }
        eprintln!("Enter a valid color such as #36a, rgb(32,100,200), ansi256(81), or ansi:cyan.");
    }
}

fn set_override(document: &mut Map<String, Value>, token: &str, value: Option<String>) {
    if let Some(value) = value {
        let overrides = document
            .entry("overrides")
            .or_insert_with(|| Value::Object(Map::new()));
        if !overrides.is_object() {
            *overrides = Value::Object(Map::new());
        }
        overrides[token] = Value::String(value);
    } else if let Some(overrides) = document.get_mut("overrides").and_then(Value::as_object_mut) {
        overrides.remove(token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::theme::State;
    use noa_code_tools::PermissionRules;
    use serde_json::json;
    use std::sync::RwLock;

    #[test]
    fn theme_editor_keeps_existing_files_on_name_collision_and_concurrent_edit() {
        let root = noa_code_tools::tempdir_in(std::env::temp_dir()).unwrap();
        let rules = PermissionRules::default();
        let themes = Themes {
            personal: Some(root.path()),
            rules: &rules,
            fixed: false,
            state: RwLock::new(State {
                selected: "dark".into(),
                plugins: Vec::new(),
            }),
            watch: None,
        };
        let first = json!({"name":"My Theme","overrides":{"claude":"#000"}});
        let first = first.as_object().unwrap();
        let next = json!({"name":"My Theme","overrides":{"claude":"#fff"}});
        let next = next.as_object().unwrap();
        assert_eq!(
            themes
                .save_theme(root.path(), "My Theme", first, None)
                .unwrap(),
            "custom:my-theme"
        );
        let path = root.path().join("themes/my-theme.json");
        let original_bytes = fs::read(&path).unwrap();
        assert_eq!(
            themes
                .save_theme(root.path(), "My Theme", next, None)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&path).unwrap(), original_bytes);
        let stale = ThemeFile {
            filename: "my-theme.json".into(),
            contents: first.clone(),
        };
        fs::write(&path, b"{}\n").unwrap();
        assert!(
            themes
                .save_theme(root.path(), "My Theme", next, Some(&stale))
                .unwrap_err()
                .to_string()
                .contains("changed on disk")
        );
        assert_eq!(fs::read(path).unwrap(), b"{}\n");
    }
}
