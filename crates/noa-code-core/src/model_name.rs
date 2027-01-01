pub fn strip_extended_context_suffix(model: &str) -> Option<&str> {
    model
        .strip_suffix("[1m]")
        .or_else(|| model.strip_suffix("[1M]"))
}

pub fn claude_model_release(model: &str) -> Option<(&str, (u16, u16))> {
    let model = strip_extended_context_suffix(model).unwrap_or(model);
    let mut parts = model.split('-');
    if parts.next() != Some("claude") {
        return None;
    }
    let family = parts.next()?;
    let major = parts.next()?.parse().ok()?;
    let minor = parts
        .next()
        .and_then(|minor| minor.parse().ok())
        .unwrap_or(0);
    Some((family, (major, minor)))
}

#[cfg(test)]
mod tests {
    use super::claude_model_release;

    #[test]
    fn a_claude_model_name_gives_its_family_and_release() {
        for (model, expected) in [
            ("claude-opus-4-8", Some(("opus", (4, 8)))),
            ("claude-sonnet-5[1M]", Some(("sonnet", (5, 0)))),
            ("claude-haiku-4-5-20251001", Some(("haiku", (4, 5)))),
            ("claude-opus", None),
            ("claude-3-5-sonnet", Some(("3", (5, 0)))),
            ("gpt-5-4", None),
        ] {
            assert_eq!(claude_model_release(model), expected, "{model}");
        }
    }
}
