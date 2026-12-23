use noa_code_tools::mcp;

pub(crate) fn server_name(name: &str) -> bool {
    mcp::valid_name(name) && !name.contains("__")
}

pub(crate) fn reserved_server_name(name: &str) -> bool {
    matches!(
        name,
        "workspace" | "claude-in-chrome" | "computer-use" | "Claude Preview" | "Claude Browser"
    )
}

pub(super) fn split_server_reference(reference: &str) -> Option<(&str, &str)> {
    if let Some(plugin) = reference.strip_prefix("plugin:")
        && let Some((plugin, rest)) = plugin.split_once(':')
        && let Some((server, target)) = rest.split_once(':')
        && server_name(plugin)
        && server_name(server)
    {
        let label_end = "plugin:".len() + plugin.len() + 1 + server.len();
        return Some((&reference[..label_end], target));
    }
    reference.split_once(':')
}
