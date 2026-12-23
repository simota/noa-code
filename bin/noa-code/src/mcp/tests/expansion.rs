use crate::mcp::expansion::{covered_remote_variable, expand_environment};

#[test]
fn remote_mcp_expansion_masks_provider_tokens_and_keeps_explicit_mcp_values() {
    let expand = |text| {
        expand_environment(
            text,
            covered_remote_variable,
            false,
            |name| match name {
                "ANTHROPIC_API_KEY" | "AWS_BEARER_TOKEN_BEDROCK" => {
                    Some("synthetic-provider-value".into())
                }
                "NOA_EXAMPLE_MCP_TOKEN" => Some("synthetic-mcp-value".into()),
                "NOA_EXAMPLE_EMPTY_MCP_TOKEN" => Some(String::new()),
                _ => None,
            },
            |_| Ok(()),
        )
        .unwrap()
    };
    assert_eq!(
        expand("${ANTHROPIC_API_KEY:-fallback}${AWS_BEARER_TOKEN_BEDROCK}"),
        ""
    );
    assert_eq!(
        expand("Bearer ${NOA_EXAMPLE_MCP_TOKEN}"),
        "Bearer synthetic-mcp-value"
    );
    assert_eq!(expand("${NOA_EXAMPLE_EMPTY_MCP_TOKEN:-fallback}"), "");
}
