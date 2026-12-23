//! `svelte/shorthand-attribute` — enforce use of shorthand syntax for attributes.
//! 🔧 Fixable

use super::attribute_parts::{is_shorthand_attribute, value_parts, ValuePart};
use crate::ast::{Attribute, TemplateNode};
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use oxc::span::Span;

pub struct ShorthandAttribute;

impl Rule for ShorthandAttribute {
    fn name(&self) -> &'static str {
        "svelte/shorthand-attribute"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
        let options = ctx.config.options.as_ref();
        let prefer_never = options.and_then(|v| v.pointer("/0/prefer")?.as_str()) == Some("never");

        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::Element(el) = node else {
                return;
            };
            for (idx, attr) in el.attributes.iter().enumerate() {
                let Attribute::NormalAttribute { name, span, .. } = attr else {
                    continue;
                };
                let [ValuePart::Mustache {
                    span: mustache,
                    expression: Some(expression),
                }] = value_parts(ctx.source, el, idx)[..]
                else {
                    continue;
                };
                let Some(variable) = expression.identifier_name() else {
                    continue;
                };
                let shorthand = is_shorthand_attribute(el, idx);
                if prefer_never && shorthand {
                    ctx.diagnostic_with_fix(
                        "Expected regular attribute syntax.",
                        *span,
                        Fix {
                            span: Span::empty(span.start),
                            replacement: format!("{variable}="),
                        },
                    );
                } else if !prefer_never && !shorthand && name == variable {
                    // Svelte rejects comments and parentheses in the shorthand.
                    let text = mustache.source_text(ctx.source);
                    let replacement = if text[1..text.len() - 1].trim() == variable {
                        text.to_string()
                    } else {
                        format!("{{{variable}}}")
                    };
                    ctx.diagnostic_with_fix(
                        "Expected shorthand attribute.",
                        *span,
                        Fix {
                            span: *span,
                            replacement,
                        },
                    );
                }
            }
        });
    }
}
