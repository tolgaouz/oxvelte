//! `svelte/require-optimized-style-attribute` — require style attributes that can be optimized.

use super::style_attribute::{is_shorthand, parse_style_attribute, StyleNode};
use crate::ast::{Attribute, AttributeValue, TemplateNode};
use crate::linter::{walk_template_nodes, LintContext, Rule};

const SHORTHAND: &str =
    "It cannot be optimized because style attribute is specified using shorthand.";
const COMMENT: &str = "It cannot be optimized because contains comments.";
const INTERPOLATION_KEY: &str =
    "It cannot be optimized because property of style declaration contain interpolation.";
const COMPLEX: &str = "It cannot be optimized because too complex.";

pub struct RequireOptimizedStyleAttribute;

impl Rule for RequireOptimizedStyleAttribute {
    fn name(&self) -> &'static str {
        "svelte/require-optimized-style-attribute"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::Element(element) = node else {
                return;
            };
            for (attribute, meta) in element.attributes.iter().zip(&element.attribute_meta) {
                let Attribute::NormalAttribute { name, value, span } = attribute else {
                    continue;
                };
                let is_empty = match value {
                    AttributeValue::True => true,
                    AttributeValue::Static(text) => text.is_empty(),
                    AttributeValue::Expression(_) | AttributeValue::Concat(_) => false,
                };
                if name != "style" || is_empty {
                    continue;
                }
                if is_shorthand(meta) {
                    ctx.diagnostic(SHORTHAND, *span);
                    continue;
                }
                let Some(root) = parse_style_attribute(ctx.source, value, meta) else {
                    ctx.diagnostic(COMPLEX, *span);
                    continue;
                };
                for node in &root.nodes {
                    match node {
                        StyleNode::Declaration(declaration) => {
                            if declaration.has_unknown_interpolation {
                                ctx.diagnostic(COMPLEX, declaration.span);
                            } else if declaration.has_interpolated_prop {
                                ctx.diagnostic(INTERPOLATION_KEY, declaration.prop.span);
                            }
                        }
                        StyleNode::Comment(span) => ctx.diagnostic(COMMENT, *span),
                        StyleNode::Inline(inline) => ctx.diagnostic(COMPLEX, inline.span),
                    }
                }
            }
        });
    }
}
