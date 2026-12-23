//! `svelte/no-useless-mustaches` — disallow unnecessary mustache interpolations.
//! ⭐ Recommended, 🔧 Fixable

use super::attribute_parts::{
    is_shorthand_attribute, merge_edits, value_parts, TemplateExpression, ValuePart,
};
use crate::ast::{
    Attribute, AttributeQuote, DirectiveKind, Element, ElementKind, SvelteSpecial, TemplateNode,
};
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use crate::parser::expression::parse_template_expression;
use oxc::allocator::Allocator;
use oxc::ast::ast::Expression;
use oxc::span::{GetSpan, Span};

const MESSAGE: &str = "Unexpected mustache interpolation with a string literal value.";

pub struct NoUselessMustaches;

impl Rule for NoUselessMustaches {
    fn name(&self) -> &'static str {
        "svelte/no-useless-mustaches"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
        let options = ctx.config.options.as_ref().and_then(|v| v.get(0));
        let flag = |key| options.and_then(|v| v.get(key)?.as_bool()).unwrap_or(false);
        let options = Options {
            ignore_comments: flag("ignoreIncludesComment"),
            ignore_escapes: flag("ignoreStringEscape"),
        };

        walk_template_nodes(&ctx.ast.html, &mut |node| match node {
            TemplateNode::MustacheTag(tag) => {
                let Some(ast) = tag.expression_ast else {
                    return;
                };
                let expression = TemplateExpression::new(ctx.source, tag.expression_span, ast);
                if let Some(literal) = useless_literal(ctx.source, tag.span, &expression, &options)
                {
                    let fix = literal.fixable_text().map(|text| Fix {
                        span: tag.span,
                        replacement: text.replace('<', "&lt;").replace('>', "&gt;"),
                    });
                    report(ctx, tag.span, fix);
                }
            }
            TemplateNode::Element(el) => {
                for idx in 0..el.attributes.len() {
                    if has_text_value(el, idx) {
                        check_attribute(ctx, el, idx, &options);
                    }
                }
            }
            _ => {}
        });
    }
}

struct Options {
    ignore_comments: bool,
    ignore_escapes: bool,
}

/// Whether the attribute's value could be plain text instead of a mustache.
fn has_text_value(el: &Element<'_>, idx: usize) -> bool {
    match &el.attributes[idx] {
        Attribute::NormalAttribute { name, .. } => {
            let is_dynamic_tag = name == "this"
                && matches!(
                    el.kind(),
                    ElementKind::SvelteSpecial(SvelteSpecial::Component | SvelteSpecial::Element)
                );
            name != "@attach" && !is_dynamic_tag && !is_shorthand_attribute(el, idx)
        }
        Attribute::Directive { kind, .. } => matches!(kind, DirectiveKind::StyleDirective),
        Attribute::Spread { .. } => false,
    }
}

fn check_attribute(ctx: &mut LintContext, el: &Element<'_>, idx: usize, options: &Options) {
    let parts = value_parts(ctx.source, el, idx);
    let quote = el.attribute_meta[idx].quote;
    for part in &parts {
        let ValuePart::Mustache {
            span,
            expression: Some(expression),
        } = part
        else {
            continue;
        };
        let Some(literal) = useless_literal(ctx.source, *span, expression, options) else {
            continue;
        };
        let fix = literal.fixable_text().map(|text| {
            let text = match quote {
                Some(AttributeQuote::Single) => text.replace('\'', "&apos;"),
                _ => text.replace('"', "&quot;"),
            };
            let mut edits = vec![(*span, text)];
            if let (None, [first, .., last] | [first @ last]) = (quote, parts.as_slice()) {
                edits.insert(0, (Span::empty(first.span().start), "\"".to_string()));
                edits.push((Span::empty(last.span().end), "\"".to_string()));
            }
            merge_edits(ctx.source, edits)
        });
        report(ctx, *span, fix);
    }
}

fn report(ctx: &mut LintContext, span: Span, fix: Option<Fix>) {
    match fix {
        Some(fix) => ctx.diagnostic_with_fix(MESSAGE, span, fix),
        None => ctx.diagnostic(MESSAGE, span),
    }
}

/// A string literal that is the only content of a mustache.
struct UselessLiteral<'s> {
    /// Source between the quotes.
    raw: &'s str,
    has_comment: bool,
}

impl UselessLiteral<'_> {
    /// The text to use instead of the mustache, or `None` if replacing it isn't safe.
    fn fixable_text(&self) -> Option<String> {
        // Whitespace at the edges could be removed by a formatter.
        if self.has_comment
            || has_special_escape(self.raw, "nrvtbfux0123456789")
            || self.raw.contains(['\n', '\r'])
            || self.raw.starts_with(char::is_whitespace)
            || self.raw.ends_with(char::is_whitespace)
        {
            return None;
        }
        let mut text = String::with_capacity(self.raw.len());
        let mut chars = self.raw.chars();
        while let Some(ch) = chars.next() {
            text.extend(if ch == '\\' { chars.next() } else { Some(ch) });
        }
        Some(escape_entities(&text))
    }
}

fn useless_literal<'s>(
    source: &'s str,
    mustache: Span,
    expression: &TemplateExpression<'_>,
    options: &Options,
) -> Option<UselessLiteral<'s>> {
    let is_template = match expression.ast {
        Expression::StringLiteral(_) => false,
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => true,
        _ => return None,
    };
    let quoted = expression.file_span(expression.ast.span());
    let raw = Span::new(quoted.start + 1, quoted.end - 1).source_text(source);
    if raw.contains('{') || (is_template && raw.contains(['\n', '\r'])) {
        return None;
    }
    if options.ignore_escapes && has_special_escape(raw, "nrvtbfux") {
        return None;
    }
    let has_comment = has_comment(source, mustache, quoted);
    if options.ignore_comments && has_comment {
        return None;
    }
    Some(UselessLiteral { raw, has_comment })
}

fn has_comment(source: &str, mustache: Span, literal: Span) -> bool {
    let inner = Span::new(mustache.start + 1, mustache.end - 1);
    // Parsing again is only needed when something surrounds the literal.
    if inner.source_text(source).trim() == literal.source_text(source) {
        return false;
    }
    let alloc = Allocator::default();
    let parsed = parse_template_expression(inner.source_text(source), &alloc);
    !parsed.program.comments.is_empty()
}

/// Whether `raw` has a backslash followed by one of `escapes`.
fn has_special_escape(raw: &str, escapes: &str) -> bool {
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.next().is_none_or(|escaped| escapes.contains(escaped)) {
            return true;
        }
    }
    false
}

/// Escape every `&` that markup would read as the start of an entity.
fn escape_entities(text: &str) -> String {
    let mut pieces = text.split('&');
    let mut out = pieces.next().unwrap_or_default().to_string();
    for piece in pieces {
        let is_entity = piece.starts_with(|ch: char| ch == '#' || ch.is_ascii_alphanumeric());
        out.push_str(if is_entity { "&amp;" } else { "&" });
        out.push_str(piece);
    }
    out
}
