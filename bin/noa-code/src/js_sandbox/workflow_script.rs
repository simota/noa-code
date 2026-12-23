use boa_engine::Source;
use boa_engine::ast::ModuleItem;
use boa_engine::ast::declaration::{Binding, Declaration, ExportDeclaration, LexicalDeclaration};
use boa_engine::ast::expression::Expression;
use boa_engine::ast::expression::literal::{LiteralKind, ObjectLiteral, PropertyDefinition};
use boa_engine::ast::property::PropertyName;
use boa_engine::ast::scope::Scope;
use boa_engine::interner::Interner;
use boa_engine::parser::Parser;
use serde_json::{Map, Number, Value};

use super::imports::{contains_import_in_module, contains_import_in_script};
use super::{ParsedWorkflow, WorkflowMeta};

pub(crate) fn parse_workflow_script(source: &str) -> Result<ParsedWorkflow, String> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn_scoped(scope, || parse_script(source))
            .map_err(|error| format!("Cannot start workflow parser: {error}"))?
            .join()
            .map_err(|_| "Workflow parser panicked".to_owned())?
    })
}

fn parse_script(source: &str) -> Result<ParsedWorkflow, String> {
    let (meta_decl, body) = split_meta_declaration(source)?;
    let mut interner = Interner::default();
    let scope = Scope::new_global();
    let module = Parser::new(Source::from_bytes(meta_decl))
        .parse_module(&scope, &mut interner)
        .map_err(|error| format!("Invalid workflow meta block: {error}"))?;
    if contains_import_in_module(&module) {
        return Err("Dynamic workflow scripts cannot load modules with import().".into());
    }
    let items = module.items().items();
    if items.len() != 1 {
        return Err("Workflow script must start with `export const meta = { ... }`.".into());
    }
    let meta = extract_meta(&items[0], &interner)?;

    let wrapped = format!("async function __workflow() {{\n{body}\n}}");
    let mut body_interner = Interner::default();
    let body_scope = Scope::new_global();
    let script = Parser::new(Source::from_bytes(&wrapped))
        .parse_script(&body_scope, &mut body_interner)
        .map_err(|error| format!("Workflow script syntax error: {error}"))?;
    if contains_import_in_script(&script) {
        return Err("Dynamic workflow scripts cannot load modules with import().".into());
    }

    Ok(ParsedWorkflow {
        meta,
        body: body.to_owned(),
    })
}

fn split_meta_declaration(source: &str) -> Result<(&str, &str), String> {
    let bytes = source.as_bytes();
    let start = skip_trivia(source, 0);
    let rest = &source[start..];
    let after_export = consume_keyword(rest, "export").ok_or_else(|| {
        "Workflow script must begin with `export const meta = { name, description }`.".to_owned()
    })?;
    let after_export_ws = skip_trivia(after_export, 0);
    let after_const =
        consume_keyword(&after_export[after_export_ws..], "const").ok_or_else(|| {
            "Workflow script must begin with `export const meta = { name, description }`."
                .to_owned()
        })?;
    let after_const_ws = skip_trivia(after_const, 0);
    let after_meta = consume_keyword(&after_const[after_const_ws..], "meta").ok_or_else(|| {
        "Workflow script must begin with `export const meta = { name, description }`.".to_owned()
    })?;
    let after_meta_ws = skip_trivia(after_meta, 0);
    let after_eq = after_meta[after_meta_ws..]
        .strip_prefix('=')
        .ok_or_else(|| "Workflow `meta` declaration must assign an object literal.".to_owned())?;
    let obj_ws = skip_trivia(after_eq, 0);
    let obj_str = &after_eq[obj_ws..];
    if !obj_str.starts_with('{') {
        return Err("Workflow `meta` must be a plain object literal.".into());
    }
    let obj_offset = source.len() - obj_str.len();
    let obj_end = scan_balanced_braces(source, obj_offset)?;
    let mut decl_end = obj_end;
    let after_obj_ws = skip_trivia(source, decl_end);
    if bytes.get(after_obj_ws) == Some(&b';') {
        decl_end = after_obj_ws + 1;
    }
    Ok((&source[start..decl_end], &source[decl_end..]))
}

fn consume_keyword<'a>(input: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = input.strip_prefix(keyword)?;
    if rest
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
    {
        return None;
    }
    Some(rest)
}

fn skip_trivia(source: &str, mut index: usize) -> usize {
    let bytes = source.as_bytes();
    while index < bytes.len() {
        if bytes[index].is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if bytes[index..].starts_with(b"//") {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            index += 2;
            while index + 1 < bytes.len() && &bytes[index..index + 2] != b"*/" {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        break;
    }
    index
}

fn scan_balanced_braces(source: &str, start: usize) -> Result<usize, String> {
    let bytes = source.as_bytes();
    let mut index = start;
    let mut depth = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < bytes.len() && &bytes[index..index + 2] != b"*/" {
                    index += 1;
                }
                if index + 1 >= bytes.len() {
                    return Err("Unterminated block comment in workflow meta.".into());
                }
                index += 2;
            }
            b'\'' | b'"' => {
                let quote = bytes[index];
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == b'\\' {
                        index += 2;
                        continue;
                    }
                    if bytes[index] == quote {
                        index += 1;
                        break;
                    }
                    index += 1;
                }
            }
            b'`' => {
                return Err("Workflow `meta` must use plain literal values.".into());
            }
            b'{' => {
                depth += 1;
                index += 1;
            }
            b'}' => {
                depth -= 1;
                index += 1;
                if depth == 0 {
                    return Ok(index);
                }
            }
            _ => {
                index += 1;
            }
        }
    }
    Err("Unterminated `meta` object literal in workflow script.".into())
}

fn extract_meta(item: &ModuleItem, interner: &Interner) -> Result<WorkflowMeta, String> {
    let ModuleItem::ExportDeclaration(export) = item else {
        return Err("Workflow script must start with `export const meta = { ... }`.".into());
    };
    let ExportDeclaration::Declaration(Declaration::Lexical(LexicalDeclaration::Const(vars))) =
        export.as_ref()
    else {
        return Err("Workflow `meta` must be declared with `export const meta = { ... }`.".into());
    };
    let list = vars.as_ref();
    if list.len() != 1 {
        return Err("Workflow `meta` export must declare only `meta`.".into());
    }
    let var = &list[0];
    let Binding::Identifier(ident) = var.binding() else {
        return Err("Workflow `meta` export must bind the identifier `meta`.".into());
    };
    let binding_name = interner.resolve_expect(ident.sym()).to_string();
    if binding_name != "meta" {
        return Err("Workflow script must start with `export const meta = { ... }`.".into());
    }
    let Some(Expression::ObjectLiteral(object)) = var.init() else {
        return Err("Workflow `meta` must be a plain object literal.".into());
    };
    let value = eval_literal_object(object, interner)?;
    let Value::Object(map) = value else {
        return Err("Workflow `meta` must be a plain object literal.".into());
    };
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Workflow `meta.name` must be a non-empty string literal.".to_owned())?
        .to_owned();
    let description = map
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "Workflow `meta.description` must be a non-empty string literal.".to_owned()
        })?
        .to_owned();
    let mut phases = Vec::new();
    if let Some(raw_phases) = map.get("phases") {
        let Some(entries) = raw_phases.as_array() else {
            return Err("Workflow `meta.phases` must be an array of string literals.".into());
        };
        for entry in entries {
            let Some(phase) = entry.as_str() else {
                return Err("Workflow `meta.phases` entries must be string literals.".into());
            };
            phases.push(phase.to_owned());
        }
    }
    Ok(WorkflowMeta {
        name,
        description,
        phases,
    })
}

fn eval_literal_object(object: &ObjectLiteral, interner: &Interner) -> Result<Value, String> {
    let mut map = Map::new();
    for property in object.properties() {
        let PropertyDefinition::Property(name, expr) = property else {
            return Err("Workflow `meta` must contain only literal key/value properties.".into());
        };
        let PropertyName::Literal(key_ident) = name else {
            return Err("Workflow `meta` cannot use computed property names.".into());
        };
        let key = interner.resolve_expect(key_ident.sym()).to_string();
        let value = eval_literal_expr(expr, interner)?;
        map.insert(key, value);
    }
    Ok(Value::Object(map))
}

fn eval_literal_expr(expr: &Expression, interner: &Interner) -> Result<Value, String> {
    match expr {
        Expression::Literal(literal) => match literal.kind() {
            LiteralKind::String(sym) => {
                Ok(Value::String(interner.resolve_expect(*sym).to_string()))
            }
            LiteralKind::Bool(value) => Ok(Value::Bool(*value)),
            LiteralKind::Null => Ok(Value::Null),
            LiteralKind::Int(value) => Ok(Value::Number(Number::from(*value))),
            LiteralKind::Num(value) => Number::from_f64(*value)
                .map(Value::Number)
                .ok_or_else(|| "Workflow `meta` cannot contain non-finite numbers.".to_owned()),
            LiteralKind::BigInt(_) => Err("Workflow `meta` cannot contain BigInt literals.".into()),
            LiteralKind::Undefined => Err("Workflow `meta` cannot contain undefined.".into()),
        },
        Expression::ArrayLiteral(array) => {
            let mut items = Vec::new();
            for item in array.as_ref() {
                let Some(expr) = item else {
                    return Err("Workflow `meta` arrays cannot contain holes.".into());
                };
                items.push(eval_literal_expr(expr, interner)?);
            }
            Ok(Value::Array(items))
        }
        Expression::ObjectLiteral(object) => eval_literal_object(object, interner),
        Expression::Parenthesized(inner) => eval_literal_expr(inner.expression(), interner),
        _ => Err("Workflow `meta` must contain only literal values.".into()),
    }
}
