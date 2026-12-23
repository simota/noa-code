use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

use noa_code_core::Tool;
use noa_code_tools::PermissionMode;
use tokio::task::JoinSet;

use super::changes::ChangeSource;
use super::definition::ProjectBlock;
use super::server_entry::ServerEntry;
use super::{Connections, headers, oauth};

#[derive(Clone, Copy)]
pub(crate) enum SlashCommand {
    Show,
    ReconnectAll,
}

impl SlashCommand {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (command, args) = crate::tui::split_command(text.trim());
        if command != "/mcp" {
            return None;
        }
        let mut args = args.split_whitespace();
        match (args.next(), args.next(), args.next()) {
            (None, None, None) => Some(Self::Show),
            (Some("reconnect"), Some("all"), None) => Some(Self::ReconnectAll),
            _ => None,
        }
    }

    pub(crate) fn report(self, connections: &Connections) -> String {
        match self {
            Self::Show => connections.report(),
            Self::ReconnectAll => "/mcp reconnect all requires an interactive terminal.".into(),
        }
    }

    pub(crate) async fn run(
        self,
        connections: &Connections,
        rich: bool,
        interactive: bool,
    ) -> io::Result<()> {
        match self {
            Self::Show => return connections.show(rich).await,
            Self::ReconnectAll if interactive => connections.reconnect_all().await,
            Self::ReconnectAll => println!("{}", self.report(connections)),
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum MenuAction {
    Reconnect,
    Authenticate,
    ClearAuthentication,
    Toggle(bool),
    Inventory,
    Back,
}

impl Connections {
    pub fn report(&self) -> String {
        let inventory = self.inventory.read().expect("MCP servers");
        let servers = &inventory.entries;
        let mut lines = Vec::new();
        if servers.is_empty() {
            lines.push("No MCP servers configured.".into());
        }
        for (name, server) in servers {
            let name = server.definition.label(name);
            let mut line = format!("{name}  {}", server.presented_state());
            if let Some(detail) = server.presented_detail() {
                line.push_str(&format!(" · {}", crate::tui::safe_text(&detail)));
            }
            lines.push(line);
            lines.extend(
                server
                    .definition
                    .config_warnings()
                    .into_iter()
                    .map(|warning| format!("  Warning: {warning}")),
            );
            if let Some(policy) = &self.policy
                && policy.mode != PermissionMode::ReadOnly
            {
                lines.extend(
                    server
                        .model_tools(policy)
                        .filter(|tool| tool.available())
                        .map(|tool| format!("  {}", tool.name())),
                );
                if let Some(policy) = &self.policy {
                    lines.extend(
                        server
                            .cached_model_tools(policy)
                            .map(|tool| format!("  {}", tool.spec.name)),
                    );
                }
            }
            if let Some(policy) = &self.policy {
                for prompt in server.prompts(policy) {
                    let mut line = format!("  /{name}:{}", prompt.name);
                    if let Some(description) = &prompt.description {
                        line.push_str("  ");
                        line.push_str(&crate::tui::safe_text(description));
                    }
                    lines.push(line);
                }
            }
        }
        lines.extend(self.reserved_warnings());
        lines.join("\n")
    }

    fn reserved_warnings(&self) -> impl Iterator<Item = String> + '_ {
        self.reserved.iter().map(|(scope, name)| {
            format!("Warning: {name:?} is a reserved MCP server name. Skipped the {scope} configuration.")
        })
    }

    pub async fn show(&self, rich: bool) -> io::Result<()> {
        if !rich && !crate::tui::screen_reader::enabled() {
            println!("{}", self.report());
            return Ok(());
        }
        let heading = if rich {
            "MCP servers · Enter opens · Esc closes"
        } else {
            "MCP servers"
        };
        let title = std::iter::once(heading.to_owned())
            .chain(self.reserved_warnings())
            .collect::<Vec<_>>()
            .join("\n");
        let mut selected = 0;
        loop {
            let entries: Vec<_> = self
                .inventory
                .read()
                .expect("MCP servers")
                .entries
                .iter()
                .map(|(name, server)| {
                    let mut label = format!(
                        "{} · {} · {}",
                        server.definition.label(name),
                        server.presented_state(),
                        server.definition.source
                    );
                    if !server.definition.config_warnings().is_empty() {
                        label.push_str(" · configuration warnings");
                    }
                    (name.clone(), label)
                })
                .collect();
            if entries.is_empty() {
                let mut report = self.report();
                if rich {
                    report.push_str(
                        "\nAdd a server with noa-code mcp add <name> -- <command>, or start noa-code with --mcp-config <file>.",
                    );
                }
                return crate::tui::print_report(Some("MCP servers"), &report);
            }
            let options: Vec<_> = entries
                .iter()
                .map(|(_, label)| (label.as_str(), false))
                .collect();
            let Some((index, _)) =
                crate::tui::select_menu_item_at(&title, &options, false, selected)?
            else {
                return Ok(());
            };
            selected = index;
            self.manage_server(&entries[index].0, rich).await?;
        }
    }

    async fn reconnect_all(&self) {
        let mut attempts = JoinSet::new();
        {
            let mut inventory = self.inventory.write().expect("MCP servers");
            for (name, entry) in &mut inventory.entries {
                if entry.definition.sdk()
                    || entry.project_block.is_some()
                    || !matches!(
                        entry.presented_state(),
                        "failed" | "needs-auth" | "retrying"
                    )
                {
                    continue;
                }
                let label = entry.definition.label(name).to_owned();
                let attempt = self.restart_connection(name, entry, true);
                attempts.spawn(async move { (label, attempt.finish().await) });
            }
        }
        if attempts.is_empty() {
            println!("No failed MCP servers to reconnect.");
            return;
        }
        self.changes.notify_waiters();
        let count = attempts.len();
        let unit = if count == 1 { "server" } else { "servers" };
        println!("Reconnecting {count} MCP {unit}…");
        let results: BTreeMap<_, _> = attempts.join_all().await.into_iter().collect();
        for (label, result) in results {
            match result {
                Ok(()) => println!("MCP {label} · connected"),
                Err(error) => eprintln!("MCP {label} · {}", crate::tui::safe_text(&error)),
            }
        }
    }

    pub(crate) fn plugin_menu_entries(&self, root: &Path) -> Vec<(String, String)> {
        let canonical = root.canonicalize().ok();
        self.inventory
            .read()
            .expect("MCP servers")
            .entries
            .iter()
            .filter_map(|(key, entry)| {
                let plugin = entry.definition.plugin.as_ref()?;
                if plugin.root != root && canonical.as_deref() != Some(plugin.root.as_path()) {
                    return None;
                }
                let (_, name) = plugin
                    .label
                    .rsplit_once(':')
                    .expect("plugin MCP server label");
                let mut label = format!("MCP {name} · {}", entry.presented_state());
                entry.append_detail(&mut label);
                Some((key.clone(), label))
            })
            .collect()
    }

    pub(crate) async fn manage_server(&self, name: &str, rich: bool) -> io::Result<()> {
        loop {
            let server = self.get(name).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "MCP server is no longer configured",
                )
            })?;
            let label = server.definition.label(name);
            let mut title = format!(
                "{} · {} · {}",
                label,
                server.presented_state(),
                server.definition.source
            );
            server.append_detail(&mut title);
            for warning in server.definition.config_warnings() {
                title.push_str(&format!("\nWarning: {warning}"));
            }
            let mut actions = Vec::new();
            let policy = self.policy.as_ref().expect("configured MCP servers");
            let oauth =
                oauth::Target::configured(policy.config_home.as_deref(), name, &server.definition)
                    .ok();
            if server.state != "disabled"
                && server.presented_state() == "needs-auth"
                && oauth.is_some()
            {
                actions.push(("Authenticate", MenuAction::Authenticate));
            }
            if server.state == "disabled" {
                if !matches!(server.project_block, Some(ProjectBlock::Settings)) {
                    actions.push(("Enable", MenuAction::Toggle(true)));
                }
            } else {
                if !server.definition.url_placeholder() {
                    actions.push(("Reconnect", MenuAction::Reconnect));
                }
                actions.push(("Disable in this project", MenuAction::Toggle(false)));
            }
            if oauth.as_ref().is_some_and(|target| target.entry.exists()) {
                actions.push(("Clear authentication", MenuAction::ClearAuthentication));
            }
            let tools = server.tool_status(policy);
            let prompts = server.prompts(policy);
            if !tools.is_empty() || !prompts.is_empty() {
                actions.push(("View tools and prompts", MenuAction::Inventory));
            }
            actions.push(("Back", MenuAction::Back));
            let options: Vec<_> = actions.iter().map(|(label, _)| *label).collect();
            let Some(choice) = crate::plugin_menu(&title, &options, 0, rich)? else {
                return Ok(());
            };
            let change = match actions[choice].1 {
                MenuAction::Reconnect => None,
                MenuAction::Toggle(enabled) => Some(enabled),
                action @ (MenuAction::Authenticate | MenuAction::ClearAuthentication) => {
                    let result = self
                        .change_authentication(
                            name,
                            &server,
                            oauth.expect("OAuth menu target"),
                            matches!(action, MenuAction::Authenticate),
                        )
                        .await;
                    if let Err(error) = result {
                        eprintln!("MCP {label} · {}", crate::tui::safe_text(&error));
                    }
                    return Ok(());
                }
                MenuAction::Inventory => {
                    ServerEntry::show_inventory(label, rich, tools, prompts)?;
                    continue;
                }
                MenuAction::Back => return Ok(()),
            };
            let result = match self.begin_change(name, change, ChangeSource::Menu) {
                Ok(Some(attempt)) => {
                    println!("Connecting {label}…");
                    attempt.finish().await
                }
                Ok(None) => Ok(()),
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                eprintln!("MCP {label} · {}", crate::tui::safe_text(&error));
            }
            return Ok(());
        }
    }

    async fn change_authentication(
        &self,
        name: &str,
        server: &ServerEntry,
        target: oauth::Target,
        sign_in: bool,
    ) -> Result<(), String> {
        let policy = self.policy.as_ref().expect("configured MCP servers");
        let definition = &server.definition;
        let label = definition.label(name);
        let scope = headers::Scope {
            config_home: policy.config_home.as_deref(),
            trust_file: policy
                .preferences
                .as_ref()
                .map(|preferences| preferences.path.as_path()),
            warn_untrusted: true,
        };
        if sign_in {
            if !target
                .sign_in(name, definition, &policy.cwd, scope, false)
                .await?
            {
                println!("MCP server {label} did not request authentication.");
                return Ok(());
            }
            println!("Signed in to MCP server {label}.");
        } else {
            target
                .sign_out(
                    name,
                    definition,
                    &policy.cwd,
                    (server.state != "disabled").then_some(scope),
                )
                .await?;
            println!("Cleared OAuth sign-in for MCP server {label}.");
        }
        let attempt = {
            let mut inventory = self.inventory.write().expect("MCP servers");
            let Some(current) = inventory
                .entries
                .get_mut(name)
                .filter(|current| Arc::ptr_eq(&current.definition, definition))
            else {
                return Ok(());
            };
            policy.clear_cache(name, definition);
            if current.state == "disabled" {
                return Ok(());
            }
            let attempt = self.restart_connection(name, current, false);
            self.changes.notify_waiters();
            attempt
        };
        let result = attempt.finish().await;
        if !sign_in
            && self
                .get(name)
                .is_some_and(|entry| entry.presented_state() == "needs-auth")
        {
            return Ok(());
        }
        result
    }
}
