use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_core::{Image, ToolOutput, ToolResultPart, decode_base64, tool_results};
use serde_json::Value;

const DEFAULT_TOKENS: usize = 25_000;
const WARNING_TOKENS: usize = 10_000;
const FOREGROUND_CHARS: usize = 50_000;
const MAX_ANNOTATED_CHARS: usize = 500_000;
const ERROR_CHARS: usize = 11_000;
const ERROR_EDGE_CHARS: usize = 5_000;
const PREVIEW_CHARS: usize = 320;
const MAX_INLINE_IMAGE_BYTES: usize = 5 * 1024 * 1024;

pub(super) struct ResultLimits {
    directory: Option<Arc<Path>>,
    max_tokens: usize,
    max_chars: Option<usize>,
}

pub(super) fn annotated_limit(value: &Value) -> Option<usize> {
    value.as_u64().filter(|&limit| limit > 0).map(|limit| {
        usize::try_from(limit)
            .unwrap_or(usize::MAX)
            .clamp(FOREGROUND_CHARS, MAX_ANNOTATED_CHARS)
    })
}

impl ResultLimits {
    pub(super) fn current(max_chars: Option<usize>) -> Self {
        Self {
            directory: tool_results::directory(),
            max_tokens: std::env::var("MAX_MCP_OUTPUT_TOKENS")
                .ok()
                .and_then(|value| value.parse().ok())
                .filter(|&tokens| tokens > 0)
                .unwrap_or(DEFAULT_TOKENS),
            max_chars,
        }
    }

    pub(super) fn tool(&self, mut value: Value, background: bool) -> ToolOutput {
        let Some(items) = value
            .get_mut("content")
            .and_then(|items| items.as_array_mut())
        else {
            return ToolOutput::error("MCP server returned an invalid tool result");
        };
        let items = std::mem::take(items);
        let is_error = value["isError"] == true;
        let mut text = Vec::new();
        let mut parts = Vec::new();
        let mut image_paths = Vec::new();
        for item in &items {
            let block_type = item["type"].as_str();
            let candidate = match block_type {
                Some("image") => Some((item, "data")),
                Some("resource") => Some((&item["resource"], "blob")),
                _ => None,
            };
            if !is_error
                && let Some((candidate, field)) = candidate
                && let Some(image) = candidate["mimeType"]
                    .as_str()
                    .and_then(|mime| Image::from_base64(mime, candidate[field].as_str()?))
                && let Some(bytes) = decode_base64(image.base64())
            {
                if let Some(directory) = &self.directory {
                    let suffix = match image.media_type() {
                        "image/jpeg" => ".jpg",
                        "image/gif" => ".gif",
                        "image/webp" => ".webp",
                        _ => ".png",
                    };
                    match save(directory, suffix, &bytes) {
                        Ok(path) => {
                            image_paths.push(format!("Original MCP image: {}", path.display()))
                        }
                        Err(error) => image_paths
                            .push(format!("Could not save the original MCP image: {error}")),
                    }
                }
                if bytes.len() <= MAX_INLINE_IMAGE_BYTES {
                    parts.push(ToolResultPart::Image(image));
                } else {
                    image_paths.push("MCP image exceeds the inline image size limit.".into());
                }
                continue;
            }
            text.push(if block_type == Some("text") {
                item["text"]
                    .as_str()
                    .map_or_else(|| item.to_string(), str::to_owned)
            } else {
                item.to_string()
            });
        }
        if let Some(structured) = value.get("structuredContent") {
            text.push(structured.to_string());
        }
        let text = text.join("\n");
        let mut result = if is_error {
            parts.push(ToolResultPart::McpServerError);
            parts.extend(output_warning(&text));
            ToolOutput {
                parts: parts.into_boxed_slice(),
                ..ToolOutput::error(if !background {
                    shorten_error(text)
                } else {
                    ToolOutput::error(text)
                        .bounded(self.max_tokens.saturating_mul(4))
                        .content
                })
            }
        } else {
            let mut result = self
                .success(
                    text,
                    None,
                    background,
                    !parts.is_empty() || !image_paths.is_empty(),
                )
                .with_response(Value::Array(items));
            parts.extend(result.parts.into_vec());
            result.parts = parts.into_boxed_slice();
            result
        };
        if !image_paths.is_empty() {
            if !result.content.is_empty() {
                result.content.push_str("\n\n");
            }
            result.content.push_str(&image_paths.join("\n"));
        }
        result
    }

    pub(super) fn success(
        &self,
        text: String,
        saved_text: Option<&str>,
        background: bool,
        image: bool,
    ) -> ToolOutput {
        let chars = text.chars().count();
        let estimated_tokens = estimated_tokens(&text);
        let warning = output_warning(&text);
        let exceeds_tokens = estimated_tokens > self.max_tokens;
        let exceeds_chars = chars > self.max_chars.unwrap_or(FOREGROUND_CHARS);
        let over_limit = if image {
            exceeds_tokens
        } else if self.max_chars.is_some() {
            exceeds_chars
        } else {
            exceeds_tokens || (!background && exceeds_chars)
        };
        let mut output = ToolOutput::ok(text);
        output.parts = warning.into_iter().collect();
        if !over_limit {
            return output;
        }
        if !image && let Some(directory) = &self.directory {
            let full_text = saved_text.unwrap_or(&output.content);
            match save(directory, ".txt", full_text.as_bytes()) {
                Ok(path) => {
                    let preview: String = full_text.chars().take(PREVIEW_CHARS).collect();
                    output.content = format!(
                        "Large MCP result saved to {} ({} bytes). Use Read with offset and limit to inspect it.\n\nPreview:\n{preview}",
                        path.display(),
                        full_text.len()
                    );
                    return output;
                }
                Err(error) => {
                    let mut parts = output.parts.into_vec();
                    parts.push(ToolResultPart::Warning(format!(
                        "Could not save the full MCP result: {error}"
                    )));
                    output.parts = parts.into_boxed_slice();
                }
            }
        }
        let character_limit = if image || background {
            usize::MAX
        } else {
            FOREGROUND_CHARS
        };
        let limit = if let Some(limit) = self.max_chars.filter(|_| !image) {
            limit
        } else {
            let bytes = self.max_tokens.saturating_mul(4).min(output.content.len());
            character_limit.min(chars.saturating_mul(bytes) / output.content.len())
        };
        output.bounded(limit)
    }
}

fn estimated_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

fn output_warning(text: &str) -> Option<ToolResultPart> {
    let tokens = estimated_tokens(text);
    (tokens > WARNING_TOKENS).then(|| {
        ToolResultPart::Warning(format!(
            "MCP output is approximately {tokens} tokens, above the 10,000-token warning threshold."
        ))
    })
}

fn shorten_error(mut text: String) -> String {
    let chars = text.chars().count();
    if chars <= ERROR_CHARS {
        return text;
    }
    let end = text
        .char_indices()
        .nth(chars - ERROR_EDGE_CHARS)
        .expect("error tail")
        .0;
    let start = text
        .char_indices()
        .nth(ERROR_EDGE_CHARS)
        .expect("error head")
        .0;
    let tail = text.split_off(end);
    text.truncate(start);
    text.push_str(&format!(
        "\n[{} characters omitted]\n",
        chars - 2 * ERROR_EDGE_CHARS
    ));
    text.push_str(&tail);
    text
}

fn save(directory: &Path, suffix: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    match DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {
            if let Some(parent) = directory
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                File::open(parent)?.sync_all()?;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "MCP tool result storage must be a private directory",
        ));
    }
    let directory = directory.canonicalize()?;
    let mut file = tempfile::Builder::new()
        .prefix("mcp-")
        .suffix(suffix)
        .tempfile_in(&directory)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    let (_, path) = file.keep()?;
    File::open(directory)?.sync_all()?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use serde_json::json;

    use super::*;

    #[test]
    fn limits_follow_the_call_mode_and_annotation() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("tool-results");
        let mut limits = ResultLimits {
            directory: Some(Arc::from(directory.as_path())),
            max_tokens: DEFAULT_TOKENS,
            max_chars: None,
        };
        let fitting = "a".repeat(FOREGROUND_CHARS);
        assert_eq!(
            limits.success(fitting.clone(), None, false, false).content,
            fitting
        );
        let result = format!("{fitting}Z");
        assert_eq!(
            limits.success(result.clone(), None, true, false).content,
            result
        );
        let saved = limits.success(result.clone(), None, false, false);
        assert!(saved.content.starts_with("Large MCP result saved to "));
        assert!(
            saved
                .parts
                .iter()
                .filter_map(ToolResultPart::warning)
                .any(|warning| warning.contains("10,000-token"))
        );
        let path = fs::read_dir(&directory)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(fs::read_to_string(&path).unwrap(), result);
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700
        );

        limits.max_tokens = 1_000;
        assert!(
            limits
                .success("a".repeat(4_001), None, false, false)
                .content
                .starts_with("Large MCP result saved to ")
        );
        limits.max_chars = annotated_limit(&json!(90_000));
        assert_eq!(
            limits.success(result.clone(), None, false, false).content,
            result
        );
        assert!(
            limits
                .success("a".repeat(90_001), None, false, false)
                .content
                .starts_with("Large MCP result saved to ")
        );
        assert_eq!(annotated_limit(&json!(750_000)), Some(500_000));
        assert_eq!(annotated_limit(&json!("750000")), None);
    }

    #[test]
    fn result_errors_preserve_unicode_edges() {
        let limits = ResultLimits {
            directory: None,
            max_tokens: DEFAULT_TOKENS,
            max_chars: None,
        };
        let head = "甲".repeat(5_000);
        let tail = "乙".repeat(5_000);
        let result = limits.tool(
            json!({
                "isError":true,
                "content":[{"type":"text","text":format!("{head}{}{tail}", "中".repeat(1_001))}]
            }),
            false,
        );
        assert_eq!(
            result.content,
            format!("{head}\n[1001 characters omitted]\n{tail}")
        );
        assert!(result.is_error);
    }

    #[test]
    fn result_directory_symlinks_do_not_receive_artifacts() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("tool-results");
        let target = tempfile::tempdir().unwrap();
        symlink(target.path(), &directory).unwrap();
        let limits = ResultLimits {
            directory: Some(Arc::from(directory.as_path())),
            max_tokens: DEFAULT_TOKENS,
            max_chars: None,
        };
        let result = limits.success("a".repeat(60_000), None, false, false);
        assert!(
            result
                .parts
                .iter()
                .filter_map(ToolResultPart::warning)
                .any(|warning| warning.contains("must be a private directory"))
        );
        assert!(fs::read_dir(target.path()).unwrap().next().is_none());
        assert!(result.content.contains("characters omitted"));
    }
}
