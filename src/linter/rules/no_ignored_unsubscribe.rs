//! `svelte/no-ignored-unsubscribe` — disallow ignoring the return value of `subscribe()`.

use crate::linter::{LintContext, Rule};
use oxc::ast::ast::Expression;
use oxc::ast::AstKind;
use oxc::span::{GetSpan, Span};

pub struct NoIgnoredUnsubscribe;

impl Rule for NoIgnoredUnsubscribe {
    fn name(&self) -> &'static str {
        "svelte/no-ignored-unsubscribe"
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(component) = ctx.component_model() else {
            return;
        };
        for node in component.semantic().nodes().iter() {
            let AstKind::ExpressionStatement(statement) = node.kind() else {
                continue;
            };
            // `{store.subscribe(…)}` is not a statement in the source.
            if component.source_span(statement.span).is_none() {
                continue;
            }
            let Expression::CallExpression(call) = &statement.expression else {
                continue;
            };
            if let Some(span) =
                subscribe_property(&call.callee).and_then(|span| component.source_span(span))
            {
                ctx.diagnostic(
                    "Ignoring returned value of the subscribe method is forbidden.",
                    span,
                );
            }
        }
    }
}

/// The span of `subscribe` in `store.subscribe`.
fn subscribe_property(callee: &Expression<'_>) -> Option<Span> {
    let (name, span) = match callee {
        Expression::StaticMemberExpression(member) => (member.property.name, member.property.span),
        Expression::PrivateFieldExpression(member) => (member.field.name, member.field.span),
        // Upstream only looks at the identifier, so `store[subscribe]` counts too.
        Expression::ComputedMemberExpression(member) => match &member.expression {
            Expression::Identifier(id) => (id.name, id.span()),
            _ => return None,
        },
        _ => return None,
    };
    (name == "subscribe").then_some(span)
}
