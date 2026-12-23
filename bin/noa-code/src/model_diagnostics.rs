use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::print_output::Format;

static WARNED_MODELS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static WARNED_CONTEXT_LIMITS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static WARNED_ASSUMED_WINDOWS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static LOGGED_ASSUMED_WINDOWS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
const CONTEXT_WINDOW_DOCS: &str = "https://code.claude.com/docs/en/model-config#correct-the-window-for-a-gateway-or-custom-model-id";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LogLevel {
    #[default]
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    fn parse(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "info" => Self::Info,
            "warn" => Self::Warn,
            "error" => Self::Error,
            _ => Self::Debug,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelDiagnostics {
    query_source: String,
    print: Option<Format>,
    interactive: bool,
    debug_file: Option<PathBuf>,
    debug_enabled: Arc<OnceLock<()>>,
    debug_filter: Option<String>,
    minimum_level: LogLevel,
}

impl ModelDiagnostics {
    pub(crate) fn for_run(
        (print, interactive): (Option<Format>, bool),
        debug: Option<&str>,
        debug_file: Option<PathBuf>,
        config: Option<&Path>,
        session_id: Option<&str>,
    ) -> Option<Self> {
        let enabled = debug.is_some() || debug_file.is_some();
        let debug_file = debug_file.or_else(|| {
            let config = config?;
            let id = match session_id {
                Some(id) => crate::managed_sessions::parse_session_id(id).ok()?,
                None => crate::managed_sessions::random_session_id().ok()?,
            };
            Some(config.join("debug").join(format!("{id}.txt")))
        });
        (print.is_some() || interactive || debug_file.is_some()).then(|| Self {
            query_source: if print.is_some() {
                "sdk"
            } else {
                "repl_main_thread"
            }
            .into(),
            print,
            interactive,
            debug_file,
            debug_enabled: Arc::new(if enabled {
                OnceLock::from(())
            } else {
                OnceLock::new()
            }),
            debug_filter: debug.map(str::to_owned),
            minimum_level: LogLevel::Debug,
        })
    }

    pub(crate) fn with_debug_environment(mut self) -> Self {
        if self.debug_enabled.get().is_none()
            && let Some(path) =
                std::env::var_os("CLAUDE_CODE_DEBUG_LOGS_DIR").filter(|path| !path.is_empty())
        {
            self.debug_file = Some(path.into());
        }
        self.debug_file = self
            .debug_file
            .map(|path| std::path::absolute(&path).unwrap_or(path));
        if let Ok(level) = std::env::var("CLAUDE_CODE_DEBUG_LOG_LEVEL") {
            self.minimum_level = LogLevel::parse(&level);
        }
        self
    }

    pub(crate) fn enable_debug(&self) -> io::Result<&Path> {
        let path = self
            .debug_file
            .as_deref()
            .ok_or_else(|| io::Error::other("No debug log destination is available"))?;
        open_log(path)?;
        if self.debug_enabled.set(()).is_ok() {
            self.log(LogLevel::Debug, "startup", || {
                "Debug logging enabled for this session".into()
            });
        }
        Ok(path)
    }

    fn active_debug_file(&self) -> Option<&Path> {
        self.debug_enabled.get()?;
        self.debug_file.as_deref()
    }

    pub(crate) fn logs(&self, level: LogLevel, category: &str) -> bool {
        self.active_debug_file().is_some()
            && level >= self.minimum_level
            && self.debug_allows(Some(category))
    }

    pub(crate) fn log(&self, level: LogLevel, category: &str, message: impl FnOnce() -> String) {
        if let Some(path) = self.active_debug_file()
            && self.logs(level, category)
        {
            let _ = append_log(path, level, &format!("[{category}] {}", message()));
        }
    }

    pub(crate) fn for_agent(&self, agent: &str) -> Self {
        Self {
            query_source: format!("agent:{agent}"),
            interactive: false,
            ..self.clone()
        }
    }

    pub(crate) fn encode(&self) -> Value {
        json!({
            "query_source": self.query_source,
            "print": match self.print {
                Some(Format::Text) => Some("text"),
                Some(Format::Json) => Some("json"),
                Some(Format::StreamJson) => Some("stream-json"),
                None => None,
            },
            "interactive": self.interactive,
            "debug_file": self.active_debug_file().map(|path| path.as_os_str().as_bytes()),
            "debug_filter": self.debug_filter,
            "debug_minimum_level": self.minimum_level.label(),
        })
    }

    pub(crate) fn decode(value: &Value) -> io::Result<Option<Self>> {
        if value.is_null() {
            return Ok(None);
        }
        let query_source = value["query_source"]
            .as_str()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid model query source")
            })?
            .to_owned();
        let debug_file = serde_json::from_value::<Option<Vec<u8>>>(value["debug_file"].clone())?
            .map(|bytes| PathBuf::from(OsString::from_vec(bytes)));
        let print = match value["print"].as_str() {
            Some("text") => Some(Format::Text),
            Some("json") => Some(Format::Json),
            Some("stream-json") => Some(Format::StreamJson),
            None if value.get("print").is_none() => debug_file.is_none().then_some(Format::Text),
            None if value["print"].is_null() => None,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid diagnostic print format",
                ));
            }
        };
        let interactive =
            serde_json::from_value::<Option<bool>>(value["interactive"].clone())?.unwrap_or(false);
        let debug_filter = serde_json::from_value::<Option<String>>(value["debug_filter"].clone())?;
        let enabled = debug_file.is_some();
        Ok(Some(Self {
            query_source,
            print,
            interactive,
            debug_file,
            debug_enabled: Arc::new(if enabled {
                OnceLock::from(())
            } else {
                OnceLock::new()
            }),
            debug_filter,
            minimum_level: value["debug_minimum_level"]
                .as_str()
                .map(LogLevel::parse)
                .unwrap_or_default(),
        }))
    }

    pub(crate) fn unrecognized_model(&self, model: &str) {
        self.warn_once(
            &WARNED_MODELS,
            model,
            self.print.is_some(),
            None,
            true,
            || {
                let fields = json!({"model": model, "query_source": self.query_source});
                format!("[claude-code:unrecognized_model] {fields}")
            },
        );
    }

    pub(crate) fn assumed_context_window(
        &self,
        model: &str,
        window: u32,
        suggestion: Option<&str>,
    ) {
        let extended = window == 1_000_000;
        let size = assumed_window_label(window);
        let label = model_diagnostic_label(model);
        self.warn_once(
            &LOGGED_ASSUMED_WINDOWS,
            model,
            false,
            Some("autocompact"),
            self.print.is_none(),
            || {
                let adjust = if extended {
                    "if the model accepts less, set CLAUDE_CODE_MAX_CONTEXT_TOKENS to its real window, or set a smaller auto-compact window with /autocompact"
                } else {
                    "if the model accepts more, set CLAUDE_CODE_MAX_CONTEXT_TOKENS to its real window"
                };
                format!(
                    "\"{label}\" isn't described by this version's model catalog; update Claude Code, or map it with behavesAs on a modelPicker row (or modelOverrides, if it is a provider id of a model this version knows). Until then auto-compact keeps this session within {size} tokens (the context window it assumes); {adjust}; CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT=1 restores the previous wait-for-the-API behavior."
                )
            },
        );
        if self.interactive {
            self.warn_once(&WARNED_ASSUMED_WINDOWS, model, true, None, true, || {
                if let Some(suggestion) = suggestion {
                    format!("Warning  Model \"{label}\" isn't recognized · did you mean \"{suggestion}\"?")
                } else {
                    format!("Warning  Model \"{label}\" isn't recognized · context assumed to be {size} tokens. See {CONTEXT_WINDOW_DOCS} to set the window.")
                }
            });
        } else if self.print.is_some() {
            self.warn_once(
                &WARNED_ASSUMED_WINDOWS,
                model,
                self.print == Some(Format::Text),
                None,
                false,
                || {
                    if let Some(suggestion) = suggestion {
                        format!("Claude Code doesn't recognize the model \"{label}\". Did you mean \"{suggestion}\"?")
                    } else {
                        assumed_window_summary(&label, size)
                    }
                },
            );
        }
    }

    pub(crate) fn selected_assumed_context_window(
        &self,
        model: &str,
        window: u32,
    ) -> Option<String> {
        self.print.map(|_| {
            assumed_window_summary(&model_diagnostic_label(model), assumed_window_label(window))
        })
    }

    pub(crate) fn unenforced_200k_limit(&self, model: &str, unknown: bool) {
        if self.print.is_none()
            && self
                .debug_filter
                .as_deref()
                .is_some_and(|filter| !filter.is_empty())
        {
            return;
        }
        self.warn_once(
            &WARNED_CONTEXT_LIMITS,
            model,
            self.print == Some(Format::Text),
            self.print.map(|_| "autocompact"),
            true,
            || {
                let model = crate::tui::safe_text(model);
                let mut warning = format!(
                    "CLAUDE_CODE_DISABLE_1M_CONTEXT is set, but the 200K limit isn't enforced for {model}, so this session can grow past it. To enforce it, set CLAUDE_CODE_AUTO_COMPACT_WINDOW=200000 (or the autoCompactWindow setting)"
                );
                if unknown {
                    warning.push_str(&format!(" or update to a Claude Code version that recognizes {model}"));
                }
                warning.push('.');
                warning
            },
        );
    }

    fn warn_once(
        &self,
        reported: &Mutex<BTreeSet<String>>,
        model: &str,
        stderr: bool,
        category: Option<&str>,
        filter_debug: bool,
        message: impl FnOnce() -> String,
    ) {
        let debug_file = self.active_debug_file().filter(|_| {
            LogLevel::Warn >= self.minimum_level && (!filter_debug || self.debug_allows(category))
        });
        if !stderr && debug_file.is_none() {
            return;
        }
        let mut warned = reported.lock().expect("reported model diagnostics");
        if warned.contains(model) {
            return;
        }
        let line = message();
        let result = if stderr {
            writeln!(io::stderr().lock(), "{line}")
        } else {
            let line = match category {
                Some(category) => format!("[{category}] {line}"),
                None => line,
            };
            append_log(
                debug_file.expect("configured diagnostic file"),
                LogLevel::Warn,
                &line,
            )
        };
        if result.is_ok() {
            warned.insert(model.to_owned());
        }
    }

    fn debug_allows(&self, category: Option<&str>) -> bool {
        let Some(filter) = &self.debug_filter else {
            return true;
        };
        let mut categories = filter
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let included = !categories.clone().any(|name| !name.starts_with('!'))
            || categories.clone().any(|name| Some(name) == category);
        included
            && !categories.any(|name| {
                name.strip_prefix('!')
                    .is_some_and(|excluded| Some(excluded) == category)
            })
    }
}

fn assumed_window_label(window: u32) -> &'static str {
    if window == 1_000_000 { "1m" } else { "200k" }
}

pub(crate) fn model_diagnostic_label(model: &str) -> String {
    let mut label: String = model
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || "-_.:/@[]".contains(*ch))
        .take(129)
        .collect();
    if label.len() > 128 {
        label.truncate(128);
        label.push('…');
    }
    label
}

fn assumed_window_summary(label: &str, size: &str) -> String {
    format!(
        "Claude Code doesn't recognize the model \"{label}\", so it assumes a context window of {size} tokens. Update Claude Code, or see {CONTEXT_WINDOW_DOCS} to set the window."
    )
}

fn open_log(path: &Path) -> io::Result<fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

fn append_log(path: &Path, level: LogLevel, message: &str) -> io::Result<()> {
    let mut file = open_log(path)?;
    let timestamp = crate::wall_clock::utc_timestamp(SystemTime::now()).unwrap_or_default();
    file.write_all(format!("{timestamp} [{}] {message}\n", level.label()).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_diagnostics_are_deduplicated_across_request_sources_and_logged_as_json() {
        let directory = noa_code_tools::tempdir().unwrap();
        let id = "e67dc7ad-f157-41b9-a0ef-b97f30000001";
        let path = directory.path().join("debug").join(format!("{id}.txt"));
        assert!(
            !ModelDiagnostics::for_run(
                (None, false),
                Some("hooks"),
                None,
                Some(directory.path()),
                Some(id),
            )
            .unwrap()
            .debug_allows(None)
        );
        let diagnostics = ModelDiagnostics::for_run(
            (None, false),
            Some("!api,!hooks"),
            None,
            Some(directory.path()),
            Some(id),
        )
        .unwrap();
        let agent = diagnostics.for_agent("reviewer");
        assert!(!path.exists());
        agent.unrecognized_model("diagnostic-test/first");
        diagnostics.unrecognized_model("diagnostic-test/first");
        diagnostics.unrecognized_model("diagnostic-test/second\n[1m]");
        let log = fs::read_to_string(path).unwrap();
        let messages: Vec<serde_json::Value> = log
            .lines()
            .map(|line| {
                let (_, fields) = line
                    .split_once(" [WARN] [claude-code:unrecognized_model] ")
                    .unwrap();
                serde_json::from_str(fields).unwrap()
            })
            .collect();
        assert_eq!(
            messages,
            [
                json!({"model":"diagnostic-test/first","query_source":"agent:reviewer"}),
                json!({"model":"diagnostic-test/second\n[1m]","query_source":"repl_main_thread"}),
            ]
        );
    }

    #[test]
    fn interactive_context_warning_uses_the_unfiltered_debug_log() {
        let directory = noa_code_tools::tempdir().unwrap();
        let path = directory.path().join("warning.log");
        let model = "diagnostic-test/context-limit";
        for filter in ["autocompact", "!hooks"] {
            let diagnostics = ModelDiagnostics::for_run(
                (None, false),
                Some(filter),
                Some(path.clone()),
                None,
                None,
            )
            .unwrap();
            diagnostics.unenforced_200k_limit(model, true);
            assert!(!path.exists());
        }
        let diagnostics =
            ModelDiagnostics::for_run((None, false), Some(""), Some(path.clone()), None, None)
                .unwrap();
        diagnostics.unenforced_200k_limit(model, true);
        let log = fs::read_to_string(path).unwrap();
        assert!(
            log.contains(" [WARN] CLAUDE_CODE_DISABLE_1M_CONTEXT"),
            "{log}"
        );
        assert!(!log.contains("[autocompact]"), "{log}");
    }
}
