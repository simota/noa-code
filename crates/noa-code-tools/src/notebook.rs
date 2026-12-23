use std::fmt::Write as _;
use std::io;
use std::path::Path;

use noa_code_core::{ToolOutput, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;

use crate::parse;
use crate::text_encoding::Encoding;

const FILE_MAX_BYTES: u64 = 100 * 1024 * 1024;
const CELLS_MAX_BYTES: usize = 256 * 1024;

pub(crate) fn is_notebook(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ipynb"))
}

pub(crate) async fn read(path: &Path, file: tokio::fs::File) -> io::Result<ToolOutput> {
    let mut bytes = Vec::new();
    file.take(FILE_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > FILE_MAX_BYTES {
        return Err(invalid(
            "notebook exceeds 100 MiB; read a range of cells through the shell",
        ));
    }
    let (text, _) = Encoding::decode(bytes)?;
    let notebook: Value = serde_json::from_str(&text)?;
    let cells = notebook
        .get("cells")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("notebook has no cell array"))?;
    if serde_json::to_vec(cells)?.len() > CELLS_MAX_BYTES {
        return Err(invalid(
            "notebook cells exceed 256 KiB; read a range of cells through the shell",
        ));
    }
    let mut output = String::new();
    let mut output_chars = 0;
    let mut reported = Vec::with_capacity(cells.len());
    for (index, cell) in cells.iter().enumerate() {
        let start = output.len();
        let mut details = cell
            .as_object()
            .cloned()
            .ok_or_else(|| invalid("notebook cell is not an object"))?;
        let source = source_text(details.get("source"))?;
        let id = details
            .get("id")
            .and_then(Value::as_str)
            .map_or_else(|| format!("cell-{index}"), str::to_owned);
        let cell_type = details
            .get("cell_type")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("notebook cell has no cell_type"))?;
        writeln!(output, "[{id} {cell_type}]\n{source}").expect("string formatting");
        for item in details
            .get("outputs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let text = item
                .get("text")
                .or_else(|| item["data"].get("text/plain"))
                .or_else(|| item.get("traceback"));
            if let Some(text) = text {
                writeln!(output, "Output:\n{}", source_text(Some(text))?)
                    .expect("string formatting");
            }
            if let Some(data) = item["data"].as_object() {
                let formats = data
                    .keys()
                    .filter(|format| format.as_str() != "text/plain")
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                if !formats.is_empty() {
                    writeln!(output, "Saved output formats: {}", formats.join(", "))
                        .expect("string formatting");
                }
            }
        }
        output_chars += output[start..].chars().count();
        if output_chars > noa_code_core::TOOL_RESULT_MAX_CHARS {
            return Err(invalid(
                "notebook output exceeds the Read limit; read a range of cells through the shell",
            ));
        }
        details.insert("id".into(), json!(id));
        details.insert("source".into(), json!(source));
        reported.push(Value::Object(details));
    }
    Ok(ToolOutput::ok(output).with_response(json!({
        "type":"notebook","file":{"filePath":path,"cells":reported}
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NotebookInput {
    pub notebook_path: String,
    pub new_source: String,
    cell_id: Option<String>,
    cell_type: Option<CellType>,
    #[serde(default)]
    edit_mode: EditMode,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum CellType {
    Code,
    Markdown,
}

impl CellType {
    fn name(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Markdown => "markdown",
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum EditMode {
    #[default]
    Replace,
    Insert,
    Delete,
}

impl NotebookInput {
    pub fn spec() -> ToolSpec {
        ToolSpec {
            name: "NotebookEdit".into(),
            description: "Replace, insert, or delete a cell in a Jupyter notebook. Target the cell's ID or its zero-based cell-N index. Insertion goes after the target, or at the beginning without a target.".into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "notebook_path":{"type":"string"},
                    "new_source":{"type":"string"},
                    "cell_id":{"type":"string"},
                    "cell_type":{"type":"string","enum":["code","markdown"]},
                    "edit_mode":{"type":"string","enum":["replace","insert","delete"],"default":"replace"}
                },
                "required":["notebook_path","new_source"],"additionalProperties":false
            }),
        }
    }

    pub fn parse(input: Value) -> Result<Self, ToolOutput> {
        let args: Self = parse(input)?;
        if !is_notebook(Path::new(&args.notebook_path)) {
            return Err(ToolOutput::rejected("NotebookEdit needs a .ipynb file."));
        }
        match args.edit_mode {
            EditMode::Insert if args.cell_type.is_none() => {
                Err(ToolOutput::rejected("Insertion requires cell_type."))
            }
            EditMode::Replace | EditMode::Delete
                if args.cell_id.as_deref().is_none_or(str::is_empty) =>
            {
                Err(ToolOutput::rejected(
                    "Specify the cell_id to replace or delete.",
                ))
            }
            _ => Ok(args),
        }
    }

    pub fn change(self, path: &Path, original: String) -> io::Result<(String, Value)> {
        let mut notebook: Value = serde_json::from_str(&original)?;
        if notebook["nbformat"].as_u64() != Some(4) {
            return Err(invalid("expected a Jupyter notebook using nbformat 4"));
        }
        let has_ids = notebook["nbformat_minor"]
            .as_u64()
            .is_some_and(|minor| minor >= 5);
        let language = notebook["metadata"]["language_info"]["name"]
            .as_str()
            .or_else(|| notebook["metadata"]["kernelspec"]["language"].as_str())
            .unwrap_or("python")
            .to_owned();
        let cells = notebook["cells"]
            .as_array_mut()
            .ok_or_else(|| invalid("notebook has no cell array"))?;
        let position = self
            .cell_id
            .as_deref()
            .map(|id| cell_index(cells, id))
            .transpose()?;
        let (cell_type, cell_id, previous) = match self.edit_mode {
            EditMode::Insert => {
                let index = position.map_or(0, |index| index + 1);
                let cell_type = self
                    .cell_type
                    .expect("validated insert type")
                    .name()
                    .to_owned();
                let cell_id = if has_ids {
                    next_cell_id(cells)
                } else {
                    format!("cell-{index}")
                };
                let mut cell = Map::new();
                cell.insert("metadata".into(), json!({}));
                if has_ids {
                    cell.insert("id".into(), json!(cell_id));
                }
                update_cell(&mut cell, &cell_type, &self.new_source);
                cells.insert(index, Value::Object(cell));
                (cell_type, cell_id, None)
            }
            EditMode::Replace | EditMode::Delete => {
                let index = position.expect("validated edit target");
                let cell = cells[index]
                    .as_object_mut()
                    .ok_or_else(|| invalid("target cell is not an object"))?;
                let cell_type = cell
                    .get("cell_type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("target cell has no cell_type"))?;
                let cell_type = match (self.edit_mode, self.cell_type) {
                    (EditMode::Replace, Some(kind)) => kind.name(),
                    _ => cell_type,
                }
                .to_owned();
                let cell_id = cell
                    .get("id")
                    .and_then(Value::as_str)
                    .map_or_else(|| format!("cell-{index}"), str::to_owned);
                let previous = source_text(cell.get("source"))?;
                match self.edit_mode {
                    EditMode::Replace => update_cell(cell, &cell_type, &self.new_source),
                    EditMode::Delete => {
                        cells.remove(index);
                    }
                    EditMode::Insert => unreachable!(),
                }
                (cell_type, cell_id, Some(previous))
            }
        };
        let mut updated = serde_json::to_string_pretty(&notebook)?;
        if original.ends_with('\n') {
            updated.push('\n');
        }
        let mut result = json!({
            "new_source": self.new_source, "cell_id":cell_id, "cell_type":cell_type,
            "language":language, "edit_mode":self.edit_mode, "notebook_path":path,
            "original_file":original, "updated_file":updated
        });
        if let Some(previous) = previous {
            result["old_source"] = json!(previous);
        }
        Ok((updated, result))
    }
}

fn cell_index(cells: &[Value], id: &str) -> io::Result<usize> {
    let mut matched = cells
        .iter()
        .enumerate()
        .filter(|(_, cell)| cell["id"].as_str() == Some(id));
    if let Some((index, _)) = matched.next() {
        return if matched.next().is_none() {
            Ok(index)
        } else {
            Err(invalid("cell ID is ambiguous"))
        };
    }
    id.strip_prefix("cell-")
        .filter(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|index| index.parse::<usize>().ok())
        .filter(|&index| index < cells.len())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("cell {id:?} was not found"),
            )
        })
}

fn next_cell_id(cells: &[Value]) -> String {
    let ids: std::collections::BTreeSet<_> = cells
        .iter()
        .filter_map(|cell| cell["id"].as_str())
        .collect();
    (cells.len()..)
        .map(|index| format!("noa-cell-{index}"))
        .find(|id| !ids.contains(id.as_str()))
        .expect("a finite notebook has an unused cell ID")
}

fn source_text(source: Option<&Value>) -> io::Result<String> {
    match source {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Array(lines)) => lines
            .iter()
            .map(|line| {
                line.as_str()
                    .ok_or_else(|| invalid("cell source contains a non-string item"))
            })
            .collect(),
        _ => Err(invalid(
            "expected a string or list of strings for cell source",
        )),
    }
}

fn update_cell(cell: &mut Map<String, Value>, cell_type: &str, source: &str) {
    let text = if cell.get("source").is_some_and(Value::is_string) {
        json!(source)
    } else {
        json!(source.split_inclusive('\n').collect::<Vec<_>>())
    };
    cell.insert("source".into(), text);
    cell.insert("cell_type".into(), json!(cell_type));
    if cell_type == "code" {
        cell.insert("execution_count".into(), Value::Null);
        cell.insert("outputs".into(), json!([]));
        cell.remove("attachments");
    } else {
        cell.remove("execution_count");
        cell.remove("outputs");
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_code_core::{Tool, ToolContext, ToolDisposition};

    #[tokio::test]
    async fn read_and_notebook_edit_preserve_a_utf16le_notebook() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        let path = cwd.join("view.ipynb");
        let raw = json!({
            "nbformat":4,"nbformat_minor":4,"metadata":{},
            "cells":[{"cell_type":"markdown","source":"旧😀","metadata":{}}]
        });
        let encode = |text: &str| {
            [0xff, 0xfe]
                .into_iter()
                .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
                .collect::<Vec<_>>()
        };
        std::fs::write(&path, encode(&raw.to_string())).unwrap();
        let cx = ToolContext { cwd };
        let reader = crate::Read::default();
        let edit = crate::edit::FileChange::notebook(
            crate::PermissionMode::WorkspaceWrite,
            |_| false,
            crate::ProtectedPaths::default(),
        );
        crate::with_read_state(Some(crate::ReadState::default()), async {
            let output = reader.run(json!({"path":path}), &cx).await;
            assert!(
                output.content.contains("[cell-0 markdown]\n旧😀"),
                "{}",
                output.content
            );
            let output = edit
                .run(
                    json!({
                        "notebook_path":path,"cell_id":"cell-0","new_source":"新🐈"
                    }),
                    &cx,
                )
                .await;
            let ToolDisposition::Completed(Some(data)) = output.disposition else {
                panic!("NotebookEdit failed: {}", output.content);
            };
            assert_eq!(data["old_source"], "旧😀");
            let mut expected = raw;
            expected["cells"][0]["source"] = json!("新🐈");
            let updated = data["updated_file"].as_str().unwrap();
            assert_eq!(serde_json::from_str::<Value>(updated).unwrap(), expected);
            assert_eq!(std::fs::read(path).unwrap(), encode(updated));
        })
        .await;
    }

    #[tokio::test]
    async fn legacy_notebook_cells_can_be_inserted_after_an_index_then_deleted() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        let path = cwd.join("old.ipynb");
        let original = json!({
            "nbformat":4, "nbformat_minor":4, "metadata":{},
            "cells":[
                {"cell_type":"markdown","source":"One","metadata":{}},
                {"cell_type":"markdown","source":"Two","metadata":{}}
            ]
        });
        std::fs::write(&path, original.to_string()).unwrap();
        let tool = crate::edit::FileChange::notebook(
            crate::PermissionMode::WorkspaceWrite,
            |_| false,
            crate::ProtectedPaths::default(),
        );
        let context = ToolContext { cwd };
        let inserted = tool
            .run(
                json!({
                    "notebook_path":"old.ipynb","edit_mode":"insert","cell_type":"code",
                    "cell_id":"cell-0","new_source":"x = 1\nprint(x)"
                }),
                &context,
            )
            .await;
        assert!(!inserted.is_error, "{}", inserted.content);
        let updated: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(updated["cells"][0], original["cells"][0]);
        assert_eq!(
            updated["cells"][1],
            json!({
                "cell_type":"code","source":["x = 1\n", "print(x)"],
                "metadata":{},"outputs":[],"execution_count":null
            })
        );
        assert_eq!(updated["cells"][2], original["cells"][1]);
        let deleted = tool.run(json!({
            "notebook_path":"old.ipynb","edit_mode":"delete","cell_id":"cell-1","new_source":""
        }), &context).await;
        assert!(!deleted.is_error, "{}", deleted.content);
        let restored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(restored, original);
    }

    #[tokio::test]
    async fn read_reports_cell_ids_source_and_saved_output_as_a_notebook() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        let path = cwd.join("view.ipynb");
        let raw = json!({
            "nbformat":4,"nbformat_minor":4,"metadata":{},
            "cells":[{
                "cell_type":"code","source":["print(x)"],"metadata":{},"execution_count":2,
                "outputs":[{"output_type":"stream","name":"stdout","text":["done\n"]}]
            }]
        });
        std::fs::write(&path, raw.to_string()).unwrap();
        let output = crate::Read::default()
            .run(json!({"path":"view.ipynb"}), &ToolContext { cwd })
            .await;
        assert!(output.content.contains("[cell-0 code]\nprint(x)"));
        assert!(output.content.contains("Output:\ndone"));
        let ToolDisposition::Completed(Some(data)) = output.disposition else {
            panic!("missing notebook SDK result");
        };
        assert_eq!(data["type"], "notebook");
        assert_eq!(data["file"]["filePath"], json!(path));
        assert_eq!(data["file"]["cells"][0]["id"], "cell-0");
        assert_eq!(data["file"]["cells"][0]["source"], "print(x)");
        assert_eq!(
            data["file"]["cells"][0]["outputs"],
            raw["cells"][0]["outputs"]
        );
    }
}
