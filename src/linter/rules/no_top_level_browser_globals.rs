//! `svelte/no-top-level-browser-globals` — disallow using top-level browser global
//! variables.
//!
//! Code outside functions also runs during SSR, where browser globals don't exist.
//! A use is fine when a guard proves it only runs in the browser, for example
//! `if (browser)` or `typeof window !== 'undefined' && …`.

use super::reference_tracker::{track_imports, track_members, Trace, Tracked};
use super::static_value::{static_value, StaticValue};
use crate::linter::component_program::ComponentProgram;
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{Expression, Statement};
use oxc::ast::AstKind;
use oxc::semantic::{NodeId, ReferenceId, Semantic};
use oxc::span::{GetSpan, Span};
use oxc::syntax::operator::{BinaryOperator, LogicalOperator, UnaryOperator};
use rustc_hash::FxHashSet;
use std::sync::LazyLock;

/// `window`, `document` and the names in `globals.browser` that are not in
/// `globals.node`, from the `globals` package 16.5.0.
static BROWSER_GLOBALS: LazyLock<FxHashSet<&str>> =
    LazyLock::new(|| include_str!("browser_globals.txt").lines().collect());

pub struct NoTopLevelBrowserGlobals;

impl Rule for NoTopLevelBrowserGlobals {
    fn name(&self) -> &'static str {
        "svelte/no-top-level-browser-globals"
    }

    fn applies_to_svelte_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(program) = ctx.component_program() else {
            return;
        };
        let semantic = &program.semantic;
        let mut uses = global_uses(semantic);
        uses.retain(|tracked| !program.is_in_function(tracked.node));
        if uses.is_empty() {
            return;
        }

        let mut guards = environment_guards(&program);
        uses.retain(|tracked| match reference_guard(semantic, tracked.node) {
            Some(ranges) => {
                let proves_browser = matches!(tracked.name.as_str(), "window" | "document");
                guards.push(Guard {
                    ranges,
                    global: (!proves_browser).then(|| tracked.name.clone()),
                });
                false
            }
            None => true,
        });

        for tracked in uses {
            let span = semantic.nodes().kind(tracked.node).span();
            if guards.iter().any(|guard| guard.allows(&tracked.name, span)) {
                continue;
            }
            if let Some(span) = program.source_span(span) {
                ctx.diagnostic(
                    format!(
                        "Unexpected top-level browser global variable \"{}\".",
                        tracked.name
                    ),
                    span,
                );
            }
        }
    }
}

/// Code that only runs when a check passed.
struct Guard {
    ranges: Vec<Span>,
    /// The only global the check covers. `None` when it proves we are in a browser.
    global: Option<String>,
}

impl Guard {
    fn allows(&self, global: &str, span: Span) -> bool {
        self.global.as_ref().is_none_or(|name| name == global)
            && self
                .ranges
                .iter()
                .any(|range| range.contains_inclusive(span))
    }
}

fn browser_global(name: &str) -> Option<Trace> {
    BROWSER_GLOBALS.contains(name).then_some(Trace::Read)
}

/// Uses of `window` and of `globalThis.window`, for every browser global.
fn global_uses(semantic: &Semantic<'_>) -> Vec<Tracked> {
    let mut uses = Vec::new();
    for (name, references) in semantic.scoping().root_unresolved_references() {
        let name = name.as_str();
        let is_global_object = name == "globalThis";
        if !is_global_object && !BROWSER_GLOBALS.contains(name) {
            continue;
        }
        let reference = |id: &ReferenceId| semantic.scoping().get_reference(*id);
        // Code that assigns to the name has its own variable in mind.
        if references.iter().any(|id| reference(id).is_write()) {
            continue;
        }
        for reference in references.iter().map(reference) {
            if reference.is_type() || reference.flags().is_value_as_type() {
                continue;
            }
            if is_global_object {
                uses.extend(track_members(semantic, reference.node_id(), browser_global));
            } else {
                uses.push(Tracked {
                    node: reference.node_id(),
                    name: name.to_string(),
                });
            }
        }
    }
    uses.sort_by_key(|tracked| tracked.node);
    uses
}

/// Guards from `browser`, `BROWSER` and `import.meta.env.SSR`.
fn environment_guards(program: &ComponentProgram<'_>) -> Vec<Guard> {
    let semantic = &program.semantic;
    let kit = track_imports(semantic, &["$app/environment", "$app/env"], |name| {
        (name == "browser").then_some(Trace::Read)
    });
    let esm_env = track_imports(semantic, &["esm-env"], |name| {
        (name == "BROWSER").then_some(Trace::Read)
    });
    let browser_checks = kit
        .into_iter()
        .chain(esm_env)
        .filter(|tracked| !program.is_in_function(tracked.node))
        .map(|tracked| (tracked.node, false));

    let server_checks = semantic
        .nodes()
        .iter()
        .filter(|node| matches!(node.kind(), AstKind::ImportMeta(_)))
        .flat_map(|node| {
            track_members(semantic, node.id(), |name| {
                (name == "env").then_some(Trace::Members(|name| {
                    (name == "SSR").then_some(Trace::Read)
                }))
            })
        })
        .map(|tracked| (tracked.node, true));

    browser_checks
        .chain(server_checks)
        .filter(|(node, _)| is_expression_node(semantic, *node))
        .filter_map(|(node, negated)| guarded_ranges(semantic, node, negated))
        .map(|ranges| Guard {
            ranges,
            global: None,
        })
        .collect()
}

fn is_member_expression(semantic: &Semantic<'_>, node: NodeId) -> bool {
    matches!(
        semantic.nodes().kind(node),
        AstKind::StaticMemberExpression(_) | AstKind::ComputedMemberExpression(_)
    )
}

/// Destructured properties are tracked too, but can't be part of a check.
fn is_expression_node(semantic: &Semantic<'_>, node: NodeId) -> bool {
    is_member_expression(semantic, node)
        || matches!(semantic.nodes().kind(node), AstKind::IdentifierReference(_))
}

/// When the use of a global at `node` checks that the global exists, the code that
/// check protects.
fn reference_guard(semantic: &Semantic<'_>, node: NodeId) -> Option<Vec<Span>> {
    let nodes = semantic.nodes();
    let span = nodes.kind(node).span();
    let is_member = is_member_expression(semantic, node);
    let parent = nodes.parent_id(node);
    match nodes.kind(parent) {
        AstKind::BinaryExpression(binary) => {
            // Reading a missing global throws, only a missing member is `undefined`.
            if !is_member {
                return None;
            }
            let is_left = binary.left.span() == span;
            if binary.operator == BinaryOperator::Instanceof && is_left {
                return guarded_ranges(semantic, parent, false);
            }
            let operand = if is_left { &binary.right } else { &binary.left };
            let is_null = static_value(operand, Some(semantic)) == Some(StaticValue::Null);
            // `!== null` still lets `undefined` through.
            let negated = match binary.operator {
                BinaryOperator::Inequality if is_null || is_undefined(operand) => false,
                BinaryOperator::Equality if is_null || is_undefined(operand) => true,
                BinaryOperator::StrictInequality if is_undefined(operand) => false,
                BinaryOperator::StrictEquality if is_undefined(operand) => true,
                _ => return None,
            };
            guarded_ranges(semantic, parent, negated)
        }
        AstKind::UnaryExpression(unary) if unary.operator == UnaryOperator::Typeof => {
            let comparison = nodes.parent_id(parent);
            let AstKind::BinaryExpression(binary) = nodes.kind(comparison) else {
                return None;
            };
            let operand = if binary.left.span() == unary.span {
                &binary.right
            } else {
                &binary.left
            };
            let StaticValue::String(kind) = static_value(operand, Some(semantic))? else {
                return None;
            };
            let means_missing = match kind.as_str() {
                "undefined" => true,
                "object" => false,
                _ => return None,
            };
            let negated = match binary.operator {
                BinaryOperator::Equality | BinaryOperator::StrictEquality => means_missing,
                BinaryOperator::Inequality | BinaryOperator::StrictInequality => !means_missing,
                _ => return None,
            };
            guarded_ranges(semantic, comparison, negated)
        }
        // `globalThis.location?.href` checks itself.
        AstKind::CallExpression(call)
            if is_member && call.optional && call.callee.span() == span =>
        {
            Some(vec![span])
        }
        AstKind::StaticMemberExpression(member)
            if is_member && member.optional && member.object.span() == span =>
        {
            Some(vec![span])
        }
        AstKind::ComputedMemberExpression(member)
            if is_member && member.optional && member.object.span() == span =>
        {
            Some(vec![span])
        }
        _ if is_member => guarded_ranges(semantic, node, false),
        _ => None,
    }
}

fn is_undefined(expression: &Expression<'_>) -> bool {
    expression.is_specific_id("undefined") || expression.is_void()
}

/// The code that only runs when the condition `node` is true, or false with `negated`.
fn guarded_ranges(semantic: &Semantic<'_>, node: NodeId, negated: bool) -> Option<Vec<Span>> {
    let nodes = semantic.nodes();
    let span = nodes.kind(node).span();
    let parent = nodes.parent_id(node);
    match nodes.kind(parent) {
        AstKind::ConditionalExpression(conditional) => Some(vec![if negated {
            conditional.alternate.span()
        } else {
            conditional.consequent.span()
        }]),
        AstKind::UnaryExpression(unary) if unary.operator == UnaryOperator::LogicalNot => {
            guarded_ranges(semantic, parent, !negated)
        }
        AstKind::IfStatement(statement) if statement.test.span() == span => {
            if !negated {
                return Some(vec![statement.consequent.span()]);
            }
            if let Some(alternate) = &statement.alternate {
                return Some(vec![alternate.span()]);
            }
            if !always_jumps(&statement.consequent) {
                return None;
            }
            match nodes.parent_kind(parent) {
                block @ (AstKind::BlockStatement(_) | AstKind::Program(_)) => {
                    Some(vec![Span::new(statement.span.end, block.span().end)])
                }
                _ => None,
            }
        }
        AstKind::LogicalExpression(logical) => match (logical.operator, negated) {
            (LogicalOperator::And, false) => {
                let outer = guarded_ranges(semantic, parent, false);
                if logical.left.span() != span {
                    return outer;
                }
                let mut ranges = outer.unwrap_or_default();
                ranges.push(logical.right.span());
                Some(ranges)
            }
            (LogicalOperator::Or, true) => guarded_ranges(semantic, parent, true),
            _ => None,
        },
        _ => None,
    }
}

fn always_jumps(statement: &Statement<'_>) -> bool {
    match statement {
        Statement::ReturnStatement(_)
        | Statement::ContinueStatement(_)
        | Statement::BreakStatement(_) => true,
        Statement::BlockStatement(block) => block.body.iter().any(always_jumps),
        Statement::IfStatement(statement) => {
            statement.alternate.as_ref().is_some_and(always_jumps)
                && always_jumps(&statement.consequent)
        }
        _ => false,
    }
}
