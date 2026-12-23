//! `svelte/prefer-destructured-store-props` — prefer destructuring store props.
//! 💡 Has suggestion

use super::component_model::{store_name, ComponentModel, Origin, RUNES};
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::Expression;
use oxc::ast::AstKind;
use oxc::semantic::{AstNode, NodeId};
use oxc::span::{GetSpan, Span};

pub struct PreferDestructuredStoreProps;

impl Rule for PreferDestructuredStoreProps {
    fn name(&self) -> &'static str {
        "svelte/prefer-destructured-store-props"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(component) = ctx.component_model() else {
            return;
        };
        let is_store_member = |kind: AstKind<'_>| {
            store_access(kind).is_some_and(|(store, _)| {
                !(ctx.is_runes && RUNES.contains(&store))
                    && component.origin(kind.span()) == Some(Origin::Template)
            })
        };
        // Accesses that use a variable from `{#each}` and the like can't move to the script.
        let mut uses_local: Vec<NodeId> = Vec::new();
        let mut accesses: Vec<NodeId> = Vec::new();
        let nodes = component.semantic().nodes();
        for node in nodes.iter() {
            if is_store_member(node.kind()) {
                accesses.push(node.id());
            }
            if !refers_to_local(&component, node) {
                continue;
            }
            if let Some(access) = nodes
                .ancestor_ids(node.id())
                .find(|ancestor| is_store_member(nodes.kind(*ancestor)))
            {
                uses_local.push(access);
            }
        }

        let mut findings: Vec<(String, Span)> = Vec::new();
        for access in accesses {
            if uses_local.contains(&access) {
                continue;
            }
            let kind = nodes.kind(access);
            let (Some((store, property)), Some(span)) =
                (store_access(kind), component.source_span(kind.span()))
            else {
                continue;
            };
            let property = component.semantic().source_text()
                [property.start as usize..property.end as usize]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            findings.push((
                format!(
                    "Destructure {property} from {store} for better change tracking & fewer redraws"
                ),
                span,
            ));
        }
        for (message, span) in findings {
            ctx.diagnostic(message, span);
        }
    }
}

/// The store name and the property span of `$store.property` or `$store[property]`.
fn store_access<'a>(kind: AstKind<'a>) -> Option<(&'a str, Span)> {
    let (object, property) = match kind {
        AstKind::StaticMemberExpression(member) => (&member.object, member.property.span),
        AstKind::ComputedMemberExpression(member) => (&member.object, member.expression.span()),
        _ => return None,
    };
    let Expression::Identifier(object) = object else {
        return None;
    };
    let name = object.name.as_str();
    store_name(name).map(|_| (name, property))
}

/// Whether `node` is an identifier that names a variable declared below the top level.
///
/// Like upstream this also looks at `name` in `$store.name`, and skips the
/// identifier in `$store[name]`.
fn refers_to_local(component: &ComponentModel<'_>, node: &AstNode<'_>) -> bool {
    let name = match node.kind() {
        AstKind::IdentifierReference(id) => id.name.as_str(),
        AstKind::IdentifierName(id) => id.name.as_str(),
        AstKind::BindingIdentifier(id) => id.name.as_str(),
        _ => return false,
    };
    let span = node.kind().span();
    let is_skipped = match component.parent_kind(node.id()) {
        AstKind::ComputedMemberExpression(member) => member.expression.span() == span,
        AstKind::ObjectProperty(property) => {
            property.key.is_computed() && property.key.span() == span
        }
        AstKind::ObjectMethodProperty(method) => {
            method.key.is_computed() && method.key.span() == span
        }
        AstKind::BindingProperty(property) => {
            property.key.is_computed() && property.key.span() == span
        }
        AstKind::Function(function) => function.id.as_ref().is_some_and(|id| id.span == span),
        AstKind::Class(class) => class.id.as_ref().is_some_and(|id| id.span == span),
        _ => false,
    };
    if is_skipped {
        return false;
    }
    let scoping = component.semantic().scoping();
    let find = |name: &str| scoping.find_binding(node.scope_id(), name.into());
    find(name)
        .or_else(|| find(store_name(name)?))
        .is_some_and(|symbol| !component.is_top_level(symbol))
}
