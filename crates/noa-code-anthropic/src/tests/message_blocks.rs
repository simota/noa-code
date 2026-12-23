use super::*;

#[test]
fn historic_tool_use_names_are_bounded_only_in_the_anthropic_request() {
    let name = "a".repeat(200);
    let full_name = format!("{name}b");
    let raw_call = json!({"type":"tool_use","id":"raw","name":full_name,"input":{"raw":1}});
    let server_call = json!({"type":"server_tool_use","id":"server","name":"web_search","input":{"query":"keep"}});
    let message = Message {
        role: Role::Assistant,
        blocks: vec![
            Block::ToolCall {
                id: "typed".into(),
                name: full_name,
                input: json!({"typed":true}),
            },
            Block::Opaque {
                provider: noa_code_core::Provider::Anthropic,
                raw: raw_call,
            },
            Block::Opaque {
                provider: noa_code_core::Provider::Anthropic,
                raw: server_call.clone(),
            },
        ],
    };
    let saved = message.clone();
    assert_eq!(
        message_json(&message).unwrap()["content"],
        json!([
            {"type":"tool_use","id":"typed","name":name,"input":{"typed":true}},
            {"type":"tool_use","id":"raw","name":name,"input":{"raw":1}},
            server_call,
        ])
    );
    assert_eq!(message, saved);
}

#[test]
fn sends_an_inline_image_in_the_original_block_order() {
    let messages = [Message {
        role: Role::User,
        blocks: vec![
            Block::Text("before".into()),
            Block::Image(Image::from_base64("image/png", "iVBORw0KGgo=").unwrap()),
            Block::Text("after".into()),
        ],
    }];
    let client = AnthropicClient::new("k".into(), DEFAULT_BASE_URL.into());
    let body = client.body(&Request {
        system: "",
        tools: &[],
        messages: &messages,
    });
    assert_eq!(
        body["messages"],
        json!([{"role":"user","content":[
            {"type":"text","text":"before"},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}},
            {"type":"text","text":"after"},
        ]}])
    );
}

#[test]
fn sends_image_content_inside_the_matching_tool_result() {
    let message = Message {
        role: Role::User,
        blocks: vec![
            Block::ToolResult {
                call_id: "image-call".into(),
                content: "Image read".into(),
                parts: vec![ToolResultPart::Image(
                    Image::from_base64("image/png", "iVBORw0KGgo=").unwrap(),
                )],
                is_error: false,
            },
            Block::ToolResult {
                call_id: "text-call".into(),
                content: "Text read".into(),
                parts: vec![],
                is_error: false,
            },
        ],
    };
    assert_eq!(
        message_json(&message).unwrap()["content"],
        json!([
            {"type":"tool_result","tool_use_id":"image-call","is_error":false,"content":[
                {"type":"text","text":"Image read"},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}},
            ]},
            {"type":"tool_result","tool_use_id":"text-call","is_error":false,"content":"Text read"},
        ])
    );
}

#[test]
fn mcp_error_origin_does_not_change_serialized_tool_output() {
    let message = Message {
        role: Role::User,
        blocks: vec![Block::ToolResult {
            call_id: "mcp-call".into(),
            content: "Invalid fixture input".into(),
            parts: vec![ToolResultPart::McpServerError],
            is_error: true,
        }],
    };
    assert_eq!(
        message_json(&message).unwrap()["content"],
        json!([{"type":"tool_result","tool_use_id":"mcp-call","is_error":true,"content":"Invalid fixture input"}])
    );
}

#[test]
fn sends_inline_pdf_documents_inside_tool_results() {
    let pdf = noa_code_core::Pdf::from_base64("fixture.pdf".into(), "JVBERi0xLjQK").unwrap();
    let message = Message {
        role: Role::User,
        blocks: vec![Block::ToolResult {
            call_id: "pdf-call".into(),
            content: "PDF read".into(),
            parts: vec![ToolResultPart::Pdf(pdf)],
            is_error: false,
        }],
    };
    assert_eq!(
        message_json(&message).unwrap()["content"],
        json!([
            {"type":"tool_result","tool_use_id":"pdf-call","is_error":false,"content":[
                {"type":"text","text":"PDF read"},
                {"type":"document","title":"fixture.pdf","source":{"type":"base64","media_type":"application/pdf","data":"JVBERi0xLjQK"}},
            ]}
        ])
    );
}

#[test]
fn sends_a_pdf_alongside_other_user_prompt_blocks() {
    let pdf = Pdf::from_base64("fixture.pdf".into(), "JVBERi0xLjQK").unwrap();
    let message = Message {
        role: Role::User,
        blocks: vec![Block::Text("Inspect @fixture.pdf".into()), Block::Pdf(pdf)],
    };
    assert_eq!(
        message_json(&message).unwrap()["content"],
        json!([
            {"type":"text","text":"Inspect @fixture.pdf"},
            {"type":"document","title":"fixture.pdf","source":{
                "type":"base64","media_type":"application/pdf","data":"JVBERi0xLjQK",
            }},
        ])
    );
}

#[test]
fn blank_text_and_empty_replies_are_left_out_of_the_request() {
    let client = AnthropicClient::new("k".into(), DEFAULT_BASE_URL.into());
    let text = |role, text: &str| Message {
        role,
        blocks: vec![Block::Text(text.into())],
    };
    let thinking = Block::Opaque {
        provider: noa_code_core::Provider::Anthropic,
        raw: json!({"type":"thinking","thinking":"","signature":"s"}),
    };
    let messages = [
        text(Role::User, "first"),
        Message {
            role: Role::Assistant,
            blocks: Vec::new(),
        },
        text(Role::User, "second"),
        Message {
            role: Role::Assistant,
            blocks: vec![thinking.clone(), Block::Text(String::new())],
        },
        text(Role::User, "third"),
        text(Role::Assistant, " \n"),
        text(Role::User, "fourth"),
    ];
    let body = client.body(&Request {
        system: "sys",
        tools: &[],
        messages: &messages,
    });
    assert_eq!(
        body["messages"],
        json!([
            {"role":"user","content":[{"type":"text","text":"first"}]},
            {"role":"user","content":[{"type":"text","text":"second"}]},
            {"role":"assistant","content":[{"type":"thinking","thinking":"","signature":"s"}]},
            {"role":"user","content":[{"type":"text","text":"third"}]},
            {"role":"user","content":[{"type":"text","text":"fourth"}]},
        ])
    );
}
