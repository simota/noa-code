use std::path::Path;

use oxc::allocator::Allocator;
use oxc::codegen::Codegen;
use oxc::parser::Parser;
use oxc::semantic::SemanticBuilder;
use oxc::span::SourceType;
use oxc::transformer::{TransformOptions, Transformer};

pub(super) fn transform(path: &Path, source: &str) -> Result<String, String> {
    let allocator = Allocator::default();
    let kind = if path.extension().is_some_and(|ext| ext == "tsx") {
        SourceType::tsx()
    } else {
        SourceType::ts()
    };
    let parsed = Parser::new(&allocator, source, kind).parse();
    if let Some(error) = parsed.errors.first() {
        return Err(error.to_string());
    }
    let mut program = parsed.program;
    let analysis = SemanticBuilder::new()
        .with_excess_capacity(2.0)
        .build(&program);
    if let Some(error) = analysis.errors.first() {
        return Err(error.to_string());
    }
    let mut options = TransformOptions::default();
    options.jsx.import_source = Some("claude-code".into());
    let transformed = Transformer::new(&allocator, path, &options)
        .build_with_scoping(analysis.semantic.into_scoping(), &mut program);
    if let Some(error) = transformed.errors.first() {
        return Err(error.to_string());
    }
    Ok(Codegen::new().build(&program).code)
}
