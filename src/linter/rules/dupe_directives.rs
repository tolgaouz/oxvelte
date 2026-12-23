//! Shared logic of `no-dupe-on-directives` and `no-dupe-use-directives`.

use super::attribute_parts::sole_expression;
use crate::ast::{Attribute, DirectiveKind, TemplateNode};
use crate::linter::{walk_template_nodes, LintContext};
use oxc::ast::ast::Expression;
use oxc::span::{ContentEq, Span};

/// Report directives on one element that share a key and an expression.
///
/// `key` returns the directive's display text, or `None` to skip it.
pub(super) fn report_duplicates(
    ctx: &mut LintContext<'_>,
    key: impl Fn(&DirectiveKind, &str, &[String]) -> Option<String>,
) {
    walk_template_nodes(&ctx.ast.html, &mut |node| {
        let TemplateNode::Element(el) = node else {
            return;
        };
        let mut groups: Vec<(String, Option<&Expression<'_>>, Vec<Span>)> = Vec::new();
        for (idx, attr) in el.attributes.iter().enumerate() {
            let Attribute::Directive {
                kind,
                name,
                modifiers,
                span,
                ..
            } = attr
            else {
                continue;
            };
            let Some(key) = key(kind, name, modifiers) else {
                continue;
            };
            let expression = sole_expression(ctx.source, el, idx).map(|expression| expression.ast);
            let group = groups.iter_mut().find(|(other_key, other, _)| {
                *other_key == key
                    && match (other, expression) {
                        (Some(a), Some(b)) => a.content_eq(b),
                        (None, None) => true,
                        _ => false,
                    }
            });
            match group {
                Some((.., spans)) => spans.push(*span),
                None => groups.push((key, expression, vec![*span])),
            }
        }
        for (key, _, spans) in groups {
            let [first, second, ..] = spans.as_slice() else {
                continue;
            };
            for span in &spans {
                let other = if span == first { second } else { first };
                let line = ctx.source[..other.start as usize].matches('\n').count() + 1;
                ctx.diagnostic(
                    format!(
                        "This `{key}` directive is the same and duplicate directives in L{line}."
                    ),
                    *span,
                );
            }
        }
    });
}
