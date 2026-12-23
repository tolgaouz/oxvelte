//! `svelte/shorthand-directive` — enforce use of shorthand syntax for directives.
//! 🔧 Fixable

use super::attribute_parts::{merge_edits, sole_expression};
use crate::ast::{Attribute, AttributeValue, DirectiveKind, TemplateNode};
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use oxc::span::Span;

pub struct ShorthandDirective;

impl Rule for ShorthandDirective {
    fn name(&self) -> &'static str {
        "svelte/shorthand-directive"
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
                let Attribute::Directive {
                    kind:
                        DirectiveKind::Binding | DirectiveKind::Class | DirectiveKind::StyleDirective,
                    name,
                    value,
                    span,
                    ..
                } = attr
                else {
                    continue;
                };
                let meta = &el.attribute_meta[idx];
                if prefer_never {
                    let Some(subject) = meta
                        .directive_subject_span
                        .filter(|_| matches!(value, AttributeValue::True))
                    else {
                        continue;
                    };
                    ctx.diagnostic_with_fix(
                        "Expected regular directive syntax.",
                        *span,
                        Fix {
                            span: Span::empty(subject.end),
                            replacement: format!("={{{name}}}"),
                        },
                    );
                    continue;
                }
                let is_same_name = sole_expression(ctx.source, el, idx)
                    .and_then(|expression| expression.identifier_name())
                    .is_some_and(|variable| variable == name);
                let Some((equals, value_span)) = meta
                    .equals_span
                    .zip(meta.value_full_span)
                    .filter(|_| is_same_name)
                else {
                    continue;
                };
                // `equals_span` includes the whitespace around the sign, which stays.
                let leading = equals.source_text(ctx.source).find('=').unwrap_or(0) as u32;
                let sign = Span::sized(equals.start + leading, 1);
                ctx.diagnostic_with_fix(
                    "Expected shorthand directive.",
                    *span,
                    merge_edits(
                        ctx.source,
                        vec![(sign, String::new()), (value_span, String::new())],
                    ),
                );
            }
        });
    }
}
