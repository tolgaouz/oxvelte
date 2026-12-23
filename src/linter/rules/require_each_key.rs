//! `svelte/require-each-key` — require keyed `{#each}` block.
//! ⭐ Recommended

use crate::ast::TemplateNode;
use crate::linter::{walk_template_nodes, LintContext, Rule};
use oxc::span::Span;

pub struct RequireEachKey;

impl Rule for RequireEachKey {
    fn name(&self) -> &'static str {
        "svelte/require-each-key"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::EachBlock(block) = node else {
                return;
            };
            // `{#each items}` without an item doesn't need a key.
            if block.key.is_some() || block.context.trim().is_empty() {
                return;
            }
            let closing_brace_end = block.header_span.end + 1;
            ctx.diagnostic(
                "Each block should have a key",
                Span::new(block.span.start, closing_brace_end),
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    #[test]
    fn reports_only_the_opening_tag() {
        let source = "{#each items as item, i }\n<p>{item}</p>\n{/each}";
        let allocator = oxc::allocator::Allocator::default();
        let parsed = parser::parse(source, &allocator);
        let mut ctx = LintContext::new(&parsed.ast, source);
        RequireEachKey.run(&mut ctx);
        let spans: Vec<&str> = ctx
            .into_diagnostics()
            .iter()
            .map(|diagnostic| diagnostic.span.source_text(source))
            .collect();
        assert_eq!(spans, ["{#each items as item, i }"]);
    }
}
