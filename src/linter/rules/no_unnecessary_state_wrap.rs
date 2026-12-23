//! `svelte/no-unnecessary-state-wrap` — disallow wrapping values that are already reactive with `$state`.
//! ⭐ Recommended, 💡 Has suggestion

use super::component_model::ComponentModel;
use super::reference_tracker::{track_imports, Trace};
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{Argument, BindingPattern, Expression};
use oxc::ast::AstKind;
use oxc::semantic::NodeId;
use oxc::span::{GetSpan, Span};

fn is_reactive_class(name: &str) -> bool {
    matches!(
        name,
        "SvelteSet"
            | "SvelteMap"
            | "SvelteURL"
            | "SvelteURLSearchParams"
            | "SvelteDate"
            | "MediaQuery"
    )
}

pub struct NoUnnecessaryStateWrap;

impl Rule for NoUnnecessaryStateWrap {
    fn name(&self) -> &'static str {
        "svelte/no-unnecessary-state-wrap"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn applies_to_svelte_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        if !ctx.is_runes {
            return;
        }
        let options = ctx.config.options.as_ref().and_then(|o| o.get(0)).cloned();
        let option = |name: &str| options.as_ref().and_then(|options| options.get(name));
        let additional_classes: Vec<&str> = option("additionalReactiveClasses")
            .and_then(|classes| classes.as_array())
            .into_iter()
            .flatten()
            .filter_map(|class| class.as_str())
            .collect();
        let allow_reassign = option("allowReassign").and_then(|v| v.as_bool()) == Some(true);

        let Some(component) = ctx.component_model() else {
            return;
        };
        let mut found: Vec<(Span, NodeId, String)> = Vec::new();
        if !additional_classes.is_empty() {
            for node in component.semantic().nodes().iter() {
                let AstKind::CallExpression(call) = node.kind() else {
                    continue;
                };
                if !call.callee.is_specific_id("$state") {
                    continue;
                }
                for argument in &call.arguments {
                    let callee = match argument {
                        Argument::NewExpression(new) => &new.callee,
                        Argument::CallExpression(call) => &call.callee,
                        _ => continue,
                    };
                    let Expression::Identifier(class) = callee else {
                        continue;
                    };
                    if additional_classes.contains(&class.name.as_str()) {
                        found.push((argument.span(), node.id(), class.name.to_string()));
                    }
                }
            }
        }
        let module = &["svelte/reactivity"];
        let semantic = component.semantic();
        let calls = track_imports(semantic, module, |name| {
            is_reactive_class(name).then_some(Trace::Call)
        });
        let instances = track_imports(semantic, module, |name| {
            is_reactive_class(name).then_some(Trace::Construct)
        });
        for tracked in calls.into_iter().chain(instances) {
            let parent = component.parent_id(tracked.node);
            if matches!(
                component.kind(parent),
                AstKind::CallExpression(call) if call.callee.is_specific_id("$state")
            ) {
                let span = component.kind(tracked.node).span();
                found.push((span, parent, tracked.name));
            }
        }

        for (span, state_call, class_name) in found {
            let AstKind::VariableDeclarator(declarator) = component.parent_kind(state_call) else {
                continue;
            };
            let BindingPattern::BindingIdentifier(id) = &declarator.id else {
                continue;
            };
            if allow_reassign && is_reassigned(&component, id.symbol_id()) {
                continue;
            }
            if let Some(span) = component.source_span(span) {
                ctx.diagnostic(
                    format!("{class_name} is already reactive, $state wrapping is unnecessary."),
                    span,
                );
            }
        }
    }
}

fn is_reassigned(component: &ComponentModel<'_>, symbol: oxc::semantic::SymbolId) -> bool {
    component
        .references(symbol)
        .any(|reference| reference.is_write() || component.is_bind_target(reference.node_id()))
}
