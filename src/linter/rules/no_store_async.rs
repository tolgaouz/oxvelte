//! `svelte/no-store-async` — disallow async functions in Svelte stores.
//! ⭐ Recommended

use crate::linter::{LintContext, Rule};
use oxc::ast::ast::Argument;
use oxc::span::Span;

pub struct NoStoreAsync;

impl Rule for NoStoreAsync {
    fn name(&self) -> &'static str {
        "svelte/no-store-async"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(component) = ctx.component_model() else {
            return;
        };
        for (call, _) in component.store_calls() {
            let (is_async, span) = match call.arguments.get(1) {
                Some(Argument::ArrowFunctionExpression(arrow)) => (arrow.r#async, arrow.span),
                Some(Argument::FunctionExpression(function)) => (function.r#async, function.span),
                _ => continue,
            };
            if !is_async {
                continue;
            }
            if let Some(span) = component.source_span(span) {
                ctx.diagnostic(
                    "Do not pass async functions to svelte stores.",
                    Span::sized(span.start, "async".len() as u32),
                );
            }
        }
    }
}
