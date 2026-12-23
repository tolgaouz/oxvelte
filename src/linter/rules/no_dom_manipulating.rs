//! `svelte/no-dom-manipulating` — disallow direct DOM manipulation.
//! ⭐ Recommended

use super::component_model::{member_name, ComponentModel, Slot};
use crate::ast::{Attribute, DirectiveKind, ElementKind, SvelteSpecial};
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::Expression;
use oxc::ast::AstKind;
use oxc::semantic::{NodeId, SymbolId};
use oxc::span::{GetSpan, Span};

const MESSAGE: &str = "Don't manipulate the DOM directly. The Svelte runtime can get confused if there is a difference between the actual DOM and the DOM expected by the Svelte runtime.";

const DOM_MANIPULATING_METHODS: &[&str] = &[
    "appendChild",
    "insertBefore",
    "normalize",
    "removeChild",
    "replaceChild",
    "after",
    "append",
    "before",
    "insertAdjacentElement",
    "insertAdjacentHTML",
    "insertAdjacentText",
    "prepend",
    "remove",
    "replaceChildren",
    "replaceWith",
];

const DOM_MANIPULATING_PROPERTIES: &[&str] = &[
    "textContent",
    "innerHTML",
    "outerHTML",
    "innerText",
    "outerText",
];

pub struct NoDomManipulating;

impl Rule for NoDomManipulating {
    fn name(&self) -> &'static str {
        "svelte/no-dom-manipulating"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(component) = ctx.component_model() else {
            return;
        };
        for symbol in dom_variables(&component) {
            for reference in component.references(symbol) {
                if let Some(span) = manipulation(&component, reference.node_id())
                    .and_then(|span| component.source_span(span))
                {
                    ctx.diagnostic(MESSAGE, span);
                }
            }
        }
    }
}

/// Top-level variables bound to an HTML element with `bind:this={variable}`.
fn dom_variables(component: &ComponentModel<'_>) -> Vec<SymbolId> {
    let mut variables = Vec::new();
    for (slot, expression) in component.template_expressions() {
        let (Slot::Attribute { element, index }, Expression::Identifier(id)) = (slot, expression)
        else {
            continue;
        };
        let is_bind_this = matches!(
            &element.attributes[index],
            Attribute::Directive { kind: DirectiveKind::Binding, name, .. } if name == "this"
        );
        let is_html_element = matches!(
            element.kind(),
            ElementKind::Html | ElementKind::SvelteSpecial(SvelteSpecial::Element)
        );
        if !is_bind_this || !is_html_element {
            continue;
        }
        if let Some(symbol) = component.resolve(id) {
            if component.is_top_level(symbol) && !variables.contains(&symbol) {
                variables.push(symbol);
            }
        }
    }
    variables
}

/// The span of `element.method` in `element.method()` or `element.property = …`
/// when that changes the DOM. `element` is the node of the variable.
fn manipulation(component: &ComponentModel<'_>, element: NodeId) -> Option<Span> {
    let member = component.parent_id(element);
    let kind = component.kind(member);
    if kind.as_member_expression_kind()?.object().span() != component.kind(element).span() {
        return None;
    }
    let name = member_name(kind)?;
    let mut target = member;
    while matches!(component.parent_kind(target), AstKind::ChainExpression(_)) {
        target = component.parent_id(target);
    }
    let target_span = component.kind(target).span();
    let manipulates = match component.parent_kind(target) {
        AstKind::CallExpression(call) => {
            call.callee.span() == target_span && DOM_MANIPULATING_METHODS.contains(&name.as_str())
        }
        AstKind::AssignmentExpression(assignment) => {
            assignment.left.span() == target_span
                && DOM_MANIPULATING_PROPERTIES.contains(&name.as_str())
        }
        _ => false,
    };
    manipulates.then(|| kind.span())
}
