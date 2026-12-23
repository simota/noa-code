use std::path::{Path, PathBuf};
use std::time::Duration;

use noa_code_tools::PermissionRules;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{ACTIVE, Palette, read_theme_document, resolve_theme_path};
use crate::settings::FileStamp;

pub(super) struct ThemeWatch {
    selected: watch::Sender<Option<String>>,
    task: JoinHandle<()>,
}

impl ThemeWatch {
    pub(super) fn start(root: PathBuf, rules: PermissionRules) -> Self {
        let (selected, mut requests) = watch::channel(None::<String>);
        let task = tokio::spawn(async move {
            loop {
                let filename = requests.borrow_and_update().clone();
                if let Some(filename) = filename {
                    let mut poll = tokio::time::interval(Duration::from_millis(100));
                    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    let mut previous = None;
                    loop {
                        tokio::select! {
                            changed = requests.changed() => {
                                if changed.is_err() {
                                    return;
                                }
                                break;
                            }
                            _ = poll.tick() => {
                                let Some(palette) = read_change(&root, &filename, &rules, &mut previous) else {
                                    continue;
                                };
                                let mut active = ACTIVE.write().expect("terminal theme");
                                if matches!(requests.has_changed(), Ok(false)) {
                                    active.set_palette(palette);
                                }
                            }
                        }
                    }
                } else if requests.changed().await.is_err() {
                    return;
                }
            }
        });
        Self { selected, task }
    }

    pub(super) fn select(&self, key: &str) -> bool {
        let filename = personal_filename(key);
        let watching = filename.is_some();
        self.selected.send_replace(filename);
        watching
    }
}

impl Drop for ThemeWatch {
    fn drop(&mut self) {
        let mut active = ACTIVE.write().expect("terminal theme");
        self.task.abort();
        self.selected.send_replace(None);
        active.watching = false;
    }
}

fn personal_filename(key: &str) -> Option<String> {
    let slug = key.strip_prefix("custom:")?;
    if slug.is_empty() || slug.contains(':') || slug.chars().any(char::is_control) {
        return None;
    }
    let filename = format!("{slug}.json");
    (Path::new(&filename).file_name()?.to_str()? == filename).then_some(filename)
}

#[derive(PartialEq, Eq)]
struct ThemeFile {
    path: PathBuf,
    stamp: FileStamp,
}

fn read_change(
    config: &Path,
    filename: &str,
    rules: &PermissionRules,
    previous: &mut Option<Option<ThemeFile>>,
) -> Option<Palette> {
    let root = config.canonicalize().ok();
    let current = root.as_deref().and_then(|root| {
        let themes = resolve_theme_path(&root.join("themes"), root, rules)?;
        resolve_theme_path(&themes.join(filename), root, rules)
    });
    let current = match current {
        Some(path) => FileStamp::at(&path)
            .ok()?
            .map(|stamp| ThemeFile { path, stamp }),
        None => None,
    };
    if previous.as_ref() == Some(&current) {
        return None;
    }
    let palette = match &current {
        Some(file) => read_theme_document(&file.path, root.as_deref()?)
            .map(|document| Palette::custom(&document)),
        None => Some(Palette::DARK),
    };
    *previous = Some(current);
    palette
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::style::Color;
    use std::fs;

    #[test]
    fn watched_theme_keeps_its_palette_through_invalid_writes_and_recovers() {
        let directory = noa_code_tools::tempdir_in(std::env::temp_dir()).unwrap();
        let root = directory.path();
        let rules = PermissionRules::default();
        let mut previous = None;
        let mut changed = || read_change(root, "night.json", &rules, &mut previous);
        assert!(changed() == Some(Palette::DARK));
        let themes = root.join("themes");
        fs::create_dir(&themes).unwrap();
        let file = themes.join("night.json");
        fs::write(&file, r##"{"overrides":{"claude":"#345"}}"##).unwrap();
        assert_eq!(
            changed().unwrap().brand,
            Color::Rgb {
                r: 51,
                g: 68,
                b: 85
            }
        );
        assert!(changed().is_none());
        fs::write(&file, b"{\"overrides\":").unwrap();
        assert!(changed().is_none());
        let replacement = themes.join("staged");
        fs::write(&replacement, r##"{"overrides":{"claude":"#678"}}"##).unwrap();
        fs::rename(replacement, &file).unwrap();
        assert_eq!(
            changed().unwrap().brand,
            Color::Rgb {
                r: 102,
                g: 119,
                b: 136
            }
        );
        fs::remove_file(file).unwrap();
        assert!(changed() == Some(Palette::DARK));
    }

    #[test]
    fn theme_watch_only_selects_personal_theme_filenames() {
        assert_eq!(personal_filename("custom:夏"), Some("夏.json".into()));
        for key in [
            "dark",
            "custom:colors:pine",
            "custom:",
            "custom:../outside",
            "custom:/outside",
        ] {
            assert_eq!(personal_filename(key), None, "{key}");
        }
    }
}
