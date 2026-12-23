//! `svelte/no-reactive-reassign` — disallow reassigning reactive values.
//! ⭐ Recommended

use super::component_model::{member_name, ComponentModel};
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{AssignmentExpression, Expression, Statement};
use oxc::ast::AstKind;
use oxc::semantic::{NodeId, SymbolId};
use oxc::span::{GetSpan, Span};
use oxc::syntax::operator::{AssignmentOperator, UnaryOperator};

const MUTATING_ARRAY_METHODS: &[&str] = &[
    "push",
    "pop",
    "shift",
    "unshift",
    "reverse",
    "splice",
    "sort",
    "copyWithin",
    "fill",
];

pub struct NoReactiveReassign;

impl Rule for NoReactiveReassign {
    fn name(&self) -> &'static str {
        "svelte/no-reactive-reassign"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        if ctx.is_runes {
            return;
        }
        let checks_props = ctx
            .config
            .options
            .as_ref()
            .and_then(|options| options.get(0)?.get("props")?.as_bool())
            .unwrap_or(true);
        let Some(component) = ctx.component_model() else {
            return;
        };
        for (symbol, assignment) in reactive_variables(&component) {
            for reference in component.references(symbol) {
                let node = reference.node_id();
                let AstKind::IdentifierReference(id) = component.kind(node) else {
                    continue;
                };
                if assignment.left.span().contains_inclusive(id.span) {
                    continue;
                }
                let Some(reassign) = find_reassign(&component, node) else {
                    continue;
                };
                let message = match reassign.is_member {
                    false => format!("Assignment to reactive value '{}'.", id.name),
                    true if checks_props => {
                        format!("Assignment to property of reactive value '{}'.", id.name)
                    }
                    true => continue,
                };
                ctx.diagnostic(message, reassign.span);
            }
        }
    }
}

/// Variables declared by `$: name = …`, with the statement that declares them.
/// When several statements assign the same name, the first one declares it.
fn reactive_variables<'a>(
    component: &ComponentModel<'a>,
) -> Vec<(SymbolId, &'a AssignmentExpression<'a>)> {
    let scoping = component.semantic().scoping();
    let mut assignments: Vec<&'a AssignmentExpression<'a>> = Vec::new();
    for labeled in component.reactive_statements() {
        if let Statement::ExpressionStatement(body) = &labeled.body {
            if let Expression::AssignmentExpression(assignment) = &body.expression {
                assignments.push(assignment);
            }
        }
    }
    scoping
        .symbol_ids()
        .filter(|symbol| component.is_top_level(*symbol) && component.is_reactive_variable(*symbol))
        .filter_map(|symbol| {
            let declares = |assignment: &&AssignmentExpression<'_>| {
                component.references(symbol).any(|reference| {
                    let id = component.kind(reference.node_id()).span();
                    reference.is_write() && assignment.left.span().contains_inclusive(id)
                })
            };
            let assignment = assignments.iter().copied().find(declares)?;
            (assignment.operator == AssignmentOperator::Assign).then_some((symbol, assignment))
        })
        .collect()
}

struct Reassign {
    /// What to report, in the source file.
    span: Span,
    /// Whether a property is changed instead of the variable itself.
    is_member: bool,
}

/// Walk up from a variable to the expression that reassigns it, if any.
fn find_reassign(component: &ComponentModel<'_>, variable: NodeId) -> Option<Reassign> {
    let mut node = variable;
    // Names of the accessed properties. `None` for dynamic ones.
    let mut path: Vec<Option<String>> = Vec::new();
    loop {
        if let Some(span) = component.bind_directive(node) {
            return Some(Reassign {
                span,
                is_member: !path.is_empty(),
            });
        }
        let span = component.kind(node).span();
        let parent = component.parent_id(node);
        let kind = component.kind(parent);
        let is_reassign = match kind {
            AstKind::UpdateExpression(_) => true,
            AstKind::UnaryExpression(unary) if unary.operator == UnaryOperator::Delete => true,
            AstKind::AssignmentExpression(assignment) if assignment.left.span() == span => true,
            AstKind::ForInStatement(statement) if statement.left.span() == span => true,
            AstKind::ForOfStatement(statement) if statement.left.span() == span => true,
            AstKind::CallExpression(call) if call.callee.span() == span => {
                let method = path.pop()??;
                if !MUTATING_ARRAY_METHODS.contains(&method.as_str()) {
                    return None;
                }
                true
            }
            AstKind::StaticMemberExpression(_)
            | AstKind::ComputedMemberExpression(_)
            | AstKind::PrivateFieldExpression(_)
                if kind.as_member_expression_kind()?.object().span() == span =>
            {
                path.push(member_name(kind));
                false
            }
            AstKind::ConditionalExpression(conditional) if conditional.test.span() != span => false,
            // Upstream stops at default values, like `{ name = 1 } = object`.
            AstKind::AssignmentTargetPropertyIdentifier(property) if property.init.is_none() => {
                false
            }
            AstKind::AssignmentTargetPropertyProperty(property)
                if property.binding.span() == span =>
            {
                false
            }
            AstKind::ChainExpression(_)
            | AstKind::ArrayAssignmentTarget(_)
            | AstKind::ObjectAssignmentTarget(_)
            | AstKind::AssignmentTargetRest(_) => false,
            _ => return None,
        };
        if is_reassign {
            return Some(Reassign {
                span: component.source_span(kind.span())?,
                is_member: !path.is_empty(),
            });
        }
        node = parent;
    }
}
