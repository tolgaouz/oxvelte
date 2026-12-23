//! Uniform access to the pieces of an attribute value, whichever way it was written
//! (`a=b`, `a={b}`, `a="{b}"`, `a="b {c}"`).

use crate::ast::{Attribute, AttributeValue, Element};
use crate::linter::Fix;
use oxc::ast::ast::Expression;
use oxc::span::{GetSpan, Span};

/// Length of the `void (` wrapper template expressions are parsed in.
const WRAPPER_LEN: u32 = 6;

/// A template expression, without the parentheses around it, and where it sits in the file.
#[derive(Clone, Copy)]
pub(super) struct TemplateExpression<'a> {
    pub(super) ast: &'a Expression<'a>,
    text_start: u32,
}

impl<'a> TemplateExpression<'a> {
    pub(super) fn new(source: &str, text_span: Span, ast: &'a Expression<'a>) -> Self {
        let text = text_span.source_text(source);
        Self {
            ast: ast.without_parentheses(),
            text_start: text_span.start + (text.len() - text.trim_start().len()) as u32,
        }
    }

    /// Convert the span of a node inside this expression to a file span.
    pub(super) fn file_span(&self, node: Span) -> Span {
        Span::new(
            self.text_start + node.start - WRAPPER_LEN,
            self.text_start + node.end - WRAPPER_LEN,
        )
    }

    pub(super) fn span(&self) -> Span {
        self.file_span(self.ast.span())
    }

    pub(super) fn identifier_name(&self) -> Option<&'a str> {
        match self.ast {
            Expression::Identifier(id) => Some(id.name.as_str()),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ValuePart<'a> {
    Literal(Span),
    Mustache {
        span: Span,
        /// `None` when the expression doesn't parse.
        expression: Option<TemplateExpression<'a>>,
    },
}

impl ValuePart<'_> {
    pub(super) fn span(&self) -> Span {
        match self {
            Self::Literal(span) | Self::Mustache { span, .. } => *span,
        }
    }
}

/// The literals and mustaches that make up the value of attribute `idx`.
pub(super) fn value_parts<'a>(source: &str, el: &Element<'a>, idx: usize) -> Vec<ValuePart<'a>> {
    let (Attribute::NormalAttribute { value, .. } | Attribute::Directive { value, .. }) =
        &el.attributes[idx]
    else {
        return Vec::new();
    };
    let meta = &el.attribute_meta[idx];
    let mustache =
        |span, text_span: Option<Span>, ast: Option<&'a Expression<'a>>| ValuePart::Mustache {
            span,
            expression: text_span
                .zip(ast)
                .map(|(text_span, ast)| TemplateExpression::new(source, text_span, ast)),
        };
    match value {
        AttributeValue::True => Vec::new(),
        AttributeValue::Static(text) if text.is_empty() => Vec::new(),
        AttributeValue::Static(_) => meta
            .value_span
            .map(ValuePart::Literal)
            .into_iter()
            .collect(),
        AttributeValue::Expression(_) => meta
            .mustache_span
            .map(|span| mustache(span, meta.expression_span, meta.expression_ast))
            .into_iter()
            .collect(),
        AttributeValue::Concat(_) => meta
            .parts
            .iter()
            .map(|part| match part.mustache_span {
                Some(span) => mustache(span, part.expression_span, part.expression_ast),
                None => ValuePart::Literal(part.span),
            })
            .collect(),
    }
}

/// The expression of a value that is exactly one mustache, quoted or not.
pub(super) fn sole_expression<'a>(
    source: &str,
    el: &Element<'a>,
    idx: usize,
) -> Option<TemplateExpression<'a>> {
    match value_parts(source, el, idx).as_slice() {
        [ValuePart::Mustache { expression, .. }] => *expression,
        _ => None,
    }
}

/// Whether attribute `idx` is written as `{name}`.
pub(super) fn is_shorthand_attribute(el: &Element<'_>, idx: usize) -> bool {
    matches!(
        &el.attributes[idx],
        Attribute::NormalAttribute { name, value: AttributeValue::Expression(_), .. }
            if name != "@attach"
    ) && el.attribute_meta[idx].equals_span.is_none()
}

/// Merge non-overlapping edits into one fix covering all of them, like ESLint does.
pub(super) fn merge_edits(source: &str, mut edits: Vec<(Span, String)>) -> Fix {
    edits.sort_by_key(|(span, _)| (span.start, span.end));
    let start = edits.first().map_or(0, |(span, _)| span.start);
    let mut end = start;
    let mut replacement = String::new();
    for (span, text) in edits {
        replacement.push_str(&source[end as usize..span.start as usize]);
        replacement.push_str(&text);
        end = span.end;
    }
    Fix {
        span: Span::new(start, end),
        replacement,
    }
}
