//! `svelte/no-dupe-else-if-blocks` — disallow duplicate conditions in `{#if}` / `{:else if}` chains.
//! ⭐ Recommended

use crate::ast::{IfBlock, TemplateNode};
use crate::linter::{walk_template_nodes, LintContext, Rule};
use crate::parser::expression::parse_template_expression;
use oxc::allocator::Allocator;
use oxc::ast::ast::{Expression, Program, Statement};
use oxc::span::{ContentEq, GetSpan, Span};
use oxc::syntax::operator::LogicalOperator;
use rustc_hash::FxHashMap;

const MESSAGE: &str = "This branch can never execute. Its condition is a duplicate or covered by previous conditions in the `{#if}` / `{:else if}` chain.";

pub struct NoDupeElseIfBlocks;

impl Rule for NoDupeElseIfBlocks {
    fn name(&self) -> &'static str {
        "svelte/no-dupe-else-if-blocks"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let allocator = Allocator::default();
        // Conditions that are false whenever the if block at this offset renders.
        let mut previous: FxHashMap<u32, Vec<Condition<'_>>> = FxHashMap::default();
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::IfBlock(block) = node else {
                return;
            };
            let mut chain = previous.remove(&block.span.start).unwrap_or_default();
            // A plain `{:else}` is an if block without a test.
            if !block.test.trim().is_empty() {
                if let Some(condition) = Condition::parse(ctx.source, block, &allocator) {
                    if let Some(span) = find_covered(&condition, &chain) {
                        ctx.diagnostic(MESSAGE, span);
                    }
                    chain.push(condition);
                }
            } else {
                for child in &block.consequent.nodes {
                    if let TemplateNode::IfBlock(child) = child {
                        previous.insert(child.span.start, chain.clone());
                    }
                }
            }
            if let Some(TemplateNode::IfBlock(alternate)) = block.alternate.as_deref() {
                previous.insert(alternate.span.start, chain);
            }
        });
    }
}

#[derive(Clone, Copy)]
struct Condition<'a> {
    test: &'a Expression<'a>,
    /// Source offset of the parsed text.
    offset: u32,
}

impl<'a> Condition<'a> {
    fn parse(source: &str, block: &IfBlock<'_>, allocator: &'a Allocator) -> Option<Self> {
        let parsed = parse_template_expression(block.test_span.source_text(source), allocator);
        if parsed.diagnostics.has_errors() {
            return None;
        }
        let program: &'a Program<'a> = allocator.alloc(parsed.program);
        let Some(Statement::ExpressionStatement(statement)) = program.body.first() else {
            return None;
        };
        let Expression::UnaryExpression(wrapper) = &statement.expression else {
            return None;
        };
        Some(Self {
            test: wrapper.argument.without_parentheses(),
            offset: block.test_span.start,
        })
    }

    fn with(self, test: &'a Expression<'a>) -> Self {
        Self {
            test: test.without_parentheses(),
            ..self
        }
    }

    fn logical(self) -> Option<(LogicalOperator, Self, Self)> {
        match self.test {
            Expression::LogicalExpression(logical) => Some((
                logical.operator,
                self.with(&logical.left),
                self.with(&logical.right),
            )),
            _ => None,
        }
    }

    fn split(self, operator: LogicalOperator) -> Vec<Self> {
        match self.logical() {
            Some((found, left, right)) if found == operator => {
                [left.split(operator), right.split(operator)].concat()
            }
            _ => vec![self],
        }
    }

    /// The condition as an "or" of "and"s.
    fn or_operands(self) -> Vec<Vec<Self>> {
        self.split(LogicalOperator::Or)
            .into_iter()
            .map(|operand| operand.split(LogicalOperator::And))
            .collect()
    }

    fn equals(self, other: Self) -> bool {
        if let (Some((a, a_left, a_right)), Some((b, b_left, b_right))) =
            (self.logical(), other.logical())
        {
            if a == b && a != LogicalOperator::Coalesce {
                return (a_left.equals(b_left) && a_right.equals(b_right))
                    || (a_left.equals(b_right) && a_right.equals(b_left));
            }
        }
        self.test.content_eq(other.test)
    }

    fn source_span(self) -> Span {
        let span = self.test.span();
        let start = self.offset - "void (".len() as u32;
        Span::new(start + span.start, start + span.end)
    }
}

/// The part of `condition` that can't be true after all `previous` conditions were false.
fn find_covered(condition: &Condition<'_>, previous: &[Condition<'_>]) -> Option<Span> {
    let mut candidates = condition.split(LogicalOperator::And);
    if candidates.len() > 1 {
        candidates.push(*condition);
    }
    let mut remaining: Vec<_> = candidates
        .into_iter()
        .map(|candidate| (candidate, candidate.or_operands()))
        .collect();
    for earlier in previous.iter().rev() {
        let earlier = earlier.or_operands();
        for (candidate, operands) in &mut remaining {
            operands.retain(|operand| !earlier.iter().any(|earlier| is_subset(earlier, operand)));
            if operands.is_empty() {
                return Some(candidate.source_span());
            }
        }
    }
    None
}

/// Whether every operand of `a` is also in `b`, so `b` can only be true if `a` is.
fn is_subset(a: &[Condition<'_>], b: &[Condition<'_>]) -> bool {
    a.iter().all(|a| b.iter().any(|b| a.equals(*b)))
}
