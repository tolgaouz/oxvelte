//! `svelte/no-at-const-tags` — disallow `{@const}` in favor of `{const ...}` declaration tags.
//! 🔧 Fixable

use crate::ast::{ConstTag, TemplateNode};
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use oxc::allocator::Allocator;
use oxc::ast::ast::{Expression, Statement};
use oxc::parser::Parser;
use oxc::span::{GetSpan, SourceType, Span};

pub struct NoAtConstTags;

impl Rule for NoAtConstTags {
    fn name(&self) -> &'static str {
        "svelte/no-at-const-tags"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        // Declaration tags landed in Svelte 5.56. Outside runes mode there is no
        // `$derived` to keep the value reactive, so there is nothing to suggest.
        if !ctx.is_runes
            || (!ctx.svelte_version.is_unknown() && !ctx.svelte_version.may_include(5, 56))
        {
            return;
        }
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::ConstTag(tag) = node else {
                return;
            };
            let message = "Use `{const ...}` declaration tag instead of legacy `{@const ...}`.";
            match declaration_tag(tag, ctx.source) {
                Some(replacement) => ctx.diagnostic_with_fix(
                    message,
                    tag.span,
                    Fix {
                        span: tag.span,
                        replacement,
                    },
                ),
                None => ctx.diagnostic(message, tag.span),
            }
        });
    }
}

/// `{@const a = b}` -> `{const a = $derived(b)}`.
fn declaration_tag(tag: &ConstTag<'_>, source: &str) -> Option<String> {
    const PREFIX: &str = "const ";
    let allocator = Allocator::default();
    let text = format!("{PREFIX}{}", tag.declaration);
    let parsed = Parser::new(&allocator, &text, SourceType::ts()).parse();
    let Some(Statement::VariableDeclaration(declaration)) = parsed.program.body.first() else {
        return None;
    };
    let init = declaration.declarations.first()?.init.as_ref()?;

    let tag_text = tag.span.source_text(source).replacen('@', "", 1);
    let already_derived = matches!(
        init,
        Expression::CallExpression(call)
            if matches!(&call.callee, Expression::Identifier(id) if id.name == "$derived")
    );
    if already_derived {
        return Some(tag_text);
    }

    // Offset of the declaration in `tag_text`, which lost the `@`.
    let base = (tag.declaration_span.start - tag.span.start) as usize - 1;
    let init: Span = init.span();
    let start = base + init.start as usize - PREFIX.len();
    let end = base + init.end as usize - PREFIX.len();
    Some(format!(
        "{}$derived({}){}",
        &tag_text[..start],
        &tag_text[start..end],
        &tag_text[end..]
    ))
}
