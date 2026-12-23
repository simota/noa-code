use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use serde_json::{Map, Value};

use crate::settings::read_override;

use super::catalog::ReservedServers;
use super::definition::{Declaration, Definition};
use super::server_names::{reserved_server_name, server_name};

#[derive(Default)]
pub(crate) struct ExplicitServers {
    pub(super) definitions: BTreeMap<String, Definition>,
    pub(super) reserved: ReservedServers,
}

impl ExplicitServers {
    pub(crate) fn read(flags: &[OsString], sdk_only: bool) -> Result<Self, String> {
        let mut servers = Self::default();
        for flag in flags {
            let (_, config) = read_override(flag).map_err(|_| {
                "--mcp-config expects a JSON object or a readable JSON file".to_owned()
            })?;
            let definitions = match config.get("mcpServers") {
                Some(value) => value
                    .as_object()
                    .ok_or("MCP servers must be a JSON object")?,
                None => &config,
            };
            if sdk_only && definitions.values().any(|value| value["type"] != "sdk") {
                return Err("--mcp-config is blocked by managed disableSideloadFlags unless every server has type \"sdk\"".into());
            }
            servers.definitions.extend(read_definitions(
                definitions,
                "dynamic",
                None,
                &mut servers.reserved,
            )?);
        }
        Ok(servers)
    }
}

pub(super) fn read_definitions(
    definitions: &Map<String, Value>,
    source: &'static str,
    directory: Option<&Path>,
    reserved: &mut ReservedServers,
) -> Result<BTreeMap<String, Definition>, String> {
    let mut servers = BTreeMap::new();
    for (name, value) in definitions {
        if reserved_server_name(name) {
            reserved.insert((source, name.clone()));
            continue;
        }
        if !server_name(name) {
            return Err("invalid MCP server name".into());
        }
        let mut definition = Definition::new(value.clone(), source, false)?;
        if let Some(directory) = directory {
            definition.declaration = Declaration::Directory(directory.to_owned());
        }
        servers.insert(name.clone(), definition);
    }
    Ok(servers)
}
