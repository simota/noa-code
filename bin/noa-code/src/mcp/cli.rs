use std::collections::BTreeMap;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};
use noa_code_agent::InstructionSources;
use noa_code_noa::{AgentState, Reporter};
use serde_json::{Map, Value, json};

use crate::settings::{LaunchMode, Settings, update_settings_file};
use crate::tool_selection::Selection;

use super::{
    Catalog, Declaration, Definition, ExplicitServers, PROJECT_ALLOW_ALL, PROJECT_APPROVED,
    PROJECT_REJECTED, ProjectBlock, ProjectPreferences, RemoteKind, config_file, global_config,
    headers, http, oauth, project_config_files, remote_kind, reserved_server_name, server_name,
};

mod desktop;
mod serve;
pub(crate) use serve::run_tool_server;

#[derive(Clone, Copy, Default, ValueEnum)]
pub enum Scope {
    #[default]
    Local,
    Project,
    User,
}

#[derive(Subcommand)]
pub enum Command {
    /// Register an MCP server
    #[command(args_override_self = true)]
    Add {
        #[arg(long, short, value_enum, default_value = "local")]
        scope: Scope,
        /// Server transport, defaults to stdio
        #[arg(long, short, value_parser = ["stdio", "http", "streamable-http", "sse"])]
        transport: Option<String>,
        #[arg(long, short = 'H', value_name = "NAME: VALUE", num_args = 1..)]
        header: Vec<String>,
        #[arg(long, short, value_name = "KEY=VALUE", num_args = 1..)]
        env: Vec<String>,
        #[arg(long)]
        client_id: Option<String>,
        #[arg(
            long,
            help = "Prompt for the OAuth client secret or use MCP_CLIENT_SECRET"
        )]
        client_secret: bool,
        #[arg(long)]
        callback_port: Option<u16>,
        name: String,
        /// Server URL, or a stdio command and its arguments. Use -- before subprocess flags.
        #[arg(required = true, value_name = "COMMAND_OR_URL")]
        command: Vec<String>,
    },
    /// Register an MCP server using a JSON definition
    AddJson {
        #[arg(long, short, value_enum, default_value = "local")]
        scope: Scope,
        #[arg(
            long,
            help = "Prompt for the OAuth client secret or use MCP_CLIENT_SECRET"
        )]
        client_secret: bool,
        name: String,
        /// JSON definition, or - to read the definition from standard input
        json: String,
    },
    /// Import selected MCP servers from Claude Desktop (macOS and WSL)
    AddFromClaudeDesktop {
        #[arg(long, short, value_enum, default_value = "local")]
        scope: Scope,
    },
    /// Remove an MCP server
    Remove {
        #[arg(long, short, value_enum)]
        scope: Option<Scope>,
        name: String,
    },
    /// List configured MCP servers and their connection status
    List,
    /// Serve noa-code tools over MCP on stdin and stdout
    Serve {
        /// Log MCP request types to stderr
        #[arg(long)]
        verbose: bool,
    },
    /// Get the status and available tools of one MCP server
    Get { name: String },
    /// Sign in to a configured HTTP or SSE MCP server using OAuth
    Login {
        #[arg(long, help = "Print the sign-in URL and accept a pasted redirect URL")]
        no_browser: bool,
        name: String,
    },
    /// Clear the saved OAuth sign-in for an MCP server
    Logout { name: String },
    /// Reset approvals and rejections saved for this project's .mcp.json servers
    ResetProjectChoices,
}

impl Command {
    pub(crate) async fn run(
        self,
        mode: LaunchMode,
        managed_dir: &Path,
        debug: bool,
    ) -> Result<(), String> {
        let cwd = crate::working_directory(None).map_err(|error| error.to_string())?;
        match self {
            Self::Add {
                scope,
                transport,
                env,
                header,
                client_id,
                client_secret,
                callback_port,
                name,
                command,
            } => {
                let default_transport = transport.is_none();
                let transport = match transport.as_deref() {
                    None => "stdio",
                    Some("streamable-http") => "http",
                    Some(value) => value,
                };
                let (program, args) = command.split_first().expect("required MCP command");
                let definition = if transport == "stdio" {
                    if !header.is_empty()
                        || client_id.is_some()
                        || client_secret
                        || callback_port.is_some()
                    {
                        return Err(
                            "MCP HTTP and OAuth options require --transport http or sse".into()
                        );
                    }
                    let env: BTreeMap<_, _> = env
                        .iter()
                        .map(|item| {
                            item.split_once('=')
                                .filter(|(key, _)| !key.is_empty())
                                .ok_or("expected --env KEY=VALUE")
                        })
                        .collect::<Result<_, _>>()?;
                    json!({
                        "type": transport, "command": program, "args": args, "env": env,
                    })
                } else {
                    if !env.is_empty() {
                        return Err("--env requires --transport stdio".into());
                    }
                    if !args.is_empty() {
                        return Err("unexpected arguments after the MCP server URL".into());
                    }
                    if !program.contains("${") {
                        http::endpoint(program)?;
                    }
                    let headers: BTreeMap<_, _> = header
                        .iter()
                        .map(|item| -> Result<_, &str> {
                            let (name, value) = item
                                .split_once(':')
                                .ok_or("expected --header NAME: VALUE")?;
                            http::header_name(name.trim())?;
                            Ok((name.trim(), value.trim()))
                        })
                        .collect::<Result<_, _>>()?;
                    let mut definition =
                        json!({"type": transport, "url": program, "headers": headers});
                    if let Some(id) = client_id {
                        definition["oauth"]["clientId"] = json!(id);
                    }
                    let callback_port = match callback_port {
                        Some(port) => Some(port),
                        None => oauth::env_callback_port()?,
                    };
                    if let Some(port) = callback_port {
                        definition["oauth"]["callbackPort"] = json!(port);
                    }
                    oauth::Options::parse(&definition)?;
                    definition
                };
                add_server(&cwd, scope, &name, definition, client_secret).await?;
                if default_transport && http::endpoint(program).is_ok() {
                    eprintln!(
                        "Warning: MCP server {name} was registered as stdio. Use --transport http or sse for a remote URL."
                    );
                }
                println!("Added MCP server {name}.");
            }
            Self::AddJson {
                scope,
                client_secret,
                name,
                json,
            } => {
                let config = if json == "-" {
                    serde_json::from_reader(io::stdin().lock())
                } else {
                    serde_json::from_str(&json)
                }
                .map_err(|_| "Invalid MCP server JSON")?;
                add_server(&cwd, scope, &name, config, client_secret).await?;
                println!("Added MCP server {name}.");
            }
            Self::AddFromClaudeDesktop { scope } => desktop::import(&cwd, scope).await?,
            Self::Serve { verbose } => serve::run(cwd, mode, managed_dir, debug, verbose).await?,
            Self::Login { name, no_browser } => {
                sign_in(&cwd, mode, managed_dir, &name, Some(no_browser)).await?;
            }
            Self::Logout { name } => {
                sign_in(&cwd, mode, managed_dir, &name, None).await?;
            }
            Self::ResetProjectChoices => {
                let preferences =
                    ProjectPreferences::for_directory(&cwd, crate::claude_config_dir().as_deref())
                        .ok_or("Cannot locate the MCP configuration directory")?;
                reset_project_choices(&preferences)?;
                println!(
                    "Reset saved approvals and rejections for this project's .mcp.json servers."
                );
            }
            Self::Remove { scope, name } => {
                let scope = match scope {
                    Some(scope) => scope,
                    None => find_scope(&cwd, &name)?,
                };
                let profile = crate::claude_config_dir();
                let cleanup = oauth::RegistrationRemoval::prepare(&name).await?;
                let removed = update_registration(
                    &cwd,
                    scope,
                    &name,
                    RegistrationUpdate::Remove {
                        profile: profile.as_deref(),
                        cleanup: cleanup.as_ref(),
                    },
                )?
                .expect("removed MCP registration");
                if cleanup.is_none()
                    && let Some(cleanup) = oauth::RegistrationRemoval::prepare(&name).await?
                {
                    cleanup.clear_after_removal(profile.as_deref(), &removed).map_err(|error| {
                        format!("Removed MCP server {name}. Private OAuth data cleanup failed: {error}")
                    })?;
                }
                println!("Removed MCP server {name}.");
            }
            command @ (Self::List | Self::Get { .. }) => {
                let config_home = crate::claude_config_dir();
                let mut settings =
                    Settings::load(&cwd, config_home.as_deref(), InstructionSources::ALL, None)?;
                let (mode, _) = settings.configure_permissions(&cwd, None, None, None, &[])?;
                let mut catalog = Catalog::load(
                    &cwd,
                    config_home.as_deref(),
                    settings
                        .managed_plugins
                        .mcp_sources(InstructionSources::ALL),
                    &settings.permissions,
                    ExplicitServers::default(),
                    false,
                )?;
                catalog.add_managed(settings.managed_plugins.managed_mcp_servers());
                let mut private_client = false;
                if let Self::Get { name } = command {
                    let definition = catalog
                        .definitions
                        .get(&name)
                        .ok_or("MCP server is not configured")?;
                    if matches!(
                        remote_kind(&definition.value),
                        Ok(Some(RemoteKind::Http(_)))
                    ) && let Some(raw) = definition.value["url"].as_str()
                        && let Ok(expanded) = definition.expand(raw, true)
                        && let Ok(url) = http::endpoint(&expanded)
                        && let Some(entry) = oauth::Entry::configured(
                            config_home.as_deref(),
                            &name,
                            definition,
                            &url,
                        )
                    {
                        private_client = entry.client_is_registered();
                    }
                    catalog.definitions.retain(|server, _| server == &name);
                    catalog.reserved.clear();
                }
                let connections = catalog
                    .with_discovery_cache(&settings, config_home.as_deref())
                    .with_environment(&settings)
                    .connect(
                        &cwd,
                        &settings.permissions,
                        mode,
                        &Selection::defaults(),
                        &settings.mcp,
                        (|_| false, |_| false),
                    )
                    .await;
                println!("{}", connections.report());
                if private_client {
                    println!("OAuth client secret: configured");
                }
            }
        }
        Ok(())
    }
}

async fn add_server(
    cwd: &Path,
    scope: Scope,
    name: &str,
    mut value: Value,
    client_secret: bool,
) -> Result<(), String> {
    if !server_name(name) {
        return Err("invalid MCP server name".into());
    }
    if reserved_server_name(name) {
        return Err(format!("{name:?} is a reserved MCP server name"));
    }
    super::validate_registration(&value)?;
    if !client_secret {
        update_registration(cwd, scope, name, RegistrationUpdate::Add(value))?;
        return Ok(());
    }
    let options = oauth::Options::parse(&value)?;
    let Some(kind @ RemoteKind::Http(_)) = remote_kind(&value)? else {
        return Err("--client-secret requires an HTTP or SSE MCP server".into());
    };
    if options.client_id.is_none() {
        return Err("--client-secret requires an OAuth client ID".into());
    }
    let marker = crate::managed_sessions::random_session_id()
        .map_err(|_| "Cannot identify the MCP OAuth client registration")?;
    value["oauth"][oauth::CLIENT_SECRET_ID] = json!(marker);
    let declaration = match scope {
        Scope::Local => noa_code_tools::project_root(cwd),
        _ => cwd,
    };
    let definition = scoped_definition(scope, declaration, value)?;
    let raw = definition.value["url"]
        .as_str()
        .ok_or("MCP server requires a URL")?;
    let url = kind.endpoint(&definition.expand(raw, true)?)?;
    let profile = crate::claude_config_dir();
    let entry = oauth::Entry::configured(profile.as_deref(), name, &definition, &url)
        .ok_or("Cannot locate private storage for this MCP OAuth client")?;
    entry.register_client(&oauth::client_password()?).await?;
    if let Err(error) = update_registration(
        cwd,
        scope,
        name,
        RegistrationUpdate::Add(definition.value.clone()),
    ) {
        oauth::Entry::forget_client(profile.as_deref(), name, &definition)
            .await
            .map_err(|cleanup| format!("{error}. Private OAuth data cleanup failed: {cleanup}"))?;
        return Err(error);
    }
    Ok(())
}

fn scoped_definition(scope: Scope, directory: &Path, value: Value) -> Result<Definition, String> {
    let source = match scope {
        Scope::Local => "local",
        Scope::Project => "project",
        Scope::User => "user",
    };
    let mut definition = Definition::new(value, source, false)?;
    if !matches!(scope, Scope::User) {
        definition.declaration = Declaration::Directory(directory.to_owned());
    }
    Ok(definition)
}

async fn sign_in(
    cwd: &Path,
    mode: LaunchMode,
    managed_dir: &Path,
    name: &str,
    no_browser: Option<bool>,
) -> Result<(), String> {
    if no_browser.is_some() && mode.restricted {
        return Err("MCP OAuth sign-in is unavailable in the restricted launcher".into());
    }
    let config = crate::claude_config_dir();
    let sources = mode.setting_sources(InstructionSources::ALL);
    let policy = crate::settings::managed::PluginPolicy::read(managed_dir)
        .map_err(|error| format!("Cannot read managed settings: {error}"))?;
    let settings = Settings::load_for_launch(cwd, config.as_deref(), sources, None, policy, mode)?;
    let catalog = Catalog::load(
        cwd,
        config.as_deref(),
        settings.managed_plugins.mcp_sources(sources),
        &settings.permissions,
        ExplicitServers::default(),
        false,
    )?;
    let definition = catalog
        .definitions
        .get(name)
        .ok_or("MCP server is not configured")?;
    let value = &definition.value;
    let target = oauth::Target::configured(config.as_deref(), name, definition)?;
    let enabled = !catalog.disabled.contains(name)
        && settings.mcp.admission.allows_with(
            name,
            definition.label(name),
            value,
            |text, remote| definition.expand(text, remote),
        );
    let project_block =
        definition.project_block(name, &settings.mcp, catalog.project_choices.choice(name));
    let scope = headers::Scope {
        config_home: config.as_deref(),
        trust_file: catalog
            .preferences
            .as_ref()
            .map(|preferences| preferences.path.as_path()),
        warn_untrusted: true,
    };
    let Some(no_browser) = no_browser else {
        let helper_scope =
            (enabled && project_block.is_none() && !mode.restricted).then_some(scope);
        if target.sign_out(name, definition, cwd, helper_scope).await? {
            println!("Cleared OAuth sign-in for MCP server {name}.");
        } else {
            println!("MCP server {name} has no saved OAuth sign-in.");
        }
        return Ok(());
    };
    if !enabled {
        return Err("MCP server is disabled by the active settings".into());
    }
    if let Some(block) = project_block {
        if block != ProjectBlock::Approval {
            return Err(block.reason().into());
        }
        let label = format!("{name} ({})", target.url.origin().ascii_serialization());
        match prompt_project_choice(&label, false) {
            ProjectDecision::AllowOnce => {}
            ProjectDecision::Remember(allowed) => {
                save_project_choice(
                    catalog
                        .preferences
                        .as_ref()
                        .ok_or("Cannot locate project settings")?,
                    name,
                    allowed,
                )?;
                if !allowed {
                    return Err("Project approval rejected".into());
                }
            }
            ProjectDecision::Skip => return Err("Project approval required".into()),
        }
    }
    if target
        .sign_in(name, definition, cwd, scope, no_browser)
        .await?
    {
        println!("Signed in to MCP server {name}.");
    } else {
        println!("MCP server {name} did not request authentication.");
    }
    Ok(())
}

fn project_key(cwd: &Path) -> Result<&str, String> {
    cwd.to_str()
        .ok_or_else(|| "MCP project directory must be UTF-8".into())
}

pub(super) enum ProjectDecision {
    AllowOnce,
    Remember(bool),
    Skip,
}

pub(super) fn prompt_project_choice(target: &str, rich: bool) -> ProjectDecision {
    let stdin = io::stdin();
    if !stdin.is_terminal() || !io::stderr().is_terminal() {
        return ProjectDecision::Skip;
    }
    let reply = || {
        let mut reporter = Reporter::from_env();
        reporter.report(AgentState::Permission("MCP project server from .mcp.json"));
        let newline = if rich { "\r\n" } else { "\n" };
        let target = crate::tui::safe_text(target).replace(['\r', '\n', '\t'], " ");
        eprint!("Allow MCP project server {target}?{newline}");
        eprint!(
            "Use yes for this session, always to remember approval, or no to remember rejection.{newline}"
        );
        if rich {
            eprint!("Type yes to approve.{newline}");
        } else {
            eprint!("Type yes to approve: ");
        }
        let answer = crate::terminal_reply(&stdin, rich);
        reporter.report(AgentState::Working("Starting MCP servers"));
        match answer.ok().flatten().as_deref().map(str::trim) {
            Some("yes" | "y") => ProjectDecision::AllowOnce,
            Some("always") => ProjectDecision::Remember(true),
            Some("no" | "n") => ProjectDecision::Remember(false),
            _ => ProjectDecision::Skip,
        }
    };
    if rich {
        crate::tui::with_dialog(reply)
    } else {
        let _pause = crate::tui::plain::pause();
        reply()
    }
}

pub(super) fn save_project_choice(
    preferences: &ProjectPreferences,
    name: &str,
    allowed: bool,
) -> Result<(), String> {
    let project = project_key(&preferences.project)?;
    let dir = preferences.path.parent().expect("MCP configuration parent");
    update_settings_file(dir, ".claude.json", |root| {
        let entry = entry_object(entry_object(root, "projects")?, project)?;
        let choice = if allowed {
            PROJECT_APPROVED
        } else {
            PROJECT_REJECTED
        };
        for key in [PROJECT_APPROVED, PROJECT_REJECTED] {
            if key == choice {
                entry.entry(key).or_insert_with(|| json!([]));
            }
            if let Some(list) = entry.get_mut(key) {
                let list = list
                    .as_array_mut()
                    .ok_or_else(|| io::Error::other("MCP approvals must be arrays"))?;
                list.retain(|value| value.as_str() != Some(name));
                if key == choice {
                    list.push(json!(name));
                }
            }
        }
        Ok(())
    })
    .map_err(|error| format!("Cannot save MCP project approval ({error})"))
}

fn reset_project_choices(preferences: &ProjectPreferences) -> Result<(), String> {
    let project = project_key(&preferences.project)?;
    let dir = preferences.path.parent().expect("MCP configuration parent");
    update_settings_file(dir, ".claude.json", |root| {
        if let Some(entry) = root
            .get_mut("projects")
            .and_then(|projects| projects.get_mut(project))
            .and_then(Value::as_object_mut)
        {
            for key in [PROJECT_ALLOW_ALL, PROJECT_APPROVED, PROJECT_REJECTED] {
                entry.remove(key);
            }
        }
        Ok(())
    })
    .map_err(|error| format!("Cannot reset MCP project approvals ({error})"))
}

pub(super) fn set_project_disabled(
    path: &Path,
    project: &Path,
    (key, label): (&str, &str),
    disabled: bool,
) -> Result<(), String> {
    let project = project_key(project)?;
    let dir = path.parent().expect("MCP configuration parent");
    update_settings_file(dir, ".claude.json", |root| {
        let entry = entry_object(entry_object(root, "projects")?, project)?;
        let servers = entry
            .entry("disabledMcpServers")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| io::Error::other("disabledMcpServers must be an array"))?;
        servers.retain(
            |server| !matches!(server.as_str(), Some(name) if name == key || name == label),
        );
        if disabled {
            servers.push(json!(label));
        }
        Ok(())
    })
    .map_err(|error| format!("cannot save MCP preference: {error}"))
}

fn find_scope(cwd: &Path, name: &str) -> Result<Scope, String> {
    let global = match global_config(crate::claude_config_dir().as_deref()) {
        Some(path) => config_file(&path, None)?.unwrap_or(Value::Null),
        None => Value::Null,
    };
    let projects = &global["projects"];
    let root = project_key(noa_code_tools::project_root(cwd))?;
    let scopes = [
        (
            Scope::Local,
            projects[root]["mcpServers"].get(name).is_some()
                || projects[project_key(cwd)?]["mcpServers"]
                    .get(name)
                    .is_some(),
        ),
        (Scope::Project, project_registration(cwd, name)?.is_some()),
        (Scope::User, global["mcpServers"].get(name).is_some()),
    ];
    let mut matches = scopes.into_iter().filter(|(_, registered)| *registered);
    let Some((scope, _)) = matches.next() else {
        return Err("MCP server is not registered".into());
    };
    if matches.next().is_some() {
        return Err("MCP server is registered in multiple scopes. Specify --scope.".into());
    }
    Ok(scope)
}

fn project_registration(cwd: &Path, name: &str) -> Result<Option<PathBuf>, String> {
    for path in project_config_files(cwd) {
        if config_file(&path, path.parent())?
            .is_some_and(|config| config["mcpServers"].get(name).is_some())
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

enum RegistrationUpdate<'a> {
    Add(Value),
    Remove {
        profile: Option<&'a Path>,
        cleanup: Option<&'a oauth::RegistrationRemoval>,
    },
}

fn update_registration(
    cwd: &Path,
    scope: Scope,
    name: &str,
    update: RegistrationUpdate<'_>,
) -> Result<Option<Definition>, String> {
    if !server_name(name) {
        return Err("invalid MCP server name".into());
    }
    let (dir, file) =
        if matches!(scope, Scope::Project) && matches!(update, RegistrationUpdate::Remove { .. }) {
            let path = project_registration(cwd, name)?
                .ok_or("MCP server is not registered in this scope")?;
            (
                path.parent().expect("MCP configuration parent").to_owned(),
                ".mcp.json",
            )
        } else {
            registration_file(cwd, scope)?
        };
    let project = project_key(noa_code_tools::project_root(cwd))?;
    let legacy = project_key(cwd)?;
    let is_remove = matches!(update, RegistrationUpdate::Remove { .. });
    let lock_wait = if matches!(scope, Scope::User | Scope::Local) {
        config_lock_wait(
            std::env::var("CLAUDE_CODE_CONFIG_LOCK_WAIT_MS")
                .ok()
                .as_deref(),
        )
    } else {
        std::time::Duration::from_millis(250)
    };
    crate::settings::update_settings_file_with_lock_wait(&dir, file, lock_wait, |root| {
        let (object, declaration) = if matches!(scope, Scope::Local) {
            let projects = entry_object(root, "projects")?;
            let has_server = |path| {
                projects
                    .get(path)
                    .is_some_and(|entry| entry["mcpServers"].get(name).is_some())
            };
            let location = if project != legacy && !has_server(project) && has_server(legacy) {
                legacy
            } else {
                project
            };
            (entry_object(projects, location)?, Path::new(location))
        } else {
            (root, dir.as_path())
        };
        let servers = entry_object(object, "mcpServers")?;
        match update {
            RegistrationUpdate::Add(definition) => {
                if servers.contains_key(name) {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "MCP server already exists in this scope",
                    ));
                }
                servers.insert(name.to_owned(), definition);
                Ok(None)
            }
            RegistrationUpdate::Remove { profile, cleanup } => {
                let removed = servers.remove(name).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "MCP server is not registered in this scope",
                    )
                })?;
                let removed =
                    scoped_definition(scope, declaration, removed).map_err(io::Error::other)?;
                if let Some(cleanup) = cleanup {
                    cleanup.clear(profile, &removed)?;
                }
                Ok(Some(removed))
            }
        }
    })
    .map_err(|error| {
        if matches!(scope, Scope::User | Scope::Local)
            && matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::PermissionDenied
            )
        {
            format_config_lock_error(name, &dir.join(file), scope, project, is_remove)
        } else {
            format!("cannot update MCP registration: {error}")
        }
    })
}

const DEFAULT_CONFIG_LOCK_WAIT_MS: u64 = 15_000;

fn config_lock_wait(raw: Option<&str>) -> std::time::Duration {
    let millis = raw
        .and_then(noa_code_core::env::plain_number)
        .unwrap_or(DEFAULT_CONFIG_LOCK_WAIT_MS)
        .max(DEFAULT_CONFIG_LOCK_WAIT_MS);
    std::time::Duration::from_millis(millis)
}

fn format_config_lock_error(
    name: &str,
    path: &Path,
    scope: Scope,
    project: &str,
    is_remove: bool,
) -> String {
    let scope_note = if matches!(scope, Scope::Local) {
        format!(" (local scope for {project})")
    } else {
        String::new()
    };
    let (action_past, action_retry) = if is_remove {
        ("was not removed from", "remove the server again")
    } else {
        ("was not saved to", "add the server again")
    };
    format!(
        "MCP server \"{name}\" {action_past} {}{scope_note}. If other Claude Code processes use that file, they may have kept it locked: {action_retry}, with CLAUDE_CODE_CONFIG_LOCK_WAIT_MS=60000 set to wait up to a minute. If that file is read-only or protected by a sandbox, make it writable or run the command outside the sandbox first.",
        path.display()
    )
}

fn registration_file(cwd: &Path, scope: Scope) -> Result<(PathBuf, &'static str), String> {
    if matches!(scope, Scope::Project) {
        return Ok((cwd.to_owned(), ".mcp.json"));
    }
    let path = global_config(crate::claude_config_dir().as_deref())
        .ok_or("cannot locate the MCP configuration directory")?;
    Ok((
        path.parent().expect("MCP configuration parent").to_owned(),
        ".claude.json",
    ))
}

fn entry_object<'a>(
    object: &'a mut Map<String, Value>,
    key: &str,
) -> io::Result<&'a mut Map<String, Value>> {
    object
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| io::Error::other("MCP configuration entry must be an object"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_disable_preference_uses_the_label_and_removes_old_keys_when_enabled() {
        let temp = noa_code_tools::tempdir().unwrap();
        let project = temp.path().canonicalize().unwrap();
        let path = project.join(".claude.json");
        let key = "plugin_extras_docs";
        let label = "plugin:extras:docs";
        let seed = json!({"projects":{
            (project.to_str().unwrap()):{"disabledMcpServers":[key,label,"other"]}
        }});
        std::fs::write(&path, seed.to_string()).unwrap();
        let disabled = || {
            let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            value["projects"][project.to_str().unwrap()]["disabledMcpServers"].clone()
        };
        set_project_disabled(&path, &project, (key, label), true).unwrap();
        assert_eq!(disabled(), json!(["other", label]));
        set_project_disabled(&path, &project, (key, label), false).unwrap();
        assert_eq!(disabled(), json!(["other"]));
    }

    #[test]
    fn config_lock_wait_honors_floor_and_formats_lock_error() {
        assert_eq!(
            config_lock_wait(None),
            std::time::Duration::from_millis(DEFAULT_CONFIG_LOCK_WAIT_MS)
        );
        assert_eq!(
            config_lock_wait(Some("100")),
            std::time::Duration::from_millis(DEFAULT_CONFIG_LOCK_WAIT_MS)
        );
        assert_eq!(
            config_lock_wait(Some("60000")),
            std::time::Duration::from_millis(60_000)
        );
        let add_err = format_config_lock_error(
            "example",
            Path::new("/home/user/.claude.json"),
            Scope::User,
            "/proj",
            false,
        );
        assert!(add_err.contains("was not saved to /home/user/.claude.json."));
        assert!(add_err.contains("CLAUDE_CODE_CONFIG_LOCK_WAIT_MS=60000"));
        let rm_err = format_config_lock_error(
            "example",
            Path::new("/home/user/.claude.json"),
            Scope::Local,
            "/proj",
            true,
        );
        assert!(
            rm_err
                .contains("was not removed from /home/user/.claude.json (local scope for /proj).")
        );
        assert!(rm_err.contains("remove the server again"));
    }
}
