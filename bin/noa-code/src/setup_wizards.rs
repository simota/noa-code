use std::io::{self, IsTerminal};
use std::path::Path;

use crate::settings::{GatewaySettings, Settings, enabled_switch};
use crate::tui;

mod configure;
mod live;
mod location;
mod terminal;
#[cfg(test)]
mod tests;

use configure::configure;
use live::{Live, save};
use terminal::Terminal;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Platform {
    Bedrock,
    Vertex,
}

pub(crate) const NAMES: [&str; 2] = ["/setup-bedrock", "/setup-vertex"];
const PINS: [(&str, &str); 3] = [
    ("Opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    ("Sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
    ("Haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
];
const AWS_PROFILE: &str = "AWS_PROFILE";
const BEDROCK_API_KEY: &str = "AWS_BEARER_TOKEN_BEDROCK";
const AWS_ACCESS_KEY: &str = "AWS_ACCESS_KEY_ID";
const AWS_SECRET_KEY: &str = "AWS_SECRET_ACCESS_KEY";
const AWS_SESSION_TOKEN: &str = "AWS_SESSION_TOKEN";
const AWS_CREDENTIALS: [&str; 5] = [
    AWS_PROFILE,
    BEDROCK_API_KEY,
    AWS_ACCESS_KEY,
    AWS_SECRET_KEY,
    AWS_SESSION_TOKEN,
];
const GOOGLE_KEY_FILE: &str = "GOOGLE_APPLICATION_CREDENTIALS";
const VERTEX_PROJECT: &str = "ANTHROPIC_VERTEX_PROJECT_ID";

type Changes = Vec<(&'static str, Option<String>)>;

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::Bedrock => NAMES[0],
            Self::Vertex => NAMES[1],
        }
    }

    fn switch(self) -> &'static str {
        match self {
            Self::Bedrock => "CLAUDE_CODE_USE_BEDROCK",
            Self::Vertex => "CLAUDE_CODE_USE_VERTEX",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Bedrock => "Amazon Bedrock",
            Self::Vertex => "Google Vertex AI",
        }
    }
}

pub(crate) fn command(text: &str) -> Option<Platform> {
    match tui::split_command(text).0 {
        "/setup-bedrock" => Some(Platform::Bedrock),
        "/setup-vertex" => Some(Platform::Vertex),
        _ => None,
    }
}

pub(crate) fn headless(platform: Platform) -> &'static str {
    match platform {
        Platform::Bedrock => "/setup-bedrock isn't available in this environment.",
        Platform::Vertex => "/setup-vertex isn't available in this environment.",
    }
}

pub(crate) fn listed(settings: &Settings) -> Vec<String> {
    listed_by(|key| settings.model_environment(key))
}

fn listed_by(value: impl Fn(&str) -> Option<String>) -> Vec<String> {
    [Platform::Bedrock, Platform::Vertex]
        .into_iter()
        .filter(|platform| value(platform.switch()).is_some_and(|value| enabled_switch(&value)))
        .map(|platform| platform.name().to_owned())
        .collect()
}

pub(crate) async fn run(platform: Platform, settings: &Settings, user: Option<&Path>, rich: bool) {
    let Some(user) = user.filter(|_| io::stdin().is_terminal()) else {
        println!("{}", headless(platform));
        return;
    };
    let current = Current {
        gateway: settings.gateway_settings(),
        pins: PINS.map(|(_, key)| {
            settings
                .model_environment(key)
                .filter(|model| !model.trim().is_empty())
        }),
    };
    let outcome = configure(
        platform,
        &current,
        &mut Terminal { rich },
        &Live { settings },
    )
    .await;
    match outcome {
        Ok(Some(changes)) => match save(user, &changes) {
            Ok(path) => println!(
                "Saved {} settings to {}. Run /restart to start using them.",
                platform.label(),
                tui::safe_text(&path.to_string_lossy())
            ),
            Err(error) => eprintln!(
                "Cannot save {} settings: {}",
                platform.label(),
                tui::safe_text(&error.to_string())
            ),
        },
        Ok(None) => println!("{} setup cancelled. Nothing was saved.", platform.label()),
        Err(error) => eprintln!("{}\nNothing was saved.", tui::safe_text(&error)),
    }
}

struct Current {
    gateway: GatewaySettings,
    pins: [Option<String>; 3],
}

trait Prompts {
    fn choose(
        &mut self,
        title: &str,
        options: &[String],
        selected: usize,
    ) -> io::Result<Option<usize>>;
    fn ask(&mut self, question: &str, default: Option<&str>) -> io::Result<Option<String>>;
    fn ask_secret(&mut self, question: &str) -> io::Result<Option<String>>;
    fn say(&mut self, text: &str);
}

trait Checks {
    async fn credentials(&self, config: &GatewaySettings) -> Result<(), String>;
    async fn models(
        &self,
        config: &GatewaySettings,
        models: &[String],
    ) -> Result<Vec<bool>, String>;
}
