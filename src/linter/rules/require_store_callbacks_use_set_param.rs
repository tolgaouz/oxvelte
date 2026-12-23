//! `svelte/require-store-callbacks-use-set-param` — store callbacks must use `set` param.
//! 💡 Has suggestion

use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{Argument, BindingPattern};

pub struct RequireStoreCallbacksUseSetParam;

impl Rule for RequireStoreCallbacksUseSetParam {
    fn name(&self) -> &'static str {
        "svelte/require-store-callbacks-use-set-param"
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(component) = ctx.component_model() else {
            return;
        };
        for (call, name) in component.store_calls() {
            if name == "derived" {
                continue;
            }
            let (params, span) = match call.arguments.get(1) {
                Some(Argument::ArrowFunctionExpression(arrow)) => (&arrow.params, arrow.span),
                Some(Argument::FunctionExpression(function)) => (&function.params, function.span),
                _ => continue,
            };
            let is_missing = match params.items.first() {
                Some(param) => {
                    param.initializer.is_none()
                        && matches!(
                            &param.pattern,
                            BindingPattern::BindingIdentifier(id) if id.name != "set"
                        )
                }
                None => params.rest.is_none(),
            };
            if !is_missing {
                continue;
            }
            if let Some(span) = component.source_span(span) {
                ctx.diagnostic("Store callbacks must use `set` param.", span);
            }
        }
    }
}
