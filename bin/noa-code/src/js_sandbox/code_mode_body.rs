use std::ops::ControlFlow;

use boa_engine::Source;
use boa_engine::ast::declaration::Declaration;
use boa_engine::ast::expression::literal::{Literal, LiteralKind, TemplateLiteral};
use boa_engine::ast::expression::{Expression, Identifier, RegExpLiteral, TaggedTemplate};
use boa_engine::ast::scope::Scope;
use boa_engine::ast::visitor::{VisitWith, Visitor};
use boa_engine::ast::{Position, Script, Span, Spanned, Statement, StatementListItem};
use boa_engine::interner::Interner;
use boa_engine::parser::Parser;

use super::imports::contains_import_in_script;

struct SourceOffsets<'a> {
    source: &'a str,
    lines: Vec<usize>,
}

impl<'a> SourceOffsets<'a> {
    fn new(source: &'a str) -> Self {
        let mut lines = vec![0];
        let mut chars = source.char_indices().peekable();
        while let Some((index, ch)) = chars.next() {
            match ch {
                '\r' => {
                    if chars.next_if(|(_, next)| *next == '\n').is_some() {
                        lines.push(index + 2);
                    } else {
                        lines.push(index + 1);
                    }
                }
                '\n' | '\u{2028}' | '\u{2029}' => lines.push(index + ch.len_utf8()),
                _ => {}
            }
        }
        Self { source, lines }
    }

    fn byte(&self, position: Position) -> Option<usize> {
        let line = (position.line_number() as usize).checked_sub(1)?;
        let column = (position.column_number() as usize).checked_sub(1)?;
        let start = *self.lines.get(line)?;
        let rest = &self.source[start..];
        match rest.char_indices().nth(column) {
            Some((offset, _)) => Some(start + offset),
            None => (rest.chars().count() == column).then_some(self.source.len()),
        }
    }

    fn span(&self, span: Span) -> Option<(usize, usize)> {
        let start = self.byte(span.start())?;
        let end = self.byte(span.end())?;
        (start <= end).then_some((start, end))
    }
}

pub(super) fn prepare_code_mode_async_body(code: &str) -> Result<String, String> {
    let wrapped = format!("async function __code_mode() {{\n{code}\n}}");
    let mut interner = Interner::default();
    let scope = Scope::new_global();
    let script = Parser::new(Source::from_bytes(&wrapped))
        .parse_script(&scope, &mut interner)
        .map_err(|error| format!("JavaScript syntax error: {error}"))?;
    if contains_import_in_script(&script) {
        return Err("Code Mode scripts cannot load modules with import().".into());
    }
    let items = script.statements().statements();
    let Some(StatementListItem::Declaration(decl)) = items.first() else {
        return Ok(wrapped);
    };
    let Declaration::AsyncFunctionDeclaration(func) = decl.as_ref() else {
        return Ok(wrapped);
    };
    let body_items = func.body().statements();
    let Some(StatementListItem::Statement(stmt)) = body_items.last() else {
        return Ok(wrapped);
    };
    let Statement::Expression(expr) = stmt.as_ref() else {
        return Ok(wrapped);
    };
    let offsets = SourceOffsets::new(&wrapped);
    let masked = masked_source(&script, &offsets);
    let Some((start, end)) = expression_extent(expr, &offsets, &masked) else {
        return Ok(wrapped);
    };
    let mut rewritten = String::with_capacity(wrapped.len() + 12);
    rewritten.push_str(&wrapped[..start]);
    rewritten.push_str("return (");
    rewritten.push_str(&wrapped[start..end]);
    rewritten.push(')');
    rewritten.push_str(&wrapped[end..]);
    Ok(rewritten)
}

struct MaskCollector<'a> {
    offsets: &'a SourceOffsets<'a>,
    masks: Vec<(usize, usize)>,
}

impl MaskCollector<'_> {
    fn mask(&mut self, span: Span) {
        if let Some(range) = self.offsets.span(span) {
            self.masks.push(range);
        }
    }
}

impl<'ast> Visitor<'ast> for MaskCollector<'_> {
    type BreakTy = ();

    fn visit_literal(&mut self, node: &'ast Literal) -> ControlFlow<Self::BreakTy> {
        if matches!(node.kind(), LiteralKind::String(_)) {
            self.mask(node.span());
        }
        node.visit_with(self)
    }

    fn visit_template_literal(
        &mut self,
        node: &'ast TemplateLiteral,
    ) -> ControlFlow<Self::BreakTy> {
        self.mask(node.span());
        node.visit_with(self)
    }

    fn visit_tagged_template(&mut self, node: &'ast TaggedTemplate) -> ControlFlow<Self::BreakTy> {
        self.mask(node.span());
        node.visit_with(self)
    }

    fn visit_reg_exp_literal(&mut self, node: &'ast RegExpLiteral) -> ControlFlow<Self::BreakTy> {
        self.mask(node.span());
        node.visit_with(self)
    }
}

fn masked_source(script: &Script, offsets: &SourceOffsets<'_>) -> Vec<u8> {
    let mut collector = MaskCollector {
        offsets,
        masks: Vec::new(),
    };
    let _ = script.visit_with(&mut collector);
    let mut masked = offsets.source.as_bytes().to_vec();
    for (start, end) in collector.masks {
        masked[start..end].fill(b'#');
    }
    masked
}

struct ExtentCollector<'a> {
    offsets: &'a SourceOffsets<'a>,
    start: usize,
    end: usize,
}

impl ExtentCollector<'_> {
    fn include(&mut self, span: Span) {
        if let Some((start, end)) = self.offsets.span(span)
            && start < end
        {
            self.start = self.start.min(start);
            self.end = self.end.max(end);
        }
    }

    fn extent(self, masked: &[u8]) -> Option<(usize, usize)> {
        if self.start >= self.end {
            return None;
        }
        let mut depth = 0isize;
        let mut end = self.end;
        let step = |byte: u8, depth: &mut isize| match byte {
            b'(' | b'[' | b'{' => *depth += 1,
            b')' | b']' | b'}' => *depth -= 1,
            _ => {}
        };
        for byte in &masked[self.start..end] {
            step(*byte, &mut depth);
        }
        while depth > 0 && end < masked.len() {
            step(masked[end], &mut depth);
            end += 1;
        }
        (depth == 0).then_some((self.start, end))
    }
}

impl<'ast> Visitor<'ast> for ExtentCollector<'_> {
    type BreakTy = ();

    fn visit_expression(&mut self, node: &'ast Expression) -> ControlFlow<Self::BreakTy> {
        self.include(node.span());
        node.visit_with(self)
    }

    fn visit_identifier(&mut self, node: &'ast Identifier) -> ControlFlow<Self::BreakTy> {
        self.include(node.span());
        node.visit_with(self)
    }
}

fn expression_extent(
    expression: &Expression,
    offsets: &SourceOffsets<'_>,
    masked: &[u8],
) -> Option<(usize, usize)> {
    let mut collector = ExtentCollector {
        offsets,
        start: usize::MAX,
        end: 0,
    };
    let _ = collector.visit_expression(expression);
    collector.extent(masked)
}
