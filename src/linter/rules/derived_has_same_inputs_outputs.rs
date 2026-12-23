//! `svelte/derived-has-same-inputs-outputs` — derived store callback params should match input names.
//! 💡 Has suggestion

use super::component_model::store_name;
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{Argument, ArrayExpressionElement, BindingPattern};

pub struct DerivedHasSameInputsOutputs;

impl Rule for DerivedHasSameInputsOutputs {
    fn name(&self) -> &'static str {
        "svelte/derived-has-same-inputs-outputs"
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(component) = ctx.component_model() else {
            return;
        };
        for (call, name) in component.store_calls() {
            if name != "derived" {
                continue;
            }
            let params = match call.arguments.get(1) {
                Some(Argument::ArrowFunctionExpression(arrow)) => &arrow.params,
                Some(Argument::FunctionExpression(function)) => &function.params,
                _ => continue,
            };
            let Some(param) = params
                .items
                .first()
                .filter(|param| param.initializer.is_none())
            else {
                continue;
            };
            let mut check = |store: &str, pattern: &BindingPattern<'_>| {
                let BindingPattern::BindingIdentifier(id) = pattern else {
                    return;
                };
                if store_name(&id.name) == Some(store) {
                    return;
                }
                if let Some(span) = component.source_span(id.span) {
                    ctx.diagnostic(format!("The argument name should be '${store}'."), span);
                }
            };
            match (&call.arguments[0], &param.pattern) {
                (Argument::Identifier(store), pattern) => check(&store.name, pattern),
                (Argument::ArrayExpression(stores), BindingPattern::ArrayPattern(names)) => {
                    for (store, name) in stores.elements.iter().zip(&names.elements) {
                        if let (ArrayExpressionElement::Identifier(store), Some(name)) =
                            (store, name.as_binding_pattern())
                        {
                            check(&store.name, name);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
