//! `svelte/no-add-event-listener` — disallow `addEventListener`, use `on` from `svelte/events`.
//! 💡 Has suggestion

use crate::linter::{LintContext, Rule};
use oxc::ast::ast::Expression;
use oxc::ast::AstKind;

pub struct NoAddEventListener;

impl Rule for NoAddEventListener {
    fn name(&self) -> &'static str {
        "svelte/no-add-event-listener"
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        if !ctx.svelte_version.is_unknown() && !ctx.svelte_version.includes_major(5) {
            return;
        }
        let Some(component) = ctx.component_model() else {
            return;
        };
        for node in component.semantic().nodes().iter() {
            let AstKind::CallExpression(call) = node.kind() else {
                continue;
            };
            let name = match &call.callee {
                Expression::Identifier(id) => id.name,
                Expression::StaticMemberExpression(member) => member.property.name,
                Expression::ComputedMemberExpression(member) => match &member.expression {
                    Expression::Identifier(id) => id.name,
                    _ => continue,
                },
                _ => continue,
            };
            if name != "addEventListener" {
                continue;
            }
            if let Some(span) = component.source_span(call.span) {
                ctx.diagnostic(
                    "Do not use `addEventListener`. Use the `on` function from `svelte/events` instead.",
                    span,
                );
            }
        }
    }
}
