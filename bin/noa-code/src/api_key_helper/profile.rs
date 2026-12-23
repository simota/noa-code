use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::{ApiKeyHelper, federation};

pub(crate) enum Profile {
    Federation(Box<federation::Configuration>),
    Console {
        directory: PathBuf,
        name: Option<String>,
        explicit: bool,
    },
}

impl Profile {
    pub(crate) fn read() -> Result<Option<Self>, String> {
        Self::load(|key| std::env::var_os(key), std::env::home_dir)
    }

    pub(super) fn load(
        env: impl Fn(&str) -> Option<OsString>,
        home: impl FnOnce() -> Option<PathBuf>,
    ) -> Result<Option<Self>, String> {
        let directory = env("ANTHROPIC_CONFIG_DIR")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| home().map(|home| home.join(".config/anthropic")));
        if let Some(name) = env("ANTHROPIC_PROFILE")
            .and_then(|value| value.into_string().ok())
            .filter(|value| !value.is_empty())
        {
            let directory = directory
                .ok_or_else(|| "Cannot locate the Anthropic configuration directory".to_owned())?;
            return Self::from_file(name, &directory, true, &env);
        }
        if let Some(configuration) = federation::Configuration::from_environment(&env)? {
            return Ok(Some(Self::Federation(Box::new(configuration))));
        }
        let Some(directory) = directory else {
            return Ok(None);
        };
        let name = match read_small(&directory.join("active_config"), 512) {
            Ok(active) if !active.trim().is_empty() => active.trim().to_owned(),
            Ok(_) => "default".into(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => "default".into(),
            Err(_) => return Err("Cannot read the active Anthropic profile name".into()),
        };
        Self::from_file(name, &directory, false, &env)
    }

    fn from_file(
        name: String,
        directory: &Path,
        explicit: bool,
        env: &impl Fn(&str) -> Option<OsString>,
    ) -> Result<Option<Self>, String> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err("Invalid Anthropic profile name".into());
        }
        let path = directory.join("configs").join(format!("{name}.json"));
        let contents = match read_small(&path, 64 * 1024) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !explicit => return Ok(None),
            Err(_) => return Err("Cannot read Anthropic profile settings".into()),
        };
        let profile: Value = serde_json::from_str(&contents)
            .map_err(|_| "Invalid Anthropic profile settings".to_owned())?;
        let mode = profile["authentication"]["type"].as_str();
        if !matches!(mode, Some("oidc_federation" | "user_oauth")) {
            return if explicit {
                Err("Unsupported authentication type in the named Anthropic profile".into())
            } else {
                Ok(None)
            };
        }
        if profile.get("version").is_some_and(|version| {
            !version
                .as_str()
                .is_some_and(|version| version.starts_with("1."))
        }) {
            return Err("Unsupported Anthropic profile version".into());
        }
        if profile["base_url"]
            .as_str()
            .is_some_and(|base| base.trim_end_matches('/') != noa_code_anthropic::DEFAULT_BASE_URL)
        {
            return Err(match mode {
                Some("oidc_federation") => {
                    "Workload Identity Federation requires the direct Claude API endpoint"
                }
                _ => "Claude Console profiles require the direct Claude API endpoint",
            }
            .into());
        }
        if mode == Some("oidc_federation") {
            return federation::Configuration::from_profile(name, &profile, env)
                .map(|configuration| Some(Self::Federation(Box::new(configuration))));
        }
        let directory = std::path::absolute(directory)
            .map_err(|_| "Cannot locate the Anthropic configuration directory".to_owned())?;
        Ok(Some(Self::Console {
            directory,
            name: Some(name),
            explicit,
        }))
    }

    pub(crate) fn status_field(&self) -> (&'static str, String) {
        match self {
            Self::Federation(configuration) => ("Profile", configuration.label().into()),
            Self::Console { name, .. } => crate::console_login::status_field(name.as_deref()),
        }
    }

    pub(crate) fn helper(self) -> Arc<ApiKeyHelper> {
        match self {
            Self::Federation(configuration) => ApiKeyHelper::federated(*configuration),
            Self::Console {
                directory, name, ..
            } => Arc::new(ApiKeyHelper::console_bearer(&directory, name)),
        }
    }
}

fn read_small(path: &Path, max: usize) -> io::Result<String> {
    let mut text = String::new();
    std::fs::File::open(path)?
        .take((max + 1) as u64)
        .read_to_string(&mut text)?;
    if text.len() > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Anthropic configuration file exceeds the size limit",
        ));
    }
    Ok(text)
}
