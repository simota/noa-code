use super::*;

#[test]
fn workflow_schema_contradiction_checker_rejects_contradictions() {
    let valid = json!({
        "type": "object",
        "required": ["files"],
        "additionalProperties": false,
        "properties": { "files": { "type": "array", "items": { "type": "string" } } }
    });
    assert!(schema::check_schema_contradictions(&valid).is_ok());

    let forbidden_required = json!({
        "type": "object",
        "required": ["missing"],
        "additionalProperties": false,
        "properties": { "files": { "type": "string" } }
    });
    let err = schema::check_schema_contradictions(&forbidden_required).unwrap_err();
    assert!(err.contains("schema contradiction"), "{err}");
    assert!(err.contains("missing"), "{err}");

    let impossible_len = json!({ "type": "string", "minLength": 10, "maxLength": 3 });
    assert!(schema::check_schema_contradictions(&impossible_len).is_err());

    let empty_enum = json!({ "type": "string", "enum": [] });
    assert!(schema::check_schema_contradictions(&empty_enum).is_err());
}
