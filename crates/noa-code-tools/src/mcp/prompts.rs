use std::io;
use std::sync::Arc;

use noa_code_core::{Block, Image};
use serde::Deserialize;
use serde_json::{Value, json};

use super::requests::AdvertisedItem;
use super::{Server, WireRequest, invalid, rpc, timeout};

pub struct Prompt {
    pub name: String,
    pub description: Option<String>,
    pub(super) definition: Arc<PromptDefinition>,
    pub(super) server: Arc<Server>,
}

#[derive(Deserialize, PartialEq)]
pub(super) struct PromptDefinition {
    pub(super) name: String,
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) arguments: Vec<PromptArgument>,
}

#[derive(Deserialize, PartialEq)]
pub(super) struct PromptArgument {
    pub(super) name: String,
    #[serde(default)]
    required: bool,
}

impl Prompt {
    pub fn argument_hint(&self) -> String {
        self.definition
            .arguments
            .iter()
            .map(|argument| {
                if argument.required {
                    format!("<{}>", argument.name)
                } else {
                    format!("[{}]", argument.name)
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub async fn get(&self, arguments: &str) -> io::Result<Vec<Block>> {
        let mut values = arguments.split_whitespace();
        let mut named = serde_json::Map::new();
        for argument in &self.definition.arguments {
            match values.next() {
                Some(value) => {
                    named.insert(argument.name.clone(), json!(value));
                }
                None if argument.required => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("Missing required MCP prompt argument: {}", argument.name),
                    ));
                }
                None => {}
            }
        }
        if values.next().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Too many MCP prompt arguments",
            ));
        }
        let params = json!({"name": self.name, "arguments": named});
        let response = rpc(self
            .server
            .request_on(
                WireRequest::new("prompts/get", params, None),
                timeout("MCP_TIMEOUT", 30_000),
                None,
                Some(AdvertisedItem::Prompt(&self.definition)),
            )
            .await?)?;
        let messages = response["messages"]
            .as_array()
            .filter(|messages| !messages.is_empty())
            .ok_or_else(|| invalid("MCP server returned no prompt messages"))?;
        let mut blocks = Vec::new();
        for message in messages {
            match message["role"].as_str() {
                Some("user") => {}
                Some("assistant") => blocks.push(Block::Text("Previous assistant example:".into())),
                _ => return Err(invalid("Invalid MCP prompt message role")),
            }
            let content = &message["content"];
            let block = match content["type"].as_str() {
                Some("text") => content["text"]
                    .as_str()
                    .map(|text| Block::Text(text.into())),
                Some("image") => image_block(content, "data"),
                Some("resource") => {
                    let resource = &content["resource"];
                    resource["text"]
                        .as_str()
                        .map(|text| Block::Text(text.into()))
                        .or_else(|| image_block(resource, "blob"))
                }
                _ => None,
            };
            blocks.push(block.ok_or_else(|| invalid("Unsupported or invalid MCP prompt content"))?);
        }
        Ok(blocks)
    }
}

pub(super) fn image_block(content: &Value, data_field: &str) -> Option<Block> {
    Image::from_base64(content["mimeType"].as_str()?, content[data_field].as_str()?)
        .map(Block::Image)
}
