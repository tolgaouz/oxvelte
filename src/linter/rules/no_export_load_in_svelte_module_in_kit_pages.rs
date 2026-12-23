//! `svelte/no-export-load-in-svelte-module-in-kit-pages` — disallow exporting load
//! functions in `*.svelte` module in SvelteKit page components.
//! ⭐ Recommended (SvelteKit)

use super::sveltekit::route_component;
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{BindingPattern, Declaration, Statement};
use oxc::span::Span;

pub struct NoExportLoadInSvelteModuleInKitPages;

impl Rule for NoExportLoadInSvelteModuleInKitPages {
    fn name(&self) -> &'static str {
        "svelte/no-export-load-in-svelte-module-in-kit-pages"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(semantic) = ctx.module_semantic else {
            return;
        };
        if route_component(ctx).is_none() {
            return;
        }
        let offset = ctx.module_content_offset;
        for statement in &semantic.nodes().program().body {
            let Statement::ExportDeclaration(export) = statement else {
                continue;
            };
            let Some(span) = load_name(&export.declaration) else {
                continue;
            };
            ctx.diagnostic(
                "disallow exporting load functions in `*.svelte` module in SvelteKit page components.",
                Span::new(offset + span.start, offset + span.end),
            );
        }
    }
}

/// The span of the name `load` when `declaration` declares it.
fn load_name(declaration: &Declaration<'_>) -> Option<Span> {
    let identifiers = match declaration {
        Declaration::FunctionDeclaration(function) => vec![function.id.as_ref()?],
        Declaration::VariableDeclaration(variables) => variables
            .declarations
            .iter()
            .filter_map(|declarator| match &declarator.id {
                BindingPattern::BindingIdentifier(identifier) => Some(&**identifier),
                _ => None,
            })
            .collect(),
        _ => return None,
    };
    identifiers
        .into_iter()
        .find(|identifier| identifier.name == "load")
        .map(|identifier| identifier.span)
}
