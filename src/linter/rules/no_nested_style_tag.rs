//! `svelte/no-nested-style-tag` — disallow `<style>` elements nested inside other elements or blocks.

use crate::ast::TemplateNode;
use crate::linter::{walk_template_nodes, LintContext, Rule};

pub struct NoNestedStyleTag;

impl Rule for NoNestedStyleTag {
    fn name(&self) -> &'static str {
        "svelte/no-nested-style-tag"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        // The parser moves the component's own `<style>` to `ast.css`, so any
        // `<style>` left in the template is nested.
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            if let TemplateNode::Element(el) = node {
                if el.name == "style" {
                    ctx.diagnostic(
                        "Nested `<style>` elements are not scoped and may lead to unintended styles being applied.",
                        el.span,
                    );
                }
            }
        });
    }
}
