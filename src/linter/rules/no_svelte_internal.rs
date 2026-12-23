//! `svelte/no-svelte-internal` — disallow importing from svelte/internal.
//! ⭐ Recommended

use crate::linter::{LintContext, Rule};
use oxc::ast::ast::Expression;
use oxc::ast::AstKind;
use oxc::span::Span;

pub struct NoSvelteInternal;

impl Rule for NoSvelteInternal {
    fn name(&self) -> &'static str {
        "svelte/no-svelte-internal"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(program) = ctx.component_program() else {
            return;
        };
        let spans = program
            .semantic
            .nodes()
            .iter()
            .filter_map(|node| internal_import(node.kind()));
        for span in spans.filter_map(|span| program.source_span(span)) {
            ctx.diagnostic(
                "Using svelte/internal is prohibited. This will be removed in Svelte 6.",
                span,
            );
        }
    }
}

/// The span of an import or re-export from `svelte/internal`.
fn internal_import(kind: AstKind<'_>) -> Option<Span> {
    let (module, span) = match kind {
        AstKind::ImportDeclaration(import) => (&import.source, import.span),
        AstKind::ExportAllDeclaration(export) => (&export.source, export.span),
        AstKind::ExportFromDeclaration(export) => (&export.source, export.span),
        AstKind::ImportExpression(import) => match &import.source {
            Expression::StringLiteral(module) => (&**module, import.span),
            _ => return None,
        },
        _ => return None,
    };
    let module = module.value.as_str()?;
    (module == "svelte/internal" || module.starts_with("svelte/internal/")).then_some(span)
}
