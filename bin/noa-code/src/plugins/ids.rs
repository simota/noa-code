pub(super) fn component(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

pub(super) fn plugin_id(id: &str) -> Option<(&str, &str)> {
    id.split_once('@').filter(|(name, market)| {
        component(name)
            && component(market)
            && !matches!(*market, "inline" | "skills-dir" | "synced" | "builtin")
    })
}
