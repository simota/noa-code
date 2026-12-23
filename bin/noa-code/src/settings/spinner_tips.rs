use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use noa_code_core::read_path::open_canonical_regular_file;
use serde_json::{Map, Value};

use crate::model_diagnostics::{LogLevel, ModelDiagnostics};
use crate::tui::strip_terminal_escapes;

use super::update_settings_file;

pub(super) const KEY: &str = "spinnerTipsOverride";
const LABEL: &str = "Tip";
const MAX_TIPS: usize = 200;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const HISTORY_FILE: &str = "spinner-tips.json";

type History = BTreeMap<String, [u64; 2]>;

#[derive(Clone)]
struct Tip {
    id: String,
    line: String,
    cooldown: u64,
    priority: i64,
}

impl Tip {
    fn parse(
        value: &Value,
        plain_id: impl FnOnce(u64) -> String,
        workspace: bool,
        label: &str,
    ) -> Option<Self> {
        let (id, text, cooldown, priority) = if let Some(text) = value.as_str() {
            let text = one_line(text, 500)?;
            let mut hash = DefaultHasher::new();
            text.hash(&mut hash);
            (plain_id(hash.finish()), text, 0, 0)
        } else {
            if workspace {
                return None;
            }
            let id = value.get("id")?.as_str()?;
            if !(1..=64).contains(&id.len())
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            {
                return None;
            }
            let text = one_line(value.get("text")?.as_str()?, 500)?;
            let cooldown = value
                .get("cooldownSessions")
                .map_or(Some(0), Value::as_u64)?;
            let priority = value.get("priority").map_or(Some(0), Value::as_i64)?;
            if cooldown > 1000 || !(-10..=10).contains(&priority) {
                return None;
            }
            (format!("custom:{id}"), text, cooldown, priority)
        };
        Some(Self {
            id,
            line: format!("{label}: {text}"),
            cooldown,
            priority,
        })
    }
}

fn one_line(text: &str, max: usize) -> Option<String> {
    let text: String = strip_terminal_escapes(text)
        .chars()
        .filter(|character| !character.is_control() || character.is_whitespace())
        .collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty() && text.chars().count() <= max).then_some(text)
}

pub(super) struct Catalog {
    tips: Vec<Tip>,
    exclude_default: bool,
    dropped: usize,
    file_failed: bool,
}

impl Catalog {
    pub(super) fn load(layers: &[Map<String, Value>], workspace_layers: &Range<usize>) -> Self {
        let configs = layers.iter().enumerate().filter_map(|(index, layer)| {
            Some((
                index,
                workspace_layers.contains(&index),
                layer.get(KEY)?.as_object()?,
            ))
        });
        let personal = || {
            configs
                .clone()
                .rev()
                .filter(|(_, workspace, _)| !*workspace)
        };
        let label = personal()
            .find_map(|(_, _, config)| one_line(config.get("label")?.as_str()?, 40))
            .unwrap_or_else(|| LABEL.to_owned());
        let mut result = Self {
            tips: Vec::new(),
            exclude_default: personal()
                .find_map(|(_, _, config)| config.get("excludeDefault")?.as_bool())
                .unwrap_or(false),
            dropped: 0,
            file_failed: false,
        };
        let mut seen = BTreeSet::new();
        for (layer, workspace, config) in configs.clone() {
            let Some(entries) = config.get("tips").and_then(Value::as_array) else {
                continue;
            };
            for (position, value) in entries.iter().enumerate() {
                if result.tips.len() == MAX_TIPS {
                    return result;
                }
                result.add(
                    Tip::parse(
                        value,
                        |hash| format!("inline:{layer}:{position}:{hash:016x}"),
                        workspace,
                        if workspace { LABEL } else { &label },
                    ),
                    &mut seen,
                );
            }
        }
        if let Some(path) = personal().find_map(|(_, _, config)| config.get("tipsFile")?.as_str()) {
            match read_tips_file(path) {
                Ok(entries) => {
                    for (position, value) in entries.iter().enumerate() {
                        if result.tips.len() == MAX_TIPS {
                            break;
                        }
                        result.add(
                            Tip::parse(
                                value,
                                |hash| format!("file:{position}:{hash:016x}"),
                                false,
                                &label,
                            ),
                            &mut seen,
                        );
                    }
                }
                Err(_) => result.file_failed = true,
            }
        }
        result
    }

    fn add(&mut self, tip: Option<Tip>, seen: &mut BTreeSet<String>) {
        if let Some(tip) = tip {
            if seen.insert(tip.id.clone()) {
                self.tips.push(tip);
            }
        } else {
            self.dropped += 1;
        }
    }

    pub(super) fn log_warnings(&self, diagnostics: Option<&ModelDiagnostics>) {
        if let Some(diagnostics) = diagnostics {
            if self.dropped > 0 {
                diagnostics.log(LogLevel::Debug, "settings", || {
                    format!("Ignored {} invalid spinner tips", self.dropped)
                });
            }
            if self.file_failed {
                diagnostics.log(LogLevel::Debug, "settings", || {
                    "Unable to load spinnerTipsOverride.tipsFile".into()
                });
            }
        }
    }
}

fn read_tips_file(path: &str) -> io::Result<Vec<Value>> {
    let path = if let Some(relative) = path.strip_prefix("~/") {
        std::env::home_dir()
            .ok_or(io::ErrorKind::NotFound)?
            .join(relative)
    } else {
        PathBuf::from(path)
    };
    if !path.is_absolute() {
        return Err(io::Error::other(
            "expected an absolute or home-relative tips file",
        ));
    }
    let file = open_canonical_regular_file(&path.canonicalize()?)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::other("tips file exceeds 256 KiB"));
    }
    match serde_json::from_slice::<Value>(&bytes)? {
        Value::Array(tips) => Ok(tips),
        Value::Object(mut object) => match object.remove("tips") {
            Some(Value::Array(tips)) => Ok(tips),
            _ => Err(io::Error::other("expected a tips array")),
        },
        _ => Err(io::Error::other("expected a tips array")),
    }
}

type Preference = (bool, Option<Arc<RwLock<Option<bool>>>>);

fn preference((fallback, personal): &Preference) -> bool {
    personal
        .as_ref()
        .and_then(|value| *value.read().expect("tip preference"))
        .unwrap_or(*fallback)
}

pub(super) struct Rotation {
    tips: Vec<Tip>,
    enabled: Preference,
    reduced_motion: Preference,
    history: History,
    directory: Option<PathBuf>,
    session: u64,
    sequence: u64,
    slot: Option<u64>,
    current: Option<usize>,
    shown: AtomicBool,
}

impl Rotation {
    pub(super) fn new(
        catalog: &Catalog,
        enabled: Preference,
        reduced_motion: Preference,
        slash_commands: bool,
        directory: Option<PathBuf>,
    ) -> Self {
        let mut tips = catalog.tips.clone();
        if slash_commands && (!catalog.exclude_default || tips.is_empty()) {
            tips.extend(
                [
                    "Use /help to find available commands.",
                    "Use /context to see what fills the context window.",
                    "Use /usage to see session costs and limits.",
                ]
                .into_iter()
                .enumerate()
                .map(|(index, text)| Tip {
                    id: format!("built-in:{index}"),
                    line: format!("{LABEL}: {text}"),
                    cooldown: 0,
                    priority: 0,
                }),
            );
        }
        let (directory, session, history) = directory
            .and_then(|directory| {
                let (session, history) = start_session(&directory).ok()?;
                Some((Some(directory), session, history))
            })
            .unwrap_or((None, 1, BTreeMap::new()));
        Self {
            tips,
            enabled,
            reduced_motion,
            history,
            directory,
            session,
            sequence: 0,
            slot: None,
            current: None,
            shown: AtomicBool::new(false),
        }
    }

    pub(super) fn start_turn(&mut self) {
        self.finish_tip();
        self.slot = None;
    }

    pub(super) fn advance(&mut self, elapsed: Duration) {
        let Some(seconds) = elapsed.as_secs().checked_sub(1) else {
            return;
        };
        if !preference(&self.enabled) {
            return;
        }
        let slot = if preference(&self.reduced_motion) {
            0
        } else {
            seconds / 10
        };
        if self.slot == Some(slot) {
            return;
        }
        self.finish_tip();
        self.current = self
            .tips
            .iter()
            .enumerate()
            .filter_map(|(index, tip)| {
                let last = self.history.get(&tip.id).copied();
                if tip.cooldown != 0
                    && last.is_some_and(|[session, _]| {
                        self.session.saturating_sub(session) < tip.cooldown
                    })
                {
                    return None;
                }
                Some((last, -tip.priority, index))
            })
            .min()
            .map(|(_, _, index)| index);
        self.sequence += 1;
        self.slot = Some(slot);
    }

    fn finish_tip(&mut self) {
        if let Some(index) = self.current.take()
            && *self.shown.get_mut()
        {
            self.history
                .insert(self.tips[index].id.clone(), [self.session, self.sequence]);
            *self.shown.get_mut() = false;
        }
    }

    pub(super) fn visible(&self) -> Option<VisibleTip<'_>> {
        let tip = self.tips.get(self.current?)?;
        preference(&self.enabled).then_some(VisibleTip {
            tip,
            rotation: self,
        })
    }
}

pub(crate) struct VisibleTip<'a> {
    tip: &'a Tip,
    rotation: &'a Rotation,
}

impl VisibleTip<'_> {
    pub(crate) fn text(&self) -> &str {
        &self.tip.line
    }

    pub(crate) fn mark_shown(&self) {
        let rotation = self.rotation;
        if rotation.shown.swap(true, Ordering::Relaxed) {
            return;
        }
        if let Some(directory) = &rotation.directory {
            let _ = update_settings_file(directory, HISTORY_FILE, |object| {
                let mut history = read_history(object);
                let last = history.entry(self.tip.id.clone()).or_default();
                *last = (*last).max([rotation.session, rotation.sequence]);
                let mut recent: Vec<_> = history.into_iter().collect();
                recent.sort_unstable_by_key(|(_, shown)| Reverse(*shown));
                recent.truncate(1000);
                let recent = recent.into_iter().collect::<History>();
                object.insert("shown".into(), serde_json::to_value(recent)?);
                Ok(())
            });
        }
    }
}

fn start_session(directory: &Path) -> io::Result<(u64, History)> {
    update_settings_file(directory, HISTORY_FILE, |object| {
        let session = object
            .get("session")
            .and_then(Value::as_u64)
            .unwrap_or_default()
            .saturating_add(1);
        object.insert("session".into(), Value::from(session));
        Ok((session, read_history(object)))
    })
}

fn read_history(object: &Map<String, Value>) -> History {
    object
        .get("shown")
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tip_rotation_falls_back_to_built_ins_and_honors_reduced_motion() {
        let layer = json!({(KEY): {"tips": [false], "excludeDefault": true}});
        let catalog = Catalog::load(&[layer.as_object().unwrap().clone()], &(0..0));
        let reduced_motion = Arc::new(RwLock::new(Some(true)));
        let mut rotation = Rotation::new(
            &catalog,
            (true, None),
            (false, Some(reduced_motion.clone())),
            true,
            None,
        );
        rotation.advance(Duration::from_millis(900));
        assert!(rotation.visible().is_none());
        rotation.advance(Duration::from_secs(1));
        let first = rotation.visible().unwrap();
        assert!(first.text().contains("/help"));
        first.mark_shown();
        rotation.advance(Duration::from_secs(11));
        assert!(rotation.visible().unwrap().text().contains("/help"));
        *reduced_motion.write().unwrap() = Some(false);
        rotation.advance(Duration::from_secs(11));
        let next = rotation.visible().unwrap();
        assert!(next.text().contains("/context"));
        next.mark_shown();
        rotation.start_turn();
        assert!(rotation.visible().is_none());
        rotation.advance(Duration::from_secs(1));
        assert!(rotation.visible().unwrap().text().contains("/usage"));
    }

    #[test]
    fn tip_layers_merge_strings_and_apply_trusted_fields_independently() {
        let temp = noa_code_tools::tempdir().unwrap();
        let path = temp.path().join("tips.json");
        std::fs::write(
            &path,
            r#"["A file tip",{"id":"same","text":"Ignored duplicate"}]"#,
        )
        .unwrap();
        let layers = [
            json!({(KEY): {
                "tipsFile": path,
                "label": "Personal",
                "excludeDefault": true,
                "tips": [{"id":"same","text":"\x1b[31mFirst\x1b[0m\n\t tip"}]
            }}),
            json!({(KEY): {
                "tipsFile": "/ignored",
                "label": "Workspace",
                "excludeDefault": false,
                "tips": ["Workspace tip", {"id":"object","text":"Ignored object"}]
            }}),
            json!({(KEY): {"label":"Admin","tips":["Launch tip"]}}),
        ];
        let layers = layers.map(|layer| layer.as_object().unwrap().clone());
        let catalog = Catalog::load(&layers, &(1..2));
        assert!(catalog.exclude_default);
        assert!(!catalog.file_failed);
        assert_eq!(catalog.dropped, 1);
        assert_eq!(
            catalog
                .tips
                .iter()
                .map(|tip| tip.line.as_str())
                .collect::<Vec<_>>(),
            [
                "Admin: First tip",
                "Tip: Workspace tip",
                "Admin: Launch tip",
                "Admin: A file tip"
            ]
        );
    }

    #[test]
    fn tip_files_and_entries_observe_documented_limits() {
        let temp = noa_code_tools::tempdir().unwrap();
        let path = temp.path().join("tips.json");
        std::fs::write(&path, vec![b' '; MAX_FILE_BYTES as usize + 1]).unwrap();
        let layer = json!({(KEY): {
            "tipsFile": path,
            "tips": [
                {"id":"bad id","text":"Invalid"},
                {"id":"high","text":"Invalid","priority": 11},
                {"id":"cooldown","text":"Invalid","cooldownSessions": 1001},
                {"id":"long","text":"界".repeat(501)},
                "\x1b]0;window\x07  \u{9b}31mSafe\r\ntext\u{9b}0m"
            ]
        }});
        let catalog = Catalog::load(&[layer.as_object().unwrap().clone()], &(0..0));
        assert!(catalog.file_failed);
        assert_eq!(catalog.dropped, 4);
        assert_eq!(catalog.tips.len(), 1);
        assert_eq!(catalog.tips[0].line, "Tip: Safe text");

        let layer = json!({(KEY): {"tips": vec!["Short"; MAX_TIPS + 1]}});
        let catalog = Catalog::load(&[layer.as_object().unwrap().clone()], &(0..0));
        assert_eq!(catalog.tips.len(), MAX_TIPS);
    }
}
