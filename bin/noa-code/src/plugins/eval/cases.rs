use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};

use noa_code_core::frontmatter::{frontmatter, structured_mapping};
use noa_code_tools::output_pattern::OutputPattern;
use serde_json::{Map, Value, json};

use super::{context, has_eval_plugin, mocks, transcript};

pub(super) struct Case {
    pub name: String,
    pub directory: PathBuf,
    pub source: &'static str,
    pub prompt: String,
    pub runs: usize,
    pub model: Option<String>,
    pub max_turns: usize,
    pub timeout: usize,
    pub plugins: Result<Vec<PathBuf>, String>,
    pub append_prompt: Option<String>,
    pub allow_tools: Vec<String>,
    pub deny_tools: Vec<String>,
    pub env: Vec<(String, String)>,
    pub graders: Vec<Grader>,
    pub mocks: Result<mocks::Servers, String>,
    pub context: Result<context::Context, String>,
}

impl Case {
    pub fn error(&self) -> Option<&String> {
        self.context
            .as_ref()
            .err()
            .or(self.plugins.as_ref().err())
            .or(self.mocks.as_ref().err())
            .or_else(|| {
                self.graders.iter().find_map(|grader| match &grader.kind {
                    GraderKind::Baseline { reference, .. } => reference.as_ref().err(),
                    _ => None,
                })
            })
    }

    pub fn resumes_history(&self) -> bool {
        self.context
            .as_ref()
            .is_ok_and(|context| !context.history.is_empty())
    }
}

pub(super) struct Grader {
    pub name: String,
    pub weight: f64,
    arm: Option<Arm>,
    pub kind: GraderKind,
    pub definition: Value,
}

pub(super) enum GraderKind {
    Regex {
        pattern: Result<OutputPattern, String>,
        expectation: Match,
        target: Target,
    },
    ToolUsed {
        tool: Tool,
        min: usize,
        max: usize,
    },
    ToolOrder(Tool, Tool),
    Llm {
        criteria: String,
        target: Target,
    },
    Baseline {
        criteria: String,
        reference: Result<String, String>,
    },
    FileExists {
        path: String,
        pattern: FileGlob,
        expected: bool,
    },
}

pub(super) enum Target {
    LastMessage,
    Trace,
    Files,
    File(PathBuf),
    MockCalls,
}

enum Arm {
    Both,
    WithOnly,
}

pub(super) enum Match {
    Contains,
    Absent,
    Count(usize),
}

pub(super) struct Tool {
    pub name: String,
    pub input: Option<OutputPattern>,
    input_match: Option<String>,
}

#[derive(Default)]
pub(super) struct LoadedCases {
    pub cases: Vec<Case>,
    pub errors: Vec<String>,
}

pub(super) struct DirectCase {
    pub directory: PathBuf,
    pub enclosing: EnclosingPlugin,
}

pub(super) enum EnclosingPlugin {
    Resolved,
    Absent,
    Refused(String),
}

pub(super) fn load(
    root: &Path,
    eval_dir: &Path,
    direct: Option<&DirectCase>,
    filter: Option<&str>,
    tags: &[String],
    load_mocks: bool,
) -> Result<LoadedCases, String> {
    let filter = filter
        .filter(|pattern| !pattern.is_empty())
        .map(|pattern| pattern.encode_utf16().collect::<Vec<_>>());
    let mut dirs = vec![direct.map_or_else(|| eval_dir.to_owned(), |case| case.directory.clone())];
    let mut loaded = LoadedCases::default();
    while let Some(dir) = dirs.pop() {
        if direct.is_some()
            || dir.join("prompt.md").symlink_metadata().is_ok()
            || dir.join("case.yaml").symlink_metadata().is_ok()
        {
            match load_case(
                root,
                &dir,
                filter.as_deref(),
                tags,
                direct.map(|case| &case.enclosing),
            ) {
                Ok(Some(mut case)) => {
                    if load_mocks {
                        case.mocks = mocks::Servers::load(eval_dir, &dir);
                    }
                    loaded.cases.push(case);
                }
                Ok(None) => {}
                Err(error) => loaded.errors.push(format!("{}: {error}", dir.display())),
            }
        } else {
            let mut children = children(&dir)?;
            children.retain(|entry| {
                !has_name_in(entry, &CASE_DIRECTORIES)
                    && entry
                        .symlink_metadata()
                        .is_ok_and(|metadata| metadata.is_dir())
            });
            dirs.extend(children.into_iter().rev());
        }
    }
    Ok(loaded)
}

fn load_case(
    root: &Path,
    dir: &Path,
    filter: Option<&[u16]>,
    tags: &[String],
    enclosing: Option<&EnclosingPlugin>,
) -> Result<Option<Case>, String> {
    let yaml = optional_text(dir, &dir.join("case.yaml"))?;
    let has_yaml = yaml.is_some();
    let mut fields = match yaml {
        Some(yaml) => structured_mapping(&yaml).ok_or("Invalid case.yaml mapping")?,
        None => Map::new(),
    };
    let markdown_text = optional_text(dir, &dir.join("prompt.md"))?;
    let (header, prompt) = markdown_text
        .as_deref()
        .map(markdown)
        .transpose()?
        .unwrap_or_default();
    let field = |key| {
        header
            .get(key)
            .or_else(|| fields.get("execution").and_then(|fields| fields.get(key)))
            .or_else(|| fields.get(key))
    };
    let name = field("name").and_then(Value::as_str).map_or_else(
        || {
            dir.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        },
        str::to_owned,
    );
    if filter.is_some_and(|pattern| !matches_case_name(pattern, &name))
        || !tags.is_empty()
            && !field("tags")
                .and_then(Value::as_array)
                .is_some_and(|case_tags| {
                    case_tags
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|tag| tags.iter().any(|filter| filter == tag))
                })
    {
        return Ok(None);
    }

    let mut graders = Vec::new();
    let mut context = None;
    let mut has_prose = markdown_text.is_some();
    if has_yaml {
        if fields.get("schema_version").and_then(Value::as_str) != Some("1.1")
            || fields.get("name").and_then(Value::as_str).is_none()
        {
            return Err("case.yaml requires schema_version: \"1.1\" and name".into());
        }
        context = fields.remove("context");
        if let Some(value) = fields.remove("graders") {
            for grader in value.as_array().ok_or("graders must be an array")? {
                let definition = grader.as_object().ok_or("Expected a grader mapping")?;
                let name = grader["name"].as_str().ok_or("A grader requires a name")?;
                graders.push(Grader::load(dir, name, definition, None)?);
            }
        }
        if let Some(execution) = fields.remove("execution") {
            fields.extend(
                execution
                    .as_object()
                    .ok_or("execution must be a mapping")?
                    .clone(),
            );
        }
    }
    if markdown_text.is_some() {
        let mut denied = strings(&fields, "disallowed_tools")?;
        denied.extend(strings(&header, "disallowed_tools")?);
        fields.extend(header);
        fields.insert("disallowed_tools".into(), Value::from(denied));
        fields.insert("prompt".into(), Value::from(prompt.trim()));
    }
    let grader_path = dir.join("graders");
    if let Ok(metadata) = grader_path.symlink_metadata() {
        if !metadata.is_dir() {
            return Err("graders must be a real directory".into());
        }
        for file in children(&grader_path)?
            .into_iter()
            .filter(|file| file.extension().is_some_and(|ext| ext == "md"))
        {
            let Some(text) = optional_text(dir, &file)? else {
                continue;
            };
            has_prose = true;
            let (definition, rubric) = markdown(&text)?;
            let name = file
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or("Invalid grader file name")?;
            graders.push(
                Grader::load(dir, name, &definition, Some(rubric.trim()))
                    .map_err(|error| format!("Grader {name}: {error}"))?,
            );
        }
    }
    if graders.is_empty() {
        return Err("The case requires at least one grader".into());
    }
    let plugins = select_plugins(root, dir, &strings(&fields, "plugins")?, enclosing)?;
    for key in fields.keys() {
        if !matches!(
            key.as_str(),
            "schema_version"
                | "name"
                | "description"
                | "tags"
                | "plugins"
                | "runs"
                | "expected_outcome"
                | "model"
                | "max_turns"
                | "timeout_seconds"
                | "allowed_tools"
                | "disallowed_tools"
                | "append_system_prompt"
                | "env"
                | "prompt"
        ) {
            return Err(format!("Unknown eval case field {key}"));
        }
    }
    let env = fields
        .get("env")
        .map(|value| {
            value
                .as_object()
                .ok_or("env must be a mapping")?
                .iter()
                .map(|(key, value)| {
                    if !key.starts_with("EVAL_")
                        || !key
                            .bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    {
                        return Err("Eval environment variable names must start with EVAL_");
                    }
                    Ok((
                        key.clone(),
                        value
                            .as_str()
                            .ok_or("Eval environment variables must be strings")?
                            .to_owned(),
                    ))
                })
                .collect::<Result<Vec<_>, &str>>()
        })
        .transpose()?
        .unwrap_or_default();
    strings(&fields, "tags")?;
    Ok(Some(Case {
        name: text(&fields, "name")?.unwrap_or(name),
        directory: dir
            .strip_prefix(root)
            .expect("case inside plugin root")
            .to_owned(),
        source: match (has_yaml, has_prose) {
            (true, true) => "mixed",
            (true, false) => "case_yaml",
            (false, _) => "prose",
        },
        prompt: text(&fields, "prompt")?
            .filter(|prompt| !prompt.trim().is_empty())
            .ok_or("The case needs a nonempty prompt")?,
        runs: integer(&fields, "runs", 3, 1, 50)?,
        model: text(&fields, "model")?,
        max_turns: integer(&fields, "max_turns", 10, 1, 200)?,
        timeout: integer(&fields, "timeout_seconds", 300, 1, 3600)?,
        plugins: Ok(plugins),
        append_prompt: text(&fields, "append_system_prompt")?,
        allow_tools: strings(&fields, "allowed_tools")?,
        deny_tools: strings(&fields, "disallowed_tools")?,
        env,
        graders,
        mocks: Ok(mocks::Servers::default()),
        context: context::Context::load(dir, context),
    }))
}

const CASE_DIRECTORIES: [&str; 3] = ["graders", "mocks", "results"];
const CASE_FILES: [&str; 2] = ["prompt.md", "case.yaml"];

pub(super) fn case_entries() -> impl Iterator<Item = &'static str> {
    CASE_FILES.into_iter().chain(CASE_DIRECTORIES)
}

fn has_name_in(path: &Path, names: &[&str]) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| names.contains(&name))
}

pub(super) fn eval_material(path: &Path, eval_dir: &Path) -> bool {
    if !path.starts_with(eval_dir) {
        return false;
    }
    CASE_FILES.iter().any(|name| path.join(name).is_file())
        || path
            .ancestors()
            .take_while(|parent| *parent != eval_dir && parent.starts_with(eval_dir))
            .any(|parent| has_name_in(parent, &CASE_DIRECTORIES))
}

fn select_plugins(
    root: &Path,
    dir: &Path,
    entries: &[String],
    enclosing: Option<&EnclosingPlugin>,
) -> Result<Vec<PathBuf>, String> {
    let candidates = if entries.is_empty() {
        let nearest = match enclosing {
            Some(EnclosingPlugin::Resolved) => Some(root),
            Some(EnclosingPlugin::Absent) => None,
            Some(EnclosingPlugin::Refused(error)) => return Err(error.clone()),
            None => dir
                .ancestors()
                .take_while(|parent| parent.starts_with(root))
                .find(|parent| has_eval_plugin(parent)),
        };
        nearest.map(Path::to_owned).into_iter().collect()
    } else {
        entries
            .iter()
            .map(|entry| {
                dir.join(entry)
                    .canonicalize()
                    .map_err(|error| format!("Cannot resolve plugins entry {entry:?}: {error}"))
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut selected = Vec::new();
    for path in candidates {
        if path == root
            && let Some(EnclosingPlugin::Refused(error)) = enclosing
        {
            return Err(error.clone());
        }
        if !path.starts_with(root) {
            return Err(format!(
                "Plugin {} is outside the eval target {}",
                path.display(),
                root.display()
            ));
        }
        if !path.is_dir() || !has_eval_plugin(&path) {
            return Err(format!(
                "Expected a plugin manifest or SKILL.md in {}",
                path.display()
            ));
        }
        if !selected.contains(&path) {
            selected.push(path);
        }
    }
    Ok(selected)
}

impl Grader {
    fn load(
        dir: &Path,
        name: &str,
        fields: &Map<String, Value>,
        rubric: Option<&str>,
    ) -> Result<Self, String> {
        let kind_name = fields
            .get("type")
            .and_then(Value::as_str)
            .ok_or("Missing grader type")?;
        let (kind, mut config) = match kind_name {
            "regex" => {
                let source = text(fields, "pattern")?.ok_or("regex grader requires pattern")?;
                let flags = text(fields, "flags")?.unwrap_or_default();
                const FLAGS: &[u8] = b"dgimsu";
                if !flags.bytes().all(|flag| FLAGS.contains(&flag)) {
                    return Err("Unsupported grader regex flags".into());
                }
                let pattern = if FLAGS
                    .iter()
                    .any(|flag| flags.bytes().filter(|ch| ch == flag).count() > 1)
                {
                    Err("Invalid flags supplied to RegExp constructor.".into())
                } else {
                    let active_flags: String =
                        "ims".chars().filter(|flag| flags.contains(*flag)).collect();
                    OutputPattern::new(&format!("(?{active_flags}:{source})"))
                        .map_err(|error| format!("Invalid regular expression: {error}"))
                };
                let mode = text(fields, "match")?.unwrap_or_else(|| "contains".into());
                let expectation = match mode.as_str() {
                    "contains" => Match::Contains,
                    "not_contains" => Match::Absent,
                    mode => Match::Count(
                        mode.strip_prefix("count:")
                            .and_then(|count| count.parse().ok())
                            .ok_or("Invalid regex match mode")?,
                    ),
                };
                let target = Target::load(fields.get("target"))?;
                let config =
                    json!({"target":target.config(),"pattern":source,"flags":flags,"match":mode});
                (
                    GraderKind::Regex {
                        pattern,
                        expectation,
                        target,
                    },
                    config,
                )
            }
            "tool_used" => {
                let min = integer(fields, "min", 1, 0, usize::MAX)?;
                let max = integer(fields, "max", usize::MAX, min, usize::MAX)?;
                let tool = Tool::mapping(fields)?;
                let mut config = tool.config();
                if fields.contains_key("min") {
                    config["min"] = json!(min);
                }
                if fields.contains_key("max") {
                    config["max"] = json!(max);
                }
                (GraderKind::ToolUsed { tool, min, max }, config)
            }
            "tool_order" => {
                let before = Tool::load(fields.get("before"))?;
                let after = Tool::load(fields.get("after"))?;
                let config = json!({"before":before.config(),"after":after.config()});
                (GraderKind::ToolOrder(before, after), config)
            }
            "file_exists" => {
                let path = text(fields, "path")?.ok_or("file_exists requires path")?;
                let expected = fields
                    .get("exists")
                    .map(|value| value.as_bool().ok_or("exists must be boolean"))
                    .transpose()?
                    .unwrap_or(true);
                let pattern = FileGlob::new(inside_workspace(&path)?)?;
                let config = json!({"path":path,"exists":expected});
                (
                    GraderKind::FileExists {
                        path,
                        pattern,
                        expected,
                    },
                    config,
                )
            }
            "llm" => {
                let criteria =
                    grading_criteria(rubric, fields)?.ok_or("llm grader requires criteria")?;
                let target = Target::load(fields.get("focus"))?;
                let config = json!({"criteria":criteria,"focus":target.config()});
                (GraderKind::Llm { criteria, target }, config)
            }
            "baseline" => {
                let path = text(fields, "baseline_file")?
                    .ok_or("baseline grader requires baseline_file")?;
                let reference = transcript::read(dir, &path).map(|rows| {
                    let rows: Vec<_> = rows.iter().map(Value::to_string).collect();
                    transcript::excerpt(rows.iter().map(String::as_str))
                });
                let criteria =
                    grading_criteria(rubric, fields)?.ok_or("baseline grader requires criteria")?;
                let config = json!({"baseline_file":path,"criteria":criteria});
                (
                    GraderKind::Baseline {
                        criteria,
                        reference,
                    },
                    config,
                )
            }
            kind => return Err(format!("Unsupported grader type {kind}")),
        };
        let weight = fields
            .get("weight")
            .map(|value| {
                value
                    .as_f64()
                    .filter(|v| *v > 0.0 && v.is_finite())
                    .ok_or("The grader weight must be positive")
            })
            .transpose()?
            .unwrap_or(1.0);
        let arm = match text(fields, "arm")?.as_deref() {
            Some("with-only") => Some(Arm::WithOnly),
            Some("both") => Some(Arm::Both),
            None => None,
            _ => return Err("Invalid grader arm".into()),
        };
        if let Some(arm) = &arm {
            config["arm"] = json!(match arm {
                Arm::WithOnly => "with-only",
                Arm::Both => "both",
            });
        }
        let mut definition = json!({"name":name,"type":kind_name,"weight":weight,"config":config});
        if let Some(markdown) = rubric.filter(|markdown| !markdown.is_empty()) {
            definition["graderMarkdown"] = json!(markdown);
        }
        Ok(Self {
            name: name.into(),
            weight,
            arm,
            kind,
            definition,
        })
    }

    pub fn with_only(&self, plugin_mocks: bool) -> bool {
        match self.arm {
            Some(Arm::WithOnly) => true,
            Some(Arm::Both) => false,
            None => match &self.kind {
                GraderKind::ToolUsed { tool, .. } => tool.name.eq_ignore_ascii_case("skill"),
                GraderKind::Regex { target, .. } | GraderKind::Llm { target, .. } => {
                    plugin_mocks && matches!(target, Target::MockCalls)
                }
                _ => false,
            },
        }
    }
}

impl Target {
    pub fn label(&self) -> String {
        match self {
            Self::LastMessage => "last_message".into(),
            Self::Trace => "trace".into(),
            Self::Files => "files".into(),
            Self::File(path) => format!("file {}", path.display()),
            Self::MockCalls => "mock_calls".into(),
        }
    }

    fn config(&self) -> Value {
        match self {
            Self::File(path) => json!({"source":"file","path":path}),
            _ => json!(self.label()),
        }
    }

    fn load(target: Option<&Value>) -> Result<Self, String> {
        match target {
            None => Ok(Self::LastMessage),
            Some(Value::String(text)) if text == "last_message" => Ok(Self::LastMessage),
            Some(Value::String(text)) if text == "trace" => Ok(Self::Trace),
            Some(Value::String(text)) if text == "files" => Ok(Self::Files),
            Some(Value::String(text)) if text == "mock_calls" => Ok(Self::MockCalls),
            Some(object) if object["source"] == "file" => {
                let path = object["path"]
                    .as_str()
                    .ok_or("A file target requires a path")?;
                inside_workspace(path)?;
                Ok(Self::File(PathBuf::from(path)))
            }
            _ => Err("Unsupported grader target".into()),
        }
    }
}

impl Tool {
    fn load(value: Option<&Value>) -> Result<Self, String> {
        match value {
            Some(Value::String(name)) => Ok(Self {
                name: name.clone(),
                input: None,
                input_match: None,
            }),
            Some(Value::Object(fields)) => Self::mapping(fields),
            _ => Err("Expected a tool name or mapping".into()),
        }
    }
    fn mapping(fields: &Map<String, Value>) -> Result<Self, String> {
        let input_match = text(fields, "input_match")?;
        let input = input_match.as_deref().map(regex).transpose()?;
        Ok(Self {
            name: text(fields, "tool")?.ok_or("Missing grader tool name")?,
            input,
            input_match,
        })
    }

    fn config(&self) -> Value {
        let mut config = json!({"tool":self.name});
        if let Some(pattern) = &self.input_match {
            config["input_match"] = json!(pattern);
        }
        config
    }
}

pub(super) fn markdown(text: &str) -> Result<(Map<String, Value>, &str), String> {
    let text = text.trim_start_matches('\u{feff}');
    if let Some((header, body)) = frontmatter(text) {
        Ok((
            structured_mapping(header).ok_or("Invalid YAML frontmatter")?,
            body,
        ))
    } else if text.starts_with("---\n") || text.starts_with("---\r\n") {
        Err("Unclosed YAML frontmatter".into())
    } else {
        Ok((Map::new(), text))
    }
}

fn grading_criteria(
    rubric: Option<&str>,
    fields: &Map<String, Value>,
) -> Result<Option<String>, String> {
    let field = text(fields, "criteria")?;
    Ok(rubric
        .map(str::to_owned)
        .into_iter()
        .chain(field)
        .find(|criteria| !criteria.trim().is_empty()))
}

fn inside_workspace(path: &str) -> Result<&str, String> {
    use std::path::Component;
    let mut relative = path;
    while let Some(rest) = relative.strip_prefix("./") {
        relative = rest.trim_start_matches('/');
    }
    if relative.is_empty()
        || Path::new(relative)
            .components()
            .any(|part| !matches!(part, Component::CurDir | Component::Normal(_)))
    {
        return Err("Grader file paths must be relative to the run workspace".into());
    }
    Ok(relative)
}

fn text(fields: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    fields
        .get(key)
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{key} must be a string"))
        })
        .transpose()
}

fn strings(fields: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    fields
        .get(key)
        .map(|value| {
            value
                .as_array()
                .ok_or_else(|| format!("{key} must be an array"))?
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| format!("{key} must contain strings"))
                })
                .collect()
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

fn integer(
    fields: &Map<String, Value>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, String> {
    fields
        .get(key)
        .map(|value| {
            value
                .as_u64()
                .and_then(|number| usize::try_from(number).ok())
                .filter(|number| (min..=max).contains(number))
                .ok_or_else(|| format!("{key} must be an integer between {min} and {max}"))
        })
        .transpose()
        .map(|value| value.unwrap_or(default))
}

pub(super) fn children(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = || -> std::io::Result<Vec<PathBuf>> {
        let mut result = fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        result.sort();
        Ok(result)
    };
    entries().map_err(|error| format!("Cannot list {}: {error}", dir.display()))
}

pub(super) fn optional_text(root: &Path, path: &Path) -> Result<Option<String>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!("Expected a regular file at {}", path.display()));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot inspect {}: {error}", path.display())),
    }
    let bytes = crate::settings::read_file(path, Some(root))
        .map_err(|error| format!("Cannot read {}: {error}", path.display()))?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("Expected UTF-8 in {}", path.display()))
}

fn regex(pattern: &str) -> Result<OutputPattern, String> {
    OutputPattern::new(pattern).map_err(|error| format!("Invalid grader regex: {error}"))
}

fn matches_case_name(mut pattern: &[u16], name: &str) -> bool {
    const STAR: u16 = b'*' as u16;
    const QUESTION: u16 = b'?' as u16;

    let unit_matches_wildcard = |unit| !matches!(unit, 0x000a | 0x000d | 0x2028 | 0x2029);
    let units: Vec<_> = name.encode_utf16().collect();
    let mut name = units.as_slice();
    let mut last_star = None;
    while let Some((&unit, rest)) = name.split_first() {
        match pattern {
            [STAR, tail @ ..] => {
                last_star = Some((tail, name));
                pattern = tail;
            }
            [expected, tail @ ..]
                if (*expected == QUESTION && unit_matches_wildcard(unit))
                    || (*expected != QUESTION && *expected == unit) =>
            {
                pattern = tail;
                name = rest;
            }
            _ => {
                let Some((tail, [matched, remaining @ ..])) = last_star else {
                    return false;
                };
                if !unit_matches_wildcard(*matched) {
                    return false;
                }
                last_star = Some((tail, remaining));
                pattern = tail;
                name = remaining;
            }
        }
    }
    pattern.iter().all(|&unit| unit == STAR)
}

pub(super) struct FileGlob(OutputPattern);

impl FileGlob {
    fn new(pattern: &str) -> Result<Self, String> {
        const WILDCARD: &str = r"[^\n\r\u{2028}\u{2029}]";
        let mut expression = String::from("\\A");
        let pattern = utf16_as_scalars(pattern);
        let mut chars = pattern.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '*' if chars.next_if_eq(&'*').is_some() => {
                    if chars.next_if_eq(&'/').is_some() {
                        expression.push_str("(?:");
                        expression.push_str(WILDCARD);
                        expression.push_str("*/)?");
                    } else {
                        expression.push_str(WILDCARD);
                        expression.push('*');
                    }
                }
                '*' => expression.push_str("[^/]*"),
                '?' => expression.push_str(WILDCARD),
                literal => {
                    if "\\.^$|()[]{}+".contains(literal) {
                        expression.push('\\');
                    }
                    expression.push(literal);
                }
            }
        }
        expression.push_str("\\z");
        regex(&expression).map(Self)
    }

    pub fn matches(&self, path: &str) -> bool {
        self.0.matches(&utf16_as_scalars(path)).next().is_some()
    }
}

fn utf16_as_scalars(text: &str) -> Cow<'_, str> {
    if text.chars().all(|ch| ch.len_utf16() == 1) {
        return Cow::Borrowed(text);
    }
    let scalars = text.encode_utf16().map(|unit| {
        let unit = u32::from(unit);
        let scalar = match unit {
            0xd800..=0xdfff => 0x10000 + (unit - 0xd800),
            _ => unit,
        };
        char::from_u32(scalar).expect("mapped UTF-16 code unit")
    });
    Cow::Owned(scalars.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_rubric_falls_back_to_the_criteria_field() {
        let fields = json!({"criteria":"Check the answer."});
        let fields = fields.as_object().unwrap();
        for (rubric, expected) in [
            (None, "Check the answer."),
            (Some("\n"), "Check the answer."),
            (Some("Body"), "Body"),
        ] {
            assert_eq!(
                grading_criteria(rubric, fields).unwrap().as_deref(),
                Some(expected)
            );
        }
        assert_eq!(grading_criteria(Some(" "), &Map::new()).unwrap(), None);
    }

    #[test]
    fn grader_paths_drop_a_leading_dot_and_stay_in_the_workspace() {
        for path in ["report.txt", "./report.txt", "././report.txt"] {
            assert_eq!(inside_workspace(path).unwrap(), "report.txt");
        }
        for path in ["", "./", "../report.txt", "/report.txt", "a/../../b"] {
            assert!(inside_workspace(path).is_err(), "{path}");
        }
    }

    #[test]
    fn an_unclosed_header_is_reported_after_a_byte_order_mark() {
        for mark in ["", "\u{feff}"] {
            assert!(markdown(&format!("{mark}---\nmax_turns: 3\nDo it")).is_err());
        }
    }
}
