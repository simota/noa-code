use std::sync::Arc;

use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::{Approval, PermissionRules, StructuredOutput};
use serde_json::{Value, json};

const SCHEMA: &str = r#"{
    "type": "object",
    "properties": {
        "level": {"type": "string", "enum": ["low", "medium", "high", "xhigh", "max"]},
        "findings": {
            "type": "array",
            "maxItems": 32,
            "items": {
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "Repository-relative file path."},
                    "line": {"type": "integer", "minimum": -9007199254740991, "maximum": 9007199254740991},
                    "summary": {"type": "string", "description": "Describe the defect."},
                    "short_summary": {"type": "string", "maxLength": 60},
                    "failure_scenario": {"type": "string", "description": "Describe the input or state and incorrect behavior."},
                    "category": {"type": "string", "maxLength": 40},
                    "severity": {"type": "string", "enum": ["important", "pre_existing", "nit"]},
                    "verdict": {"type": "string", "enum": ["CONFIRMED", "PLAUSIBLE"]},
                    "outcome": {"type": "string", "enum": ["fixed", "skipped", "no_change_needed"]}
                },
                "required": ["file", "summary", "failure_scenario"],
                "additionalProperties": false
            }
        }
    },
    "required": ["findings"],
    "additionalProperties": false
}"#;

pub(super) struct ReportFindings {
    schema: StructuredOutput,
    rules: Arc<PermissionRules>,
    approve: Approval,
}

impl ReportFindings {
    pub(super) const NAME: &str = "ReportFindings";

    pub(super) fn new(rules: Arc<PermissionRules>, approve: Approval) -> Self {
        Self {
            schema: StructuredOutput::new(SCHEMA).expect("ReportFindings schema"),
            rules,
            approve,
        }
    }
}

#[async_trait]
impl Tool for ReportFindings {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: Self::NAME.into(),
            description: "Submit structured review findings, with an optional review effort level."
                .into(),
            input_schema: self.schema.spec().input_schema,
        }
    }

    async fn run(&self, mut input: Value, _: &ToolContext) -> ToolOutput {
        if let Err(error) =
            self.rules
                .authorize_named_tool(Self::NAME, "review findings", self.approve)
        {
            return error;
        }
        let schema = self.schema.spec().input_schema;
        let fields = &schema["properties"]["findings"]["items"]["properties"];
        if let Some(findings) = input.get_mut("findings").and_then(Value::as_array_mut) {
            for finding in findings.iter_mut().filter_map(Value::as_object_mut) {
                finding.retain(|key, _| fields.get(key).is_some());
            }
        }
        let mut validated = match self.schema.validate(input) {
            Ok(value) => value,
            Err(error) => return ToolOutput::rejected(error),
        };
        let findings = validated["findings"].take();
        let count = findings.as_array().expect("validated findings").len();
        let mut result = json!({"count":count,"findings":findings});
        if let Some(level) = validated.get("level") {
            result["level"] = level.clone();
        }
        ToolOutput::ok(result.to_string()).with_response(result)
    }
}
