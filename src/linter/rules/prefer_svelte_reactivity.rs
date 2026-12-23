//! `svelte/prefer-svelte-reactivity` — prefer the reactive classes from `svelte/reactivity`
//! over mutable instances of built-in ones.
//! ⭐ Recommended

use super::component_model::ComponentModel;
use super::reference_tracker::{track_globals, track_members, Trace};
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{ExportDefaultDeclarationKind, ModuleExportName};
use oxc::ast::AstKind;
use oxc::semantic::NodeId;
use oxc::span::{GetSpan, Span};

pub struct PreferSvelteReactivity;

const DATE_METHODS: &[&str] = &[
    "setDate",
    "setFullYear",
    "setHours",
    "setMilliseconds",
    "setMinutes",
    "setMonth",
    "setSeconds",
    "setTime",
    "setUTCDate",
    "setUTCFullYear",
    "setUTCHours",
    "setUTCMilliseconds",
    "setUTCMinutes",
    "setUTCMonth",
    "setUTCSeconds",
    "setYear",
];

const URL_PROPERTIES: &[&str] = &[
    "hash", "host", "hostname", "href", "password", "pathname", "port", "protocol", "search",
    "username",
];

impl Rule for PreferSvelteReactivity {
    fn name(&self) -> &'static str {
        "svelte/prefer-svelte-reactivity"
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
        let Some(component) = ctx.component_model() else {
            return;
        };
        let exported = if ctx.is_svelte_module {
            exported_declarations(&component)
        } else {
            Vec::new()
        };
        for tracked in track_globals(component.semantic(), |name| {
            matches!(name, "Date" | "Map" | "Set" | "URL" | "URLSearchParams")
                .then_some(Trace::Construct)
        }) {
            let span = component.kind(tracked.node).span();
            let Some(source_span) = component.source_span(span) else {
                continue;
            };
            let exports = exported
                .iter()
                .filter(|declaration| declaration.contains_inclusive(span))
                .count();
            let mutations = usize::from(is_mutated(&component, tracked.node, &tracked.name));
            // Upstream reports once per export and once more for a mutation.
            for _ in 0..exports + mutations {
                ctx.diagnostic(
                    format!(
                        "Found a mutable instance of the built-in {0} class. Use Svelte{0} instead.",
                        tracked.name
                    ),
                    source_span,
                );
            }
        }
    }
}

fn is_mutated(component: &ComponentModel<'_>, instance: NodeId, class: &str) -> bool {
    let mutating_members: fn(&str) -> Option<Trace> = match class {
        "Date" => |name| DATE_METHODS.contains(&name).then_some(Trace::Call),
        "Map" => |name| matches!(name, "clear" | "delete" | "set").then_some(Trace::Call),
        "Set" => |name| matches!(name, "add" | "clear" | "delete").then_some(Trace::Call),
        "URLSearchParams" => {
            |name| matches!(name, "append" | "delete" | "set" | "sort").then_some(Trace::Call)
        }
        _ => |name| URL_PROPERTIES.contains(&name).then_some(Trace::Read),
    };
    track_members(component.semantic(), instance, mutating_members)
        .iter()
        .any(|member| {
            let kind = component.kind(member.node);
            matches!(kind, AstKind::CallExpression(_))
                || matches!(
                    component.parent_kind(member.node),
                    AstKind::AssignmentExpression(assignment)
                        if assignment.left.span() == kind.span()
                )
        })
}

/// Spans of every declaration the module exports.
fn exported_declarations(component: &ComponentModel<'_>) -> Vec<Span> {
    let scoping = component.semantic().scoping();
    let mut spans = Vec::new();
    for node in component.semantic().nodes().iter() {
        let identifiers = match node.kind() {
            AstKind::ExportDeclaration(export) => {
                spans.push(export.declaration.span());
                continue;
            }
            AstKind::ExportNamedDeclaration(export) => export
                .specifiers
                .iter()
                .filter_map(|specifier| match &specifier.local {
                    ModuleExportName::IdentifierReference(id) => Some(id),
                    _ => None,
                })
                .collect(),
            AstKind::ExportDefaultDeclaration(export) => match &export.declaration {
                ExportDefaultDeclarationKind::Identifier(id) => vec![&**id],
                declaration => {
                    spans.push(declaration.span());
                    continue;
                }
            },
            _ => continue,
        };
        for symbol in identifiers
            .into_iter()
            .filter_map(|id| component.resolve(id))
        {
            spans.push(component.kind(scoping.symbol_declaration(symbol)).span());
        }
    }
    spans
}
