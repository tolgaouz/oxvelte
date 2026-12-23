//! `svelte/prefer-attribute-interpolation` — require attribute interpolation instead of template literals.

use crate::ast::{Attribute, AttributeValue, AttributeValuePart, TemplateNode};
use crate::linter::{walk_template_nodes, LintContext, Rule};
use crate::parser::expression::parse_template_expression;
use oxc::allocator::Allocator;
use oxc::ast::ast::{Expression, TemplateLiteral};

pub struct PreferAttributeInterpolation;

impl Rule for PreferAttributeInterpolation {
    fn name(&self) -> &'static str {
        "svelte/prefer-attribute-interpolation"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::Element(el) = node else {
                return;
            };
            for (idx, attr) in el.attributes.iter().enumerate() {
                let Attribute::NormalAttribute { value, .. } = attr else {
                    continue;
                };
                let Some(meta) = el.attribute_meta.get(idx) else {
                    continue;
                };
                let (text, ast, span) = match value {
                    AttributeValue::Expression(text) => {
                        (text, meta.expression_ast, meta.mustache_span)
                    }
                    AttributeValue::Concat(parts) => match (parts.as_slice(), meta.parts.first()) {
                        ([AttributeValuePart::Expression(text)], Some(part)) => {
                            (text, part.expression_ast, part.mustache_span)
                        }
                        _ => continue,
                    },
                    _ => continue,
                };
                let (Some(Expression::TemplateLiteral(template)), Some(span)) = (ast, span) else {
                    continue;
                };
                if can_interpolate(template) && !has_comment(text) {
                    ctx.diagnostic(
                        "Prefer attribute interpolation over a template literal.",
                        span,
                    );
                }
            }
        });
    }
}

fn can_interpolate(template: &TemplateLiteral<'_>) -> bool {
    !template.expressions.is_empty()
        && template.quasis.iter().all(|quasi| {
            let raw = quasi.value.raw.as_str();
            !raw.contains(['\n', '\r', '{']) && !has_useful_escape(raw)
        })
}

/// True for escapes like `\n` or `\u00a0` that mean nothing in plain attribute text.
fn has_useful_escape(raw: &str) -> bool {
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.next().is_none_or(|next| "nrvtbfux".contains(next)) {
            return true;
        }
    }
    false
}

fn has_comment(expression: &str) -> bool {
    let allocator = Allocator::default();
    !parse_template_expression(expression, &allocator)
        .program
        .comments
        .is_empty()
}
