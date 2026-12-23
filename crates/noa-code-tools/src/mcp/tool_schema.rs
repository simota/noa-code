use std::cell::OnceCell;
use std::collections::BTreeSet;

use jsonschema::{Draft, Registry, Uri, uri};
use noa_code_core::ToolSpec;
use serde_json::{Map, Value, json};

const DRAFT: &str = "https://json-schema.org/draft/2020-12/schema";
const RETRIEVAL_URI: &str = "json-schema:///";
const COMBINATORS: [(&str, &str); 3] = [
    ("allOf", "Use all of these parameter groups"),
    ("anyOf", "Use at least one of these parameter groups"),
    ("oneOf", "Use exactly one of these parameter groups"),
];

pub fn model_tool_spec(
    name: String,
    description: &str,
    schema: &Value,
) -> Result<ToolSpec, &'static str> {
    let object = schema.as_object().ok_or("input schema must be an object")?;
    let grouped = COMBINATORS.iter().any(|(key, _)| object.contains_key(*key));
    if !(schema["type"] == "object" || grouped && !object.contains_key("type")) {
        return Err("input schema must describe an object");
    }
    let empty_object = object.len() == 1 && schema["type"] == "object";
    if !empty_object
        && object.get("$schema").is_none_or(|dialect| {
            dialect
                .as_str()
                .is_none_or(|uri| uri.trim_end_matches('#') == DRAFT)
        })
        && !jsonschema::draft202012::meta::is_valid(schema)
    {
        return Err("input schema is invalid under JSON Schema draft 2020-12");
    }
    check_properties(schema)?;
    let mut input_schema = schema.clone();
    let mut description = description.to_owned();
    if grouped {
        let draft = Draft::Draft202012.detect(schema);
        let retrieval = uri::from_str(RETRIEVAL_URI).expect("schema retrieval URI");
        let base = schema_base(&retrieval, schema, draft)?;
        let references = BranchReferences {
            schema,
            base: &base,
            registry: OnceCell::new(),
        };
        let mut expansion = Expansion::default();
        let shape = flatten(schema, &base, draft, &references, &mut expansion)?;
        let object = input_schema.as_object_mut().expect("object input schema");
        for (keyword, _) in COMBINATORS {
            object.remove(keyword);
        }
        object.remove("$ref");
        object.remove("required");
        if !shape.required.is_empty() {
            object.insert("required".into(), json!(shape.required));
        }
        object.insert("properties".into(), Value::Object(shape.properties));
        object.insert("type".into(), json!("object"));
        if has_dangling_pointer(&input_schema, &input_schema) {
            return Err("input schema has an unresolved local reference after flattening");
        }
        if !expansion.scoped_properties.is_empty() {
            let projected = local_registry(&input_schema)?;
            let resolver = projected.resolver(base.clone());
            for reference in expansion.scoped_properties {
                resolver.lookup(&reference).map_err(
                    |_| "input schema has an unresolved local reference after flattening",
                )?;
            }
        }
        description = format!("{}\n\n{description}", shape.instructions.join("\n"));
    }
    Ok(ToolSpec {
        name,
        description,
        input_schema,
    })
}

fn check_properties(schema: &Value) -> Result<(), &'static str> {
    if schema["properties"].as_object().is_some_and(|properties| {
        properties.keys().any(|name| {
            !(1..=64).contains(&name.len())
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        })
    }) {
        return Err(
            "input schema property names must be 1–64 ASCII letters, digits, underscores, dots or hyphens",
        );
    }
    Ok(())
}

#[derive(Default)]
struct Shape {
    properties: Map<String, Value>,
    required: BTreeSet<String>,
    instructions: Vec<String>,
}

struct BranchReferences<'a> {
    schema: &'a Value,
    base: &'a Uri<String>,
    registry: OnceCell<Result<Registry<'a>, &'static str>>,
}

impl BranchReferences<'_> {
    fn registry(&self) -> Result<&Registry<'_>, &'static str> {
        self.registry
            .get_or_init(|| local_registry(self.schema))
            .as_ref()
            .map_err(|error| *error)
    }
}

#[derive(Default)]
struct Expansion {
    active: Vec<*const Value>,
    visited: usize,
    scoped_properties: BTreeSet<String>,
}

fn local_registry(schema: &Value) -> Result<Registry<'_>, &'static str> {
    Registry::new()
        .add(RETRIEVAL_URI, schema)
        .and_then(|registry| registry.prepare())
        .map_err(|_| "input schema has an unresolved local reference")
}

fn schema_base(
    base: &Uri<String>,
    schema: &Value,
    draft: Draft,
) -> Result<Uri<String>, &'static str> {
    let resource = draft.create_resource_ref(schema);
    let Some(id) = resource.id() else {
        return Ok(base.clone());
    };
    let mut base = uri::resolve_against(&base.borrow(), id)
        .map_err(|_| "input schema has an invalid identifier")?;
    base.set_fragment(None);
    Ok(base)
}

fn flatten(
    schema: &Value,
    base: &Uri<String>,
    draft: Draft,
    references: &BranchReferences<'_>,
    expansion: &mut Expansion,
) -> Result<Shape, &'static str> {
    let object = schema
        .as_object()
        .ok_or("input schema combinator branches must describe objects")?;
    if object.contains_key("$dynamicRef") || object.contains_key("$recursiveRef") {
        return Err("input schema combinator branches must use static references");
    }
    let mut shape = Shape::default();
    if let Some(reference) = object.get("$ref") {
        let reference = reference
            .as_str()
            .ok_or("input schema reference must be a string")?;
        if expansion.active.len() == 64 || expansion.visited == 4096 {
            return Err("input schema reference expansion limit exceeded");
        }
        let resolved = references
            .registry()?
            .resolver(base.clone())
            .lookup(reference)
            .map_err(|_| "input schema has an unresolved local reference")?;
        let (target, scope, target_draft) = resolved.into_inner();
        let identity = std::ptr::from_ref(target);
        if expansion.active.contains(&identity) {
            return Err("input schema has a circular reference in a parameter group");
        }
        expansion.visited += 1;
        expansion.active.push(identity);
        shape = flatten(
            target,
            &scope.base_uri(),
            target_draft,
            references,
            expansion,
        )?;
        expansion.active.pop();
        if matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
            return Ok(shape);
        }
    }
    if object.get("type").is_some_and(|kind| kind != "object") {
        return Err("input schema combinator branches must describe objects");
    }
    check_properties(schema)?;
    let fields = match object.get("properties") {
        Some(Value::Object(properties)) => {
            project_properties(properties, schema, base, references, expansion)?
        }
        None => Map::new(),
        Some(_) => return Err("input schema properties must be an object"),
    };
    merge_properties(&mut shape.properties, fields, "allOf");
    if let Some(required) = object.get("required") {
        shape.required.extend(
            serde_json::from_value::<BTreeSet<String>>(required.clone())
                .map_err(|_| "input schema required must contain parameter names")?,
        );
    }
    for (key, instruction) in COMBINATORS {
        let Some(branches) = object.get(key) else {
            continue;
        };
        let Value::Array(branches) = branches else {
            return Err("input schema combinators must contain an array of object schemas");
        };
        if branches.is_empty() {
            return Err("input schema combinators must contain an array of object schemas");
        }
        let intersection = key == "allOf";
        let mut group = Map::new();
        let mut labels = Vec::new();
        for branch in branches {
            let branch_draft = draft.detect(branch);
            let branch_base = schema_base(base, branch, branch_draft)?;
            let Shape {
                properties: fields,
                required: branch_required,
                instructions: branch_instructions,
            } = flatten(branch, &branch_base, branch_draft, references, expansion)?;
            let label = if branch_required.is_empty() {
                format!(
                    "{} (no required parameters)",
                    json!(fields.keys().collect::<Vec<_>>())
                )
            } else {
                json!(&branch_required).to_string()
            };
            labels.push(if branch_instructions.is_empty() {
                label
            } else {
                format!("{label} ({})", branch_instructions.join(" "))
            });
            if intersection {
                shape.required.extend(branch_required);
            }
            merge_properties(
                &mut group,
                fields,
                if intersection { "allOf" } else { "anyOf" },
            );
        }
        merge_properties(&mut shape.properties, group, "allOf");
        shape
            .instructions
            .push(format!("{instruction}: {}.", labels.join(", ")));
    }
    Ok(shape)
}

fn project_properties(
    fields: &Map<String, Value>,
    schema: &Value,
    base: &Uri<String>,
    references: &BranchReferences<'_>,
    expansion: &mut Expansion,
) -> Result<Map<String, Value>, &'static str> {
    if base == references.base || !fields.values().any(scope_sensitive) {
        return Ok(fields.clone());
    }
    let resource = references
        .registry()?
        .resolver(base.clone())
        .lookup("#")
        .map_err(|_| "input schema has an unresolved local reference")?;
    let pointer = value_pointer(resource.contents(), schema)
        .ok_or("input schema has an unresolved local reference")?;
    Ok(fields
        .iter()
        .map(|(field, property)| {
            if !scope_sensitive(property) {
                return (field.clone(), property.clone());
            }
            let mut reference = format!("{base}#");
            uri::encode_to(&format!("{pointer}/properties/{field}"), &mut reference);
            expansion.scoped_properties.insert(reference.clone());
            (field.clone(), json!({"$ref":reference}))
        })
        .collect())
}

fn value_pointer(node: &Value, target: &Value) -> Option<String> {
    if std::ptr::eq(node, target) {
        return Some(String::new());
    }
    match node {
        Value::Object(fields) => fields.iter().find_map(|(name, node)| {
            value_pointer(node, target)
                .map(|rest| format!("/{}{rest}", name.replace('~', "~0").replace('/', "~1")))
        }),
        Value::Array(items) => items.iter().enumerate().find_map(|(index, node)| {
            value_pointer(node, target).map(|rest| format!("/{index}{rest}"))
        }),
        _ => None,
    }
}

fn merge_properties(target: &mut Map<String, Value>, fields: Map<String, Value>, op: &str) {
    for (name, schema) in fields {
        match target.get_mut(&name) {
            Some(current) if *current != schema => {
                if let Some(group) = current
                    .as_object_mut()
                    .filter(|object| object.len() == 1)
                    .and_then(|object| object.get_mut(op))
                    .and_then(Value::as_array_mut)
                {
                    group.push(schema);
                } else {
                    let fields = vec![current.take(), schema];
                    *current =
                        Value::Object(Map::from_iter([(op.to_owned(), Value::Array(fields))]));
                }
            }
            Some(_) => {}
            None => {
                target.insert(name, schema);
            }
        }
    }
}

fn has_dangling_pointer(schema: &Value, node: &Value) -> bool {
    node.as_object().is_some_and(|object| {
        let schema = if object.get("$id").is_some_and(Value::is_string) {
            node
        } else {
            schema
        };
        ["$ref", "$dynamicRef"].iter().any(|key| {
            object
                .get(*key)
                .and_then(Value::as_str)
                .and_then(|reference| reference.strip_prefix('#'))
                .is_some_and(|pointer| {
                    pointer.starts_with('/')
                        && !pointer.contains('%')
                        && schema.pointer(pointer).is_none()
                })
        }) || schema_children_match(object, |child| has_dangling_pointer(schema, child))
    })
}

fn scope_sensitive(schema: &Value) -> bool {
    schema.as_object().is_some_and(|object| {
        ["$id", "id", "$ref", "$dynamicRef", "$recursiveRef"]
            .iter()
            .any(|key| object.get(*key).is_some_and(Value::is_string))
            || schema_children_match(object, scope_sensitive)
    })
}

fn schema_children_match(
    object: &Map<String, Value>,
    mut predicate: impl FnMut(&Value) -> bool,
) -> bool {
    object.iter().any(|(key, child)| match key.as_str() {
        "properties" | "patternProperties" | "$defs" | "definitions" | "dependencies"
        | "dependentSchemas" => child
            .as_object()
            .is_some_and(|map| map.values().any(&mut predicate)),
        "anyOf" | "oneOf" | "allOf" | "prefixItems" => child
            .as_array()
            .is_some_and(|items| items.iter().any(&mut predicate)),
        "items" if child.is_array() => child
            .as_array()
            .is_some_and(|items| items.iter().any(&mut predicate)),
        "items"
        | "contains"
        | "additionalProperties"
        | "additionalItems"
        | "propertyNames"
        | "unevaluatedProperties"
        | "unevaluatedItems"
        | "not"
        | "if"
        | "then"
        | "else" => predicate(child),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(schema: &Value) -> Result<ToolSpec, &'static str> {
        model_tool_spec("mcp__fixture__example".into(), "fixture", schema)
    }

    #[test]
    fn union_groups_preserve_nested_schemas_and_describe_alternative_requirements() {
        let nested = json!({"oneOf":[{"type":"integer"},{"type":"string"}]});
        let input = json!({
            "properties":{"common": &nested},
            "required":["common"],
            "anyOf":[
                {"type":"object","properties":{"account":{"type":"string"},"value":{"type":"string"}},"required":["account"]},
                {"type":"object","properties":{"team":{"type":"string"},"value":{"type":"integer"}},"required":["team"]}
            ],
            "additionalProperties":false
        });
        let spec = model(&input).unwrap();
        assert_eq!(
            spec.input_schema,
            json!({
                "type":"object",
                "properties":{"common":nested,"account":{"type":"string"},"team":{"type":"string"},
                              "value":{"anyOf":[{"type":"string"},{"type":"integer"}]}},
                "required":["common"],
                "additionalProperties":false
            })
        );
        assert_eq!(
            spec.description,
            "Use at least one of these parameter groups: [\"account\"], [\"team\"].\n\nfixture"
        );
    }

    #[test]
    fn intersections_keep_each_required_group_and_both_constraints_for_shared_properties() {
        let spec = model(&json!({
            "type":"object","required":["base"],
            "properties":{"base":{"type":"boolean"}},
            "allOf":[
                {"properties":{"left":{"type":"string"},"shared":{"type":"integer"}},"required":["left"]},
                {"properties":{"right":{"type":"string"},"shared":{"minimum":10}},"required":["right","left"]}
            ]
        })).unwrap();
        assert_eq!(
            spec.input_schema["required"],
            json!(["base", "left", "right"])
        );
        assert_eq!(
            spec.input_schema["properties"]["shared"],
            json!({"allOf":[{"type":"integer"},{"minimum":10}]})
        );
        assert!(
            spec.description
                .contains("Use all of these parameter groups")
        );
    }

    #[test]
    fn validates_the_default_dialect_and_top_level_names_only() {
        let invalid = json!({"type":"object","properties":{"value":{"type":"bogus"}}});
        assert!(model(&invalid).is_err());
        let mut other = invalid.clone();
        other["$schema"] = json!("http://json-schema.org/draft-07/schema#");
        assert_eq!(model(&other).unwrap().input_schema, other);
        other["$schema"] = json!(format!("{DRAFT}#"));
        assert!(model(&other).is_err());
        for name in [
            "".into(),
            "a".repeat(65),
            "値".into(),
            "contains space".into(),
        ] {
            let input = json!({"type":"object","properties":{(name):{}}});
            assert!(model(&input).is_err());
        }
        let nested =
            json!({"type":"object","properties":{"a.b-7_":{"properties":{"with a space":{}}}}});
        assert_eq!(model(&nested).unwrap().input_schema, nested);
    }

    #[test]
    fn rejects_missing_local_reference_targets_when_flattening() {
        let mut input = json!({
            "type":"object",
            "$defs":{"item":{"type":"string"}},
            "oneOf":[
                {"properties":{"id":{"$ref":"#/$defs/item"}},"required":["id"]},
                {"properties":{
                    "tag":{"const":{"$ref":"#/example-data"}},
                    "scoped": {
                        "$id":"nested",
                        "$defs":{"value":{"type":"boolean"}},
                        "properties":{"value":{"$ref":"#/$defs/value"}}
                    }
                },"required":["tag"]}
            ]
        });
        let spec = model(&input).unwrap();
        assert!(
            spec.description
                .contains("Use exactly one of these parameter groups")
        );
        assert_eq!(
            spec.input_schema["properties"]["id"]["$ref"],
            "#/$defs/item"
        );
        input["oneOf"][0]["properties"]["id"]["$ref"] = json!("#/oneOf/1/properties/tag");
        assert!(
            model(&input)
                .unwrap_err()
                .contains("unresolved local reference")
        );
    }

    #[test]
    fn local_references_expand_aliases_anchors_and_escaped_pointers() {
        let spec = model(&json!({
            "$defs": {
                "alias":{"$ref":"#byCode"},
                "by/code":{"$anchor":"byCode","type":"object","required":["code"],
                    "properties":{"code":{"$ref":"#/$defs/code"}}},
                "code":{"type":"string"},
                "名前":{"properties":{"name":{"type":"string"}},"required":["name"]}
            },
            "allOf":[{"$ref":"#/$defs/alias"},{"$ref":"#/$defs/by~1code"}],
            "oneOf":[{"$ref":"#/$defs/%E5%90%8D%E5%89%8D"},{
                "$ref":"#/$defs/by~1code","properties":{"kind":{"const":"code"}},"required":["kind"]
            }]
        }))
        .unwrap();
        assert_eq!(spec.input_schema["type"], "object");
        assert_eq!(spec.input_schema["required"], json!(["code"]));
        assert_eq!(
            spec.input_schema["properties"],
            json!({
                "code":{"$ref":"#/$defs/code"},"kind":{"const":"code"},"name":{"type":"string"}
            })
        );
        assert!(spec.input_schema.get("allOf").is_none());
        assert!(spec.input_schema.get("oneOf").is_none());
        assert!(spec.description.contains("[\"code\",\"kind\"]"));
        assert!(spec.description.contains("[\"name\"]"));
    }

    #[test]
    fn fields_in_embedded_resources_keep_their_original_reference_scope() {
        let spec = model(&json!({
            "$id":"https://schemas.example.test/tools/call",
            "$defs": {
                "number":{"type":"string"},
                "embedded":{"$id":"group","$defs":{"number":{"type":"integer"}},
                    "properties":{"value":{"$ref":"#/$defs/number"}},"required":["value"]},
            },
            "allOf":[{"$ref":"group"},{"$id":"inline","properties":{"marker":{"const":{"$ref":"literal"}}}}]
        }))
        .unwrap();
        assert_eq!(spec.input_schema["required"], json!(["value"]));
        assert_eq!(
            spec.input_schema["properties"]["marker"],
            json!({"const":{"$ref":"literal"}})
        );
        assert_eq!(
            spec.input_schema["properties"]["value"]["$ref"],
            "https://schemas.example.test/tools/group#/properties/value"
        );
        let validator = jsonschema::validator_for(&spec.input_schema).unwrap();
        assert!(validator.is_valid(&json!({"value":3})));
        assert!(!validator.is_valid(&json!({"value":"three"})));
    }

    #[test]
    fn older_drafts_ignore_reference_siblings_and_invalid_targets_terminate() {
        let spec = model(&json!({
            "$schema":"http://json-schema.org/draft-07/schema#",
            "definitions":{"actual":{"properties":{"key":{"type":"string"}},"required":["key"]}},
            "allOf":[{"$ref":"#/definitions/actual","properties":{"ignored":{"type":"integer"}},"required":["ignored"]}]
        })).unwrap();
        assert_eq!(
            spec.input_schema["properties"],
            json!({"key":{"type":"string"}})
        );
        assert_eq!(spec.input_schema["required"], json!(["key"]));
        let cycle = json!({"$defs":{"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/a"}},"anyOf":[{"$ref":"#/$defs/a"}]});
        assert!(model(&cycle).unwrap_err().contains("circular reference"));
        let missing = json!({"allOf":[{"$ref":"#/$defs/missing"}]});
        assert!(
            model(&missing)
                .unwrap_err()
                .contains("unresolved local reference")
        );
        let remote = json!({"allOf":[{"$ref":"https://schema.example.test/absent"}]});
        assert!(
            model(&remote)
                .unwrap_err()
                .contains("unresolved local reference")
        );
    }

    #[test]
    fn repeated_properties_in_large_unions_form_a_single_array() {
        let branches: Vec<_> = (0..1024)
            .map(|value| json!({"properties":{"value":{"const":value}}}))
            .collect();
        let spec = model(&json!({"anyOf":&branches})).unwrap();
        let flattened = spec.input_schema["properties"]["value"]["anyOf"]
            .as_array()
            .unwrap();
        assert_eq!(flattened.len(), branches.len());
        assert_eq!(flattened[0], json!({"const":0}));
        assert_eq!(flattened[1023], json!({"const":1023}));
    }
}
