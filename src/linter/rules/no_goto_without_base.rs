//! `svelte/no-goto-without-base` — disallow using `goto()` without the base path.

use super::reference_tracker::Trace;
use super::sveltekit::{is_absolute_url, navigation_calls, path_references, uses_kit};
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{Expression, TemplateLiteral};
use oxc::span::{GetSpan, Span};
use rustc_hash::FxHashSet;

pub struct NoGotoWithoutBase;

impl Rule for NoGotoWithoutBase {
    fn name(&self) -> &'static str {
        "svelte/no-goto-without-base"
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        if !uses_kit(ctx, 1..=2) {
            return;
        }
        let Some(program) = ctx.component_program() else {
            return;
        };
        let base_references =
            path_references(&program, |name| (name == "base").then_some(Trace::Read));
        for navigation in navigation_calls(&program) {
            let Some(url) = navigation.call.arguments.first() else {
                continue;
            };
            let is_allowed = navigation.name != "goto"
                || url
                    .as_expression()
                    .is_some_and(|url| is_allowed(url, &base_references));
            if is_allowed {
                continue;
            }
            if let Some(span) = program.source_span(url.span()) {
                ctx.diagnostic(
                    "Found a goto() call with a url that isn't prefixed with the base path.",
                    span,
                );
            }
        }
    }
}

fn is_allowed(url: &Expression<'_>, base_references: &FxHashSet<Span>) -> bool {
    match url {
        Expression::BinaryExpression(binary) => is_base(&binary.left, base_references),
        Expression::TemplateLiteral(template) => {
            leading_expression(template).is_some_and(|first| is_base(first, base_references))
        }
        Expression::StringLiteral(literal) => literal.value.as_str().is_some_and(is_absolute_url),
        _ => false,
    }
}

/// The expression a template literal starts with, if no text comes before it.
pub(super) fn leading_expression<'t, 'a>(
    template: &'t TemplateLiteral<'a>,
) -> Option<&'t Expression<'a>> {
    let first = template.quasis.first()?;
    if first.value.raw.is_empty() {
        template.expressions.first()
    } else {
        None
    }
}

fn is_base(expression: &Expression<'_>, base_references: &FxHashSet<Span>) -> bool {
    match expression {
        Expression::Identifier(identifier) => base_references.contains(&identifier.span),
        Expression::StaticMemberExpression(member) => {
            base_references.contains(&member.property.span)
        }
        _ => false,
    }
}
