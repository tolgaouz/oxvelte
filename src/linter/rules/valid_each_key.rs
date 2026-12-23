//! `svelte/valid-each-key` — enforce that each blocks with key use a unique identifier.
//! ⭐ Recommended

use crate::ast::TemplateNode;
use crate::linter::{walk_template_nodes, LintContext, Rule};
use crate::parser::expression::{parse_template_expression, unwrap_template_expression};
use oxc::allocator::Allocator;
use oxc::ast::ast::Expression;
use oxc::span::{GetSpan, Span};

pub struct ValidEachKey;

impl Rule for ValidEachKey {
    fn name(&self) -> &'static str {
        "svelte/valid-each-key"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::EachBlock(block) = node else {
                return;
            };
            let (Some(key), Some(key_span)) = (&block.key, block.key_span) else {
                return;
            };
            let mut variables = pattern_variables(&block.context);
            variables.extend(block.index.as_ref().map(|index| index.trim().to_string()));
            if !references_any(key, &variables) {
                ctx.diagnostic(
                    "Expected key to use the variables which are defined by the `{#each}` block.",
                    without_parentheses(key_span, ctx.source),
                );
            }
        });
    }
}

/// Span of the expression in `span` without the parentheses around it.
fn without_parentheses(span: Span, source: &str) -> Span {
    let allocator = Allocator::default();
    let parsed = parse_template_expression(span.source_text(source), &allocator);
    let wrapper_len = "void (".len() as u32;
    unwrap_template_expression(&parsed).map_or(span, |expression| {
        let inner = expression.without_parentheses().span();
        inner.move_left(wrapper_len).move_right(span.start)
    })
}

/// Names declared by the item pattern of an each block.
fn pattern_variables(pattern: &str) -> Vec<String> {
    let allocator = Allocator::default();
    let parsed = parse_template_expression(&format!("({pattern}) => 0"), &allocator);
    let Some(Expression::ArrowFunctionExpression(function)) = unwrap_template_expression(&parsed)
    else {
        return Vec::new();
    };
    function
        .params
        .items
        .iter()
        .flat_map(|param| param.pattern.get_binding_identifiers())
        .map(|identifier| identifier.name.to_string())
        .collect()
}

/// Whether `expression` uses one of `variables` and doesn't shadow it.
fn references_any(expression: &str, variables: &[String]) -> bool {
    let allocator = Allocator::default();
    let parsed = parse_template_expression(expression, &allocator);
    let semantic = crate::linter::semantic_builder()
        .build(&parsed.program)
        .semantic;
    let references = semantic.scoping().root_unresolved_references();
    variables
        .iter()
        .any(|variable| references.contains_key(variable.as_str()))
}
