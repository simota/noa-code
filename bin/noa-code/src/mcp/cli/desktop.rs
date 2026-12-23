use std::collections::BTreeSet;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::process::Command;

use super::super::{reserved_server_name, validate_registration};
use super::{
    Scope, config_file, entry_object, global_config, project_config_files, project_key,
    registration_file, server_name, update_settings_file,
};

pub(super) async fn import(cwd: &Path, scope: Scope) -> Result<(), String> {
    let path = config_path().await?;
    let bytes = crate::settings::read_file(&path, None).map_err(|error| {
        let path = label(&path.to_string_lossy());
        format!("Cannot read Claude Desktop configuration at {path} ({error})")
    })?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let mut config: Map<String, Value> =
        serde_json::from_slice(bytes).map_err(|_| "Invalid Claude Desktop configuration JSON")?;
    let servers = match config.remove("mcpServers") {
        Some(Value::Object(servers)) => servers,
        Some(_) => return Err("Claude Desktop mcpServers must be an object".into()),
        None => Map::new(),
    };
    if servers.is_empty() {
        println!("No Claude Desktop MCP servers to import.");
        return Ok(());
    }
    let names: Vec<_> = servers.keys().map(String::as_str).collect();
    let selected = choose_servers(&names)?;
    let mut selected_definitions = Map::new();
    for (index, (name, definition)) in servers.into_iter().enumerate() {
        if !selected.contains(&index) {
            continue;
        }
        let validation = if !server_name(&name) {
            Err("invalid MCP server name")
        } else if reserved_server_name(&name) {
            Err("reserved MCP server name")
        } else {
            validate_registration(&definition)
        };
        if let Err(error) = validation {
            eprintln!(
                "Skipped Claude Desktop MCP server {} ({error}).",
                label(&name)
            );
        } else {
            selected_definitions.insert(name, definition);
        }
    }
    if selected_definitions.is_empty() {
        println!("No MCP servers imported.");
        return Ok(());
    }
    for (source, name) in register_selected(cwd, scope, selected_definitions)? {
        if source == name {
            println!("Imported MCP server {name}.");
        } else {
            println!("Imported MCP server {source} as {name}.");
        }
    }
    Ok(())
}

async fn config_path() -> Result<PathBuf, String> {
    let directory = if cfg!(target_os = "macos") {
        std::env::home_dir()
            .ok_or("Cannot locate the home directory")?
            .join("Library/Application Support")
    } else if cfg!(target_os = "linux")
        && ["WSL_DISTRO_NAME", "WSL_INTEROP"]
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
    {
        let bytes = interop("cmd.exe", &["/d", "/u", "/c", "set", "APPDATA"]).await?;
        let (pairs, trailing) = bytes.as_chunks::<2>();
        let wide: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
        let environment = String::from_utf16(&wide)
            .ok()
            .filter(|_| trailing.is_empty())
            .ok_or("Cannot decode the Windows application data location")?;
        let app_data = environment
            .trim_start_matches('\u{feff}')
            .lines()
            .filter_map(|line| line.split_once('='))
            .find(|(key, value)| key.eq_ignore_ascii_case("APPDATA") && !value.is_empty())
            .map(|(_, value)| value)
            .ok_or("Cannot locate Windows APPDATA")?;
        let bytes = interop("wslpath", &["-u", app_data]).await?;
        let path =
            String::from_utf8(bytes).map_err(|_| "Cannot decode the WSL path for APPDATA")?;
        let path = PathBuf::from(path.trim_end_matches(['\r', '\n']));
        if !path.is_absolute() {
            return Err("Cannot resolve the WSL path for APPDATA".into());
        }
        path
    } else {
        return Err("Claude Desktop MCP import is supported on macOS and WSL".into());
    };
    Ok(directory.join("Claude/claude_desktop_config.json"))
}

async fn interop(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| format!("Timed out locating Windows APPDATA with {program}"))?
    .map_err(|error| format!("Cannot locate Windows APPDATA with {program} ({error})"))?;
    if !output.status.success() {
        return Err(format!("Cannot locate Windows APPDATA with {program}"));
    }
    Ok(output.stdout)
}

fn choose_servers(names: &[&str]) -> Result<BTreeSet<usize>, String> {
    let stdin = io::stdin();
    if !stdin.is_terminal() || !io::stderr().is_terminal() {
        return Err("Claude Desktop MCP import requires an interactive terminal".into());
    }
    eprintln!("Select Claude Desktop MCP servers to import");
    for (index, name) in names.iter().enumerate() {
        eprintln!("  {}. {}", index + 1, label(name));
    }
    loop {
        eprint!("Server numbers (comma-separated), all, or Enter to cancel: ");
        io::stderr().flush().map_err(|error| error.to_string())?;
        let mut line = String::new();
        crate::tui::read_terminal_line(&stdin, &mut line).map_err(|error| error.to_string())?;
        let line = line.trim();
        if line.is_empty() {
            return Ok(BTreeSet::new());
        }
        if line.eq_ignore_ascii_case("all") {
            return Ok((0..names.len()).collect());
        }
        let selected = line
            .split(',')
            .map(|number| {
                number
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|index| (1..=names.len()).contains(index))
                    .map(|index| index - 1)
            })
            .collect::<Option<BTreeSet<_>>>();
        if let Some(selected) = selected {
            return Ok(selected);
        }
        eprintln!("Enter only numbers from the list, separated by commas.");
    }
}

fn label(value: &str) -> String {
    crate::tui::safe_text(value).replace(['\r', '\n', '\t'], " ")
}

fn collect_names(
    config: &Map<String, Value>,
    project: &str,
    legacy: &str,
    used: &mut BTreeSet<String>,
) {
    let projects = config.get("projects");
    for servers in [
        config.get("mcpServers"),
        projects.and_then(|projects| projects[project].get("mcpServers")),
        projects.and_then(|projects| projects[legacy].get("mcpServers")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_object)
    {
        used.extend(servers.keys().cloned());
    }
}

fn register_selected(
    cwd: &Path,
    scope: Scope,
    definitions: Map<String, Value>,
) -> Result<Vec<(String, String)>, String> {
    let (directory, file) = registration_file(cwd, scope)?;
    let destination = directory.join(file);
    let project = project_key(noa_code_tools::project_root(cwd))?;
    let legacy = project_key(cwd)?;
    let mut used = BTreeSet::new();
    for path in project_config_files(cwd)
        .into_iter()
        .chain(global_config(crate::claude_config_dir().as_deref()))
        .filter(|path| path != &destination)
    {
        let root = path.parent().filter(|_| path.ends_with(".mcp.json"));
        if let Some(config) = config_file(&path, root)?
            .as_ref()
            .and_then(Value::as_object)
        {
            collect_names(config, project, legacy, &mut used);
        }
    }
    let reserved: BTreeSet<_> = definitions.keys().cloned().collect();
    update_settings_file(&directory, file, |root| {
        collect_names(root, project, legacy, &mut used);
        let scope = if matches!(scope, Scope::Local) {
            entry_object(entry_object(root, "projects")?, project)?
        } else {
            root
        };
        let servers = entry_object(scope, "mcpServers")?;
        let mut imported = Vec::new();
        for (name, definition) in definitions {
            let assigned = if used.contains(&name) {
                let separator = if name.ends_with('_') { "" } else { "_" };
                (1..)
                    .map(|index| format!("{name}{separator}{index}"))
                    .find(|candidate| !used.contains(candidate) && !reserved.contains(candidate))
                    .expect("available MCP server name")
            } else {
                name.clone()
            };
            used.insert(assigned.clone());
            servers.insert(assigned.clone(), definition);
            imported.push((name, assigned));
        }
        Ok(imported)
    })
    .map_err(|error| format!("Cannot import MCP servers: {error}"))
}
