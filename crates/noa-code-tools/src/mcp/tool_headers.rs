use std::collections::BTreeSet;

use serde_json::Value;

const ANNOTATION: &str = "x-mcp-header";
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

#[derive(Default)]
pub(super) struct ToolHeaders(Vec<Binding>);

struct Binding {
    name: String,
    path: Vec<String>,
    kind: Primitive,
}

enum Primitive {
    String,
    Integer,
    Boolean,
}

impl ToolHeaders {
    pub(super) fn parse(schema: &Value) -> Result<Self, &'static str> {
        let mut headers = Self::default();
        headers.collect(schema, &mut Vec::new(), true)?;
        let mut names = BTreeSet::new();
        if headers.0.iter().any(|binding| !names.insert(&binding.name)) {
            return Err("x-mcp-header names must be unique (case-insensitive)");
        }
        Ok(headers)
    }

    fn collect(
        &mut self,
        schema: &Value,
        path: &mut Vec<String>,
        reachable: bool,
    ) -> Result<(), &'static str> {
        if let Some(items) = schema.as_array() {
            for item in items {
                self.collect(item, path, false)?;
            }
        }
        let Some(schema) = schema.as_object() else {
            return Ok(());
        };
        if let Some(annotation) = schema.get(ANNOTATION) {
            if !reachable || path.is_empty() {
                return Err("x-mcp-header must be on a property reachable through properties only");
            }
            let name = annotation
                .as_str()
                .filter(|name| !name.is_empty() && name.bytes().all(is_token_character))
                .ok_or("x-mcp-header must be a nonempty HTTP field-name token")?;
            let kind = match schema.get("type").and_then(Value::as_str) {
                Some("string") => Primitive::String,
                Some("integer") => Primitive::Integer,
                Some("boolean") => Primitive::Boolean,
                _ => return Err("x-mcp-header requires a string, integer, or boolean property"),
            };
            self.0.push(Binding {
                name: format!("mcp-param-{}", name.to_ascii_lowercase()),
                path: path.clone(),
                kind,
            });
        }
        for (key, value) in schema {
            match key.as_str() {
                ANNOTATION | "const" | "default" | "enum" | "examples" => {}
                "properties" | "patternProperties" | "$defs" | "definitions"
                | "dependentSchemas" | "dependencies" => {
                    if let Some(properties) = value.as_object() {
                        for (property, definition) in properties {
                            path.push(property.clone());
                            self.collect(definition, path, reachable && key == "properties")?;
                            path.pop();
                        }
                    } else {
                        self.collect(value, path, false)?;
                    }
                }
                _ => self.collect(value, path, false)?,
            }
        }
        Ok(())
    }

    pub(super) fn values(&self, arguments: &Value) -> Result<Vec<(String, String)>, &'static str> {
        let mut values = Vec::new();
        for binding in &self.0 {
            let Some(value) = binding
                .path
                .iter()
                .try_fold(arguments, |value, key| value.get(key))
                .filter(|value| !value.is_null())
            else {
                continue;
            };
            let value = match binding.kind {
                Primitive::String => value.as_str().map(str::to_owned),
                Primitive::Boolean => value.as_bool().map(|value| value.to_string()),
                Primitive::Integer => value
                    .as_f64()
                    .filter(|value| value.abs() <= MAX_SAFE_INTEGER && value.fract() == 0.0)
                    .map(|value| (value as i64).to_string()),
            }
            .ok_or("MCP tool argument for an HTTP header has an invalid type or integer range")?;
            values.push((binding.name.clone(), value));
        }
        values.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        Ok(values)
    }

    pub(super) fn schema_without_annotations(&self, schema: &Value) -> Value {
        let mut schema = schema.clone();
        for binding in &self.0 {
            let property = binding
                .path
                .iter()
                .fold(&mut schema, |schema, key| &mut schema["properties"][key]);
            property
                .as_object_mut()
                .expect("annotated schema property")
                .remove(ANNOTATION);
        }
        schema
    }
}

fn is_token_character(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_property_paths_supply_primitive_headers() {
        let schema = json!({"type":"object","properties":{
            "x-mcp-header":{"type":"string","x-mcp-header":"Label"},
            "routing":{"type":"object","properties":{
                "region/zone~":{"type":"string","x-mcp-header":"Region"},
                "number":{"type":"integer","x-mcp-header":"Index"},
                "preview":{"type":"boolean","x-mcp-header":"Preview"},
                "optional":{"type":"string","x-mcp-header":"Optional"}
            }},
            "arbitrary":{"const":{"x-mcp-header":"property value"}}
        }});
        let headers = ToolHeaders::parse(&schema).unwrap();
        let mut arguments = json!({"x-mcp-header":"", "routing":{
            "region/zone~":"東京都", "number":-9_007_199_254_740_991_i64,
            "preview":false, "optional":null
        }});
        assert_eq!(
            headers.values(&arguments).unwrap(),
            [
                ("mcp-param-index".into(), "-9007199254740991".into()),
                ("mcp-param-label".into(), "".into()),
                ("mcp-param-preview".into(), "false".into()),
                ("mcp-param-region".into(), "東京都".into()),
            ]
        );
        arguments["routing"]["number"] = json!(42.0);
        assert_eq!(headers.values(&arguments).unwrap()[0].1, "42");
        for invalid in [json!(9_007_199_254_740_992_i64), json!(1.2), json!("42")] {
            arguments["routing"]["number"] = invalid;
            assert!(headers.values(&arguments).is_err());
        }
        assert!(headers.values(&json!({"routing":null})).unwrap().is_empty());
        assert_eq!(
            headers.schema_without_annotations(&schema)["properties"]["arbitrary"],
            schema["properties"]["arbitrary"]
        );
    }

    #[test]
    fn invalid_names_types_duplicates_and_indirect_annotations_reject_the_schema() {
        let field = json!({"type":"string","x-mcp-header":"Region"});
        for schema in [
            field.clone(),
            json!({"properties":{"outer":{"items":field}}}),
            json!({"properties":{"outer":{"allOf":[field]}}}),
            json!({"properties":{"outer":{"$ref":"#/$defs/region"}},"$defs":{"region":field}}),
            json!({"properties":{"outer":{"if":{"properties":{"region":field}}}}}),
            json!({"properties":{"first":field,"second":{"type":"boolean","x-mcp-header":"REGION"}}}),
            json!({"properties":{"first":{"type":"number","x-mcp-header":"Region"}}}),
            json!({"properties":{"first":{"type":["string","null"],"x-mcp-header":"Region"}}}),
            json!({"properties":{"first":{"type":"string","x-mcp-header":""}}}),
            json!({"properties":{"first":{"type":"string","x-mcp-header":"Region\r\nAnother"}}}),
        ] {
            assert!(ToolHeaders::parse(&schema).is_err(), "{schema}");
        }
    }
}
