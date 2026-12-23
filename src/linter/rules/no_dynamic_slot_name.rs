//! `svelte/no-dynamic-slot-name` — disallow dynamic slot names.
//! 🔧 Fixable

use super::declaration_kind;
use crate::ast::{Attribute, AttributeValue, TemplateNode};
use crate::linter::component_program::ComponentProgram;
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use oxc::ast::ast::Expression;
use oxc::span::Span;
use oxc::syntax::operator::BinaryOperator;
use rustc_hash::FxHashSet;

pub struct NoDynamicSlotName;

impl Rule for NoDynamicSlotName {
    fn name(&self) -> &'static str {
        "svelte/no-dynamic-slot-name"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        // Dynamic slot names are rare, so only build this when one shows up.
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::Element(element) = node else {
                return;
            };
            if element.name != "slot" {
                return;
            }
            for (attribute, meta) in element.attributes.iter().zip(&element.attribute_meta) {
                let Attribute::NormalAttribute { name, value, span } = attribute else {
                    continue;
                };
                // The shorthand `{name}` is not checked, like upstream.
                let is_shorthand = meta.equals_span.is_none() && meta.expression_span.is_some();
                if name != "name" || is_shorthand {
                    continue;
                }
                let is_empty = match value {
                    AttributeValue::True => true,
                    AttributeValue::Static(text) => text.is_empty(),
                    _ => false,
                };
                if is_empty {
                    ctx.diagnostic("`<slot>` name requires a value.", *span);
                    continue;
                }
                let parts = meta
                    .parts
                    .iter()
                    .map(|part| (part.mustache_span, part.expression_span));
                let expressions: Vec<(Span, Span)> =
                    std::iter::once((meta.mustache_span, meta.expression_span))
                        .chain(parts)
                        .filter_map(|(mustache, content)| mustache.zip(content))
                        .collect();
                let is_whole_value = meta.parts.len() <= 1;
                for (mustache, content) in expressions {
                    let program = ctx.component_program();
                    let text = program
                        .as_ref()
                        .and_then(|program| static_text(program, program.expression_at(content)?));
                    let message = "`<slot>` name cannot be dynamic.";
                    match text {
                        Some(text) if is_whole_value => {
                            let fix = Fix {
                                span: meta.value_full_span.unwrap_or(mustache),
                                replacement: format!("\"{text}\""),
                            };
                            ctx.diagnostic_with_fix(message, mustache, fix);
                        }
                        Some(replacement) => {
                            let fix = Fix {
                                span: mustache,
                                replacement,
                            };
                            ctx.diagnostic_with_fix(message, mustache, fix);
                        }
                        None => ctx.diagnostic(message, mustache),
                    }
                }
            }
        });
    }
}

/// The text of `expression` after following `const` variables.
fn static_text(program: &ComponentProgram<'_>, expression: &Expression<'_>) -> Option<String> {
    let mut visited = FxHashSet::default();
    let mut root = expression;
    while let Expression::Identifier(identifier) = root {
        let symbol = program.symbol_of(identifier)?;
        let declarator = program.plain_declarator(symbol)?;
        if !visited.insert(symbol)
            || !declaration_kind(&program.semantic, declarator).is_some_and(|kind| kind.is_const())
        {
            return None;
        }
        root = declarator.init.as_ref()?;
    }
    literal_text(root)
}

/// The text of a string literal, or of templates and `+` chains made of them.
fn literal_text(expression: &Expression<'_>) -> Option<String> {
    match expression {
        Expression::StringLiteral(literal) => Some(literal.value.as_str()?.to_string()),
        Expression::TemplateLiteral(template) => {
            let mut text = String::new();
            for (index, quasi) in template.quasis.iter().enumerate() {
                text.push_str(quasi.value.cooked?.as_str()?);
                if let Some(embedded) = template.expressions.get(index) {
                    text.push_str(&literal_text(embedded)?);
                }
            }
            Some(text)
        }
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            Some(literal_text(&binary.left)? + &literal_text(&binary.right)?)
        }
        _ => None,
    }
}
