//! `svelte/require-stores-init` — require an initial value for stores.

use crate::linter::{LintContext, Rule};

pub struct RequireStoresInit;

impl Rule for RequireStoresInit {
    fn name(&self) -> &'static str {
        "svelte/require-stores-init"
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(component) = ctx.component_model() else {
            return;
        };
        for (call, name) in component.store_calls() {
            let min_arguments = if name == "derived" { 3 } else { 1 };
            if call.arguments.len() >= min_arguments
                || call.arguments.iter().any(|argument| argument.is_spread())
            {
                continue;
            }
            if let Some(span) = component.source_span(call.span) {
                ctx.diagnostic("Always set a default value for svelte stores.", span);
            }
        }
    }
}
