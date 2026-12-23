use std::borrow::Cow;
use std::io;
use std::path::Path;

use noa_code_core::ToolOutput;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::notebook::NotebookInput;
use crate::parse;
use crate::text_encoding::{uses_crlf, with_crlf};

use super::ChangeKind;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteInput {
    path: String,
    pub(super) content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditInput {
    path: String,
    old: String,
    new: String,
    #[serde(default)]
    replace_all: bool,
}

pub(super) enum ChangeInput {
    Edit(EditInput),
    Write(WriteInput),
    Notebook(NotebookInput),
}

impl ChangeInput {
    pub(super) fn parse(kind: ChangeKind, input: Value) -> Result<Self, ToolOutput> {
        match kind {
            ChangeKind::Edit => parse(input).map(Self::Edit),
            ChangeKind::Write => parse(input).map(Self::Write),
            ChangeKind::Notebook => NotebookInput::parse(input).map(Self::Notebook),
        }
    }

    pub(super) fn path(&self) -> &str {
        match self {
            Self::Edit(input) => &input.path,
            Self::Write(input) => &input.path,
            Self::Notebook(input) => &input.notebook_path,
        }
    }

    pub(super) fn content(
        self,
        path: &Path,
        original: Option<String>,
        changed_since_read: bool,
        crlf: bool,
    ) -> io::Result<(String, Option<Value>)> {
        let require_original = || original.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound));
        let input = match self {
            Self::Edit(input) => input,
            Self::Write(input) => {
                let content = if crlf && let Cow::Owned(converted) = with_crlf(&input.content) {
                    converted
                } else {
                    input.content
                };
                return Ok((content, None));
            }
            Self::Notebook(input) => {
                return input
                    .change(path, require_original()?)
                    .map(|(text, response)| (text, Some(response)));
            }
        };
        let text = require_original()?;
        let (old, new) = edit_fragments(&input.old, &input.new, crlf);
        let first = text.find(old.as_ref());
        if old.is_empty()
            || first.is_none_or(|start| {
                !input.replace_all
                    && text[text.ceil_char_boundary(start + 1)..].contains(old.as_ref())
            })
        {
            let message = if input.replace_all {
                "old text must be nonempty and occur at least once"
            } else {
                "old text must be nonempty and occur exactly once"
            };
            let message = if changed_since_read {
                format!(
                    "{message}. The file changed since it was read. Read it again before changing it."
                )
            } else {
                message.to_owned()
            };
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
        let updated = if input.replace_all {
            text.replace(old.as_ref(), &new)
        } else {
            text.replacen(old.as_ref(), &new, 1)
        };
        let patch =
            crate::edit_patch::structured_patch(&text, &updated, &old, &new, input.replace_all);
        Ok((
            updated,
            Some(json!({
                "filePath": path.to_string_lossy(),
                "oldString": input.old,
                "newString": input.new,
                "originalFile": text,
                "structuredPatch": patch,
                "userModified": false,
                "replaceAll": input.replace_all,
            })),
        ))
    }
}

fn edit_fragments<'a>(old: &'a str, new: &'a str, crlf: bool) -> (Cow<'a, str>, Cow<'a, str>) {
    if crlf {
        (with_crlf(old), with_crlf(new))
    } else {
        (Cow::Borrowed(old), Cow::Borrowed(new))
    }
}

pub fn edit_versions<'a>(
    tool: &str,
    response: &'a Value,
) -> Option<(Option<&'a str>, Cow<'a, str>)> {
    match tool {
        "write" => {
            let original = response["originalFile"].as_str();
            if original.is_none() && response["type"] != "create" {
                return None;
            }
            Some((original, Cow::Borrowed(response["content"].as_str()?)))
        }
        "edit" => {
            let original = response["originalFile"].as_str()?;
            let (old, new) = edit_fragments(
                response["oldString"].as_str()?,
                response["newString"].as_str()?,
                uses_crlf(original),
            );
            let updated = if response["replaceAll"] == true {
                original.replace(old.as_ref(), &new)
            } else {
                original.replacen(old.as_ref(), &new, 1)
            };
            Some((Some(original), Cow::Owned(updated)))
        }
        "NotebookEdit" => Some((
            Some(response["original_file"].as_str()?),
            Cow::Borrowed(response["updated_file"].as_str()?),
        )),
        _ => None,
    }
}
