use noa_code_core::ToolResultPart;

use super::*;

mod compaction;
mod display;
mod session_state;
mod turns;
mod usage;
mod verification;
mod workspace_diff;

struct DisplayFixture {
    recorded: std::path::PathBuf,
    interactive: bool,
}

#[noa_code_core::async_trait]
impl ModelClient for DisplayFixture {
    async fn send(
        &self,
        request: &Request<'_>,
        show: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<noa_code_core::Response, ModelError> {
        let previous = request
            .messages
            .iter()
            .find(|message| message.role == noa_code_core::Role::Assistant);
        if let Some(previous) = previous {
            assert_eq!(
                noa_code_agent::response_text(&previous.blocks),
                "first\nsecond\n"
            );
            return Ok(noa_code_core::Response {
                blocks: Vec::new(),
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            });
        }
        show("first\nsec");
        if self.interactive {
            tokio::time::timeout(Duration::from_secs(3), async {
                while !std::fs::read_to_string(&self.recorded)
                    .is_ok_and(|text| text.ends_with('\n'))
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("hook receives a completed line while the response is still streaming");
        }
        show("ond\n");
        Ok(noa_code_core::Response {
            blocks: vec![
                Block::Text("first\nsec".into()),
                Block::Text("ond\n".into()),
            ],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        })
    }
}

struct FileToolClient;

#[noa_code_core::async_trait]
impl ModelClient for FileToolClient {
    async fn send(
        &self,
        request: &Request<'_>,
        _: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<noa_code_core::Response, ModelError> {
        let (blocks, stop) = match request.messages.last().unwrap().blocks.as_slice() {
            [Block::Text(task)] => {
                let command = task.lines().last().unwrap();
                let (name, input) = match command {
                    "read" => ("read", serde_json::json!({"path":"fixture.txt"})),
                    "read-image" => ("read", serde_json::json!({"path":"fixture.gif"})),
                    "read-large" => (
                        "read",
                        serde_json::json!({"path":"fixture.txt","allow_large":true}),
                    ),
                    "edit" => (
                        "edit",
                        serde_json::json!({"path":"fixture.txt","old":"original","new":"updated"}),
                    ),
                    _ => panic!("unexpected fixture request: {command}"),
                };
                (
                    vec![Block::ToolCall {
                        id: format!("file-{}", request.messages.len()),
                        name: name.into(),
                        input,
                    }],
                    StopReason::ToolUse,
                )
            }
            [Block::ToolResult { content, parts, .. }] => (
                vec![Block::Text(match parts.as_slice() {
                    [ToolResultPart::Image(image)] => image.base64().to_owned(),
                    [ToolResultPart::Pdf(pdf)] => pdf.base64().to_owned(),
                    _ => content.clone(),
                })],
                StopReason::EndTurn,
            ),
            blocks => panic!("unexpected fixture input: {blocks:?}"),
        };
        Ok(noa_code_core::Response {
            blocks,
            stop,
            cached_input_tokens: None,
        })
    }
}
