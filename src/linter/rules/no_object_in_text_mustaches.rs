//! `svelte/no-object-in-text-mustaches` — disallow objects in text mustache interpolation.
//! ⭐ Recommended

use super::attribute_parts::{value_parts, ValuePart};
use crate::ast::{Attribute, DirectiveKind, TemplateNode};
use crate::linter::{walk_template_nodes, LintContext, Rule};
use crate::parser::expression::{parse_template_expression, unwrap_template_expression};
use oxc::allocator::Allocator;
use oxc::ast::ast::Expression;
use oxc::span::Span;

pub struct NoObjectInTextMustaches;

impl Rule for NoObjectInTextMustaches {
    fn name(&self) -> &'static str {
        "svelte/no-object-in-text-mustaches"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
        walk_template_nodes(&ctx.ast.html, &mut |node| match node {
            TemplateNode::MustacheTag(tag) => {
                if let Some(expression) = tag.expression_ast {
                    check(ctx, expression, tag.span);
                }
            }
            TemplateNode::RawMustacheTag(tag) => {
                let alloc = Allocator::default();
                let parsed = parse_template_expression(&tag.expression, &alloc);
                if let Some(expression) = unwrap_template_expression(&parsed) {
                    check(ctx, expression, tag.span);
                }
            }
            TemplateNode::Element(el) => {
                for (idx, attr) in el.attributes.iter().enumerate() {
                    let is_attribute = matches!(attr, Attribute::NormalAttribute { .. });
                    let is_style_directive = matches!(
                        attr,
                        Attribute::Directive {
                            kind: DirectiveKind::StyleDirective,
                            ..
                        }
                    );
                    if !is_attribute && !is_style_directive {
                        continue;
                    }
                    let parts = value_parts(ctx.source, el, idx);
                    // A lone mustache may be a component prop.
                    if is_attribute && parts.len() == 1 {
                        continue;
                    }
                    for part in parts {
                        if let ValuePart::Mustache {
                            span,
                            expression: Some(expression),
                        } = part
                        {
                            check(ctx, expression.ast, span);
                        }
                    }
                }
            }
            _ => {}
        });
    }
}

fn check(ctx: &mut LintContext, expression: &Expression, mustache: Span) {
    let phrase = match expression.without_parentheses() {
        Expression::ObjectExpression(_) => "object",
        Expression::ArrayExpression(_) => "array",
        Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => "function",
        Expression::ClassExpression(_) => "class",
        _ => return,
    };
    ctx.diagnostic(
        format!("Unexpected {phrase} in text mustache interpolation."),
        mustache,
    );
}
