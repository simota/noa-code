use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

pub struct StructuredOutput {
    schema: Value,
    validator: jsonschema::Validator,
    wrapped: bool,
}

impl StructuredOutput {
    pub const NAME: &str = "StructuredOutput";
    pub const MISSING: &str = "No structured output matching the requested schema was provided.";

    pub fn new(schema: &str) -> Result<Self, String> {
        let schema: Value = serde_json::from_str(schema)
            .map_err(|error| format!("--json-schema is not valid JSON: {error}"))?;
        if let Some(dialect) = schema["$schema"].as_str()
            && !matches!(
                dialect.trim_end_matches('#'),
                "http://json-schema.org/draft-07/schema"
                    | "https://json-schema.org/draft-07/schema",
            )
        {
            return Err("--json-schema must use JSON Schema Draft 7".into());
        }
        jsonschema::draft7::meta::validate(&schema)
            .map_err(|error| format!("--json-schema is not a valid JSON Schema: {error}"))?;
        let validator = jsonschema::draft7::options()
            .should_validate_formats(false)
            .build(&schema)
            .map_err(|error| format!("--json-schema cannot be compiled: {error}"))?;
        let wrapped = schema["type"] != "object";
        Ok(Self {
            schema,
            validator,
            wrapped,
        })
    }

    pub fn validate(&self, input: Value) -> Result<Value, String> {
        let value = if self.wrapped {
            let Value::Object(mut wrapper) = input else {
                return Err("Submit an object containing a single value field.".into());
            };
            if wrapper.len() != 1 {
                return Err("Submit an object containing a single value field.".into());
            }
            wrapper
                .remove("value")
                .ok_or("Submit an object containing a single value field.")?
        } else {
            input
        };
        self.validator
            .validate(&value)
            .map_err(|error| error.to_string())?;
        Ok(value)
    }
}

#[async_trait]
impl Tool for StructuredOutput {
    fn spec(&self) -> ToolSpec {
        let (description, input_schema) = if self.wrapped {
            (
                format!(
                    "Return the final answer in the value field, matching this JSON Schema: {}",
                    self.schema
                ),
                json!({"type": "object", "properties": {"value": {}}, "required": ["value"], "additionalProperties": false}),
            )
        } else {
            (
                "Return the final answer matching the requested JSON Schema.".into(),
                self.schema.clone(),
            )
        };
        ToolSpec {
            name: Self::NAME.into(),
            description,
            input_schema,
        }
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        match self.validate(input) {
            Ok(_) => ToolOutput::ok("Structured output provided successfully"),
            Err(error) => ToolOutput::error(format!(
                "Structured output does not match the schema: {error}"
            )),
        }
    }

    fn final_answer(&self, input: &Value) -> Option<Value> {
        Some(if self.wrapped {
            input["value"].clone()
        } else {
            input.clone()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn validates_references_and_ignores_format_annotations() {
        let output = StructuredOutput::new(
            r##"{
            "type":"object","required":["tag"],
            "properties":{"tag":{"$ref":"#/definitions/tag"}},
            "definitions":{"tag":{"type":"string","minLength":3,"format":"email"}}
        }"##,
        )
        .unwrap();
        let cx = ToolContext { cwd: ".".into() };
        assert!(!output.run(json!({"tag":"any string"}), &cx).await.is_error);
        assert!(output.run(json!({"tag":"a"}), &cx).await.is_error);
        assert!(output.run(json!({}), &cx).await.is_error);
        assert!(StructuredOutput::new(r#"{"type":"invalid"}"#).is_err());
        assert!(StructuredOutput::new(r#"{"$ref":"file:///schema.json"}"#).is_err());
    }

    #[tokio::test]
    async fn nonobject_schema_uses_a_tool_wrapper_and_returns_the_unwrapped_value() {
        let output =
            StructuredOutput::new(r#"{"type":"array","items":{"type":"integer"}}"#).unwrap();
        let cx = ToolContext { cwd: ".".into() };
        assert_eq!(output.spec().input_schema["type"], "object");
        let input = json!({"value":[1,2]});
        assert!(!output.run(input.clone(), &cx).await.is_error);
        assert_eq!(output.final_answer(&input), Some(json!([1, 2])));
        assert!(output.run(json!({"value":[false]}), &cx).await.is_error);
    }
}
