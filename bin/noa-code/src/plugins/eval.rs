use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;

use super::validate::PLUGIN;

mod cases;
mod context;
mod git;
mod init;
mod mocks;
mod runner;
mod transcript;

const ROOT_MANIFEST: &str = "plugin.json";

pub(crate) const MODEL_AUTH_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "OPENAI_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "CLOUDSDK_CONFIG",
    "CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE",
    "AZURE_CONFIG_DIR",
    "AZURE_CLIENT_SECRET",
    "AZURE_FEDERATED_TOKEN_FILE",
    "IDENTITY_HEADER",
];

#[derive(Args)]
#[command(subcommand_precedence_over_arg = true)]
pub struct Arguments {
    #[command(subcommand)]
    action: Option<Action>,
    target: Option<PathBuf>,
    #[arg(long)]
    eval_dir: Option<PathBuf>,
    #[arg(long)]
    trust_plugin: bool,
    #[arg(long)]
    case: Option<String>,
    #[arg(long, num_args = 1..)]
    tag: Vec<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    judge_model: Option<String>,
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=50))]
    runs: Option<u8>,
    #[arg(short = 'j', long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=8))]
    concurrency: u8,
    #[arg(long, default_value_t = 1.0)]
    threshold: f64,
    #[arg(long, value_enum)]
    ablation: Option<Ablation>,
    #[arg(long, num_args = 0..=1, value_name = "PATH")]
    json: Option<Option<PathBuf>>,
    #[arg(long)]
    output_dir: Option<PathBuf>,
    #[arg(long)]
    report: Option<PathBuf>,
    #[arg(long)]
    no_publish: bool,
    /// Approve built-in eval tools or named plugin MCP tools during each run
    #[arg(long, num_args = 1..)]
    allow_tools: Vec<String>,
    /// Run each case's scaffold script before starting the model
    #[arg(long, overrides_with = "no_scaffold")]
    scaffold: bool,
    /// Keep scaffold scripts disabled
    #[arg(id = "no_scaffold", long = "no-scaffold", overrides_with = "scaffold")]
    _no_scaffold: bool,
    #[arg(long, num_args = 1..)]
    disallow_tools: Vec<String>,
    #[arg(long)]
    max_cost_usd: Option<f64>,
    /// Record MCP mocks, or start the plugin's real servers with mocks off
    #[arg(long, value_enum, default_value = "record")]
    mocks: MockMode,
    /// Start the plugin's real MCP servers that have no mock
    #[arg(long)]
    allow_real_servers: bool,
    /// Keep each run's sandbox directory and print its location
    #[arg(long)]
    keep_temp: bool,
    /// Log evaluation message events to the debug log. Set its path with --debug-file.
    #[arg(long)]
    verbose: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum MockMode {
    Record,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Ablation {
    None,
    WithWithout,
}

#[derive(Subcommand)]
enum Action {
    /// Create or author evaluation cases
    Init(init::Arguments),
    #[command(name = "__mock-server", hide = true)]
    MockServer(mocks::WorkerArguments),
}

impl Arguments {
    pub(crate) async fn run(
        self,
        cwd: &Path,
        managed_dir: &Path,
        debug: Option<&str>,
        debug_file: Option<PathBuf>,
    ) -> ExitCode {
        let result = match self.action {
            Some(Action::Init(init)) => init.run(cwd).await,
            Some(Action::MockServer(server)) => server.run().await.map(|()| ExitCode::SUCCESS),
            None => runner::run(self, cwd, managed_dir, debug, debug_file).await,
        };
        match result {
            Ok(code) => code,
            Err(error) => {
                eprintln!("{}", crate::tui::safe_text(&error));
                ExitCode::FAILURE
            }
        }
    }
}

fn eval_plugin_marker(root: &Path, include_skill: bool) -> Option<PathBuf> {
    [PLUGIN, ROOT_MANIFEST]
        .into_iter()
        .chain(include_skill.then_some("SKILL.md"))
        .map(|name| root.join(name))
        .find(|path| path.is_file())
}

fn has_eval_plugin(root: &Path) -> bool {
    eval_plugin_marker(root, true).is_some()
}

fn read_manifest(root: &Path, relative: &str) -> Result<Option<Value>, String> {
    let file = root.join(relative);
    match crate::settings::read_file(&file, Some(root)) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .map(Some)
            .map_err(|error| format!("Invalid plugin manifest {}: {error}", file.display())),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(error) => Err(format!("Cannot read {}: {error}", file.display())),
    }
}

fn eval_directory(root: Option<&Path>, explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return relative_eval_directory(path).map_err(|error| format!("--eval-dir {error}"));
    }
    let Some(root) = root else {
        return Ok(PathBuf::from("evals"));
    };
    for relative in [PLUGIN, ROOT_MANIFEST] {
        let plugin = match read_manifest(root, relative) {
            Ok(Some(plugin)) => plugin,
            Ok(None) => continue,
            Err(error) => {
                eprintln!("Warning: {}; using evals/", crate::tui::safe_text(&error));
                break;
            }
        };
        if let Some(value) = plugin
            .get("experimental")
            .and_then(|fields| fields.get("evals"))
        {
            let configured = match value {
                Value::Array(paths) => paths.first().and_then(Value::as_str),
                value => value.as_str(),
            };
            let path = configured
                .ok_or("expected a relative directory string")
                .and_then(|path| relative_eval_directory(Path::new(path)));
            match path {
                Ok(path) => return Ok(path),
                Err(error) => eprintln!(
                    "Warning: ignoring experimental.evals in {} ({error}); using evals/",
                    crate::tui::safe_text(&root.join(relative).to_string_lossy())
                ),
            }
        }
        break;
    }
    Ok(PathBuf::from("evals"))
}

fn relative_eval_directory(input: &Path) -> Result<PathBuf, &'static str> {
    let mut result = PathBuf::new();
    for part in input.components() {
        match part {
            Component::Normal(name) => result.push(name),
            Component::CurDir => {}
            _ => return Err("must stay inside the plugin root (no ..)"),
        }
    }
    if result.as_os_str().is_empty() {
        return Err("must name a directory below the plugin root, not the root itself");
    }
    Ok(result)
}

fn subdirectory(root: &Path, relative: &Path, create: bool) -> Result<PathBuf, String> {
    checked_subdirectory(root, relative, create).map_err(|error| error.to_string())
}

fn checked_subdirectory(root: &Path, relative: &Path, create: bool) -> io::Result<PathBuf> {
    let mut directory = root.to_owned();
    for component in relative.components() {
        directory.push(component);
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    ErrorKind::NotADirectory,
                    format!("Expected a real directory at {}", directory.display()),
                ));
            }
            Err(error) if create && error.kind() == ErrorKind::NotFound => {
                fs::create_dir(&directory).map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("Cannot create {}: {error}", directory.display()),
                    )
                })?;
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("Cannot read {}: {error}", directory.display()),
                ));
            }
        }
    }
    Ok(directory)
}
