use serde_json::Value;

pub(crate) fn check_schema_contradictions(schema: &Value) -> Result<(), String> {
    noa_code_tools::StructuredOutput::new(&schema.to_string())
        .map_err(|error| format!("Invalid workflow agent schema: {error}"))?;
    check_node(schema, "$")
}

fn check_node(node: &Value, path: &str) -> Result<(), String> {
    let Some(obj) = node.as_object() else {
        return Ok(());
    };

    if obj.get("additionalProperties") == Some(&Value::Bool(false))
        && let Some(required) = obj.get("required").and_then(Value::as_array)
        && obj
            .get("patternProperties")
            .and_then(Value::as_object)
            .is_none_or(|map| map.is_empty())
    {
        let properties = obj.get("properties").and_then(Value::as_object);
        for key in required.iter().filter_map(Value::as_str) {
            let in_properties = properties.is_some_and(|props| props.contains_key(key));
            if !in_properties {
                return Err(format!(
                    "schema contradiction at {path}: required property `{key}` is forbidden by `additionalProperties: false`"
                ));
            }
        }
    }

    if let (Some(min), Some(max)) = (
        obj.get("minLength").and_then(Value::as_u64),
        obj.get("maxLength").and_then(Value::as_u64),
    ) && min > max
    {
        return Err(format!(
            "schema contradiction at {path}: `minLength` ({min}) exceeds `maxLength` ({max})"
        ));
    }

    if let (Some(min), Some(max)) = (
        obj.get("minItems").and_then(Value::as_u64),
        obj.get("maxItems").and_then(Value::as_u64),
    ) && min > max
    {
        return Err(format!(
            "schema contradiction at {path}: `minItems` ({min}) exceeds `maxItems` ({max})"
        ));
    }

    if let (Some(min), Some(max)) = (
        obj.get("minProperties").and_then(Value::as_u64),
        obj.get("maxProperties").and_then(Value::as_u64),
    ) && min > max
    {
        return Err(format!(
            "schema contradiction at {path}: `minProperties` ({min}) exceeds `maxProperties` ({max})"
        ));
    }

    if let (Some(min), Some(max)) = (
        obj.get("minimum").and_then(Value::as_f64),
        obj.get("maximum").and_then(Value::as_f64),
    ) && min > max
    {
        return Err(format!(
            "schema contradiction at {path}: `minimum` ({min}) exceeds `maximum` ({max})"
        ));
    }

    if let Some(variants) = obj.get("enum").and_then(Value::as_array) {
        if variants.is_empty() {
            return Err(format!(
                "schema contradiction at {path}: empty `enum` cannot match any value"
            ));
        }
        if let Some(expected_type) = obj.get("type")
            && !variants
                .iter()
                .any(|item| value_matches_type(item, expected_type))
        {
            return Err(format!(
                "schema contradiction at {path}: no `enum` entry matches declared `type`"
            ));
        }
    }

    if let (Some(constant), Some(expected_type)) = (obj.get("const"), obj.get("type"))
        && !value_matches_type(constant, expected_type)
    {
        return Err(format!(
            "schema contradiction at {path}: `const` value does not match declared `type`"
        ));
    }

    if let Some(properties) = obj.get("properties").and_then(Value::as_object) {
        for (key, child) in properties {
            check_node(child, &format!("{path}.properties.{key}"))?;
        }
    }
    if let Some(items) = obj.get("items") {
        check_node(items, &format!("{path}.items"))?;
    }
    if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
        for (idx, child) in all_of.iter().enumerate() {
            check_node(child, &format!("{path}.allOf[{idx}]"))?;
        }
    }
    Ok(())
}

fn value_matches_type(value: &Value, expected_type: &Value) -> bool {
    match expected_type {
        Value::String(name) => single_type_matches(value, name),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| single_type_matches(value, name)),
        _ => true,
    }
}

fn single_type_matches(value: &Value, name: &str) -> bool {
    match name {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "number" => value.is_number(),
        "integer" => {
            value.as_i64().is_some()
                || value.as_u64().is_some()
                || value.as_f64().is_some_and(|v| v.fract() == 0.0)
        }
        _ => true,
    }
}
