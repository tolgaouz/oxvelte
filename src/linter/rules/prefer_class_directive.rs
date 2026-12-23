//! `svelte/prefer-class-directive` — prefer class directives over ternary class attributes.
//! 🔧 Fixable

use super::attribute_parts::{merge_edits, value_parts, TemplateExpression, ValuePart};
use crate::ast::{Attribute, ElementKind, SvelteSpecial, TemplateNode};
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use oxc::ast::ast::{ConditionalExpression, Expression};
use oxc::span::{GetSpan, Span};
use oxc::syntax::operator::{BinaryOperator, UnaryOperator};

pub struct PreferClassDirective;

impl Rule for PreferClassDirective {
    fn name(&self) -> &'static str {
        "svelte/prefer-class-directive"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
        let options = ctx.config.options.as_ref();
        let prefer_empty = options.and_then(|v| v.pointer("/0/prefer")?.as_str()) != Some("always");

        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::Element(el) = node else {
                return;
            };
            if !matches!(
                el.kind(),
                ElementKind::Html | ElementKind::SvelteSpecial(SvelteSpecial::Element)
            ) {
                return;
            }
            for (idx, attr) in el.attributes.iter().enumerate() {
                let Attribute::NormalAttribute { name, span, .. } = attr else {
                    continue;
                };
                if name != "class" {
                    continue;
                }
                let parts = value_parts(ctx.source, el, idx);
                for index in 0..parts.len() {
                    let ValuePart::Mustache {
                        span: mustache,
                        expression: Some(expression),
                    } = parts[index]
                    else {
                        continue;
                    };
                    let Some(ternary) = ClassTernary::new(&expression) else {
                        continue;
                    };
                    if ternary.can_be_directives(ctx.source, &parts, index, prefer_empty) {
                        ctx.diagnostic_with_fix(
                            "Unexpected class using the ternary operator.",
                            mustache,
                            ternary.fix(ctx.source, *span, &parts, index),
                        );
                    }
                }
            }
        });
    }
}

/// `test ? 'a' : 'b'` with constant classes.
struct ClassTernary<'e, 'a> {
    expression: &'e TemplateExpression<'a>,
    test: &'a Expression<'a>,
    when_true: String,
    when_false: String,
}

impl<'e, 'a> ClassTernary<'e, 'a> {
    /// `None` for other expressions, including nested ternaries.
    fn new(expression: &'e TemplateExpression<'a>) -> Option<Self> {
        let Expression::ConditionalExpression(ternary) = expression.ast else {
            return None;
        };
        Some(Self {
            expression,
            test: &ternary.test,
            when_true: constant_string(&ternary.consequent)?,
            when_false: constant_string(&ternary.alternate)?,
        })
    }

    fn can_be_directives(
        &self,
        source: &str,
        parts: &[ValuePart<'_>],
        index: usize,
        prefer_empty: bool,
    ) -> bool {
        let classes = [&self.when_true, &self.when_false];
        if prefer_empty && classes.iter().all(|class| !class.trim().is_empty()) {
            return false;
        }
        let after = parts[index + 1..].iter();
        let before = parts[..index].iter().rev();
        let joins_next = touches_word(source, after, |text| text.chars().next());
        let joins_previous = touches_word(source, before, |text| text.chars().next_back());
        let is_word = |ch: Option<char>| ch.is_some_and(|ch| !ch.is_whitespace());
        classes.iter().all(|class| {
            if class.is_empty() {
                return !(joins_next && joins_previous);
            }
            class
                .trim()
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
                && !(is_word(class.chars().next()) && joins_next)
                && !(is_word(class.chars().next_back()) && joins_previous)
        })
    }

    fn fix(&self, source: &str, attribute: Span, parts: &[ValuePart<'_>], index: usize) -> Fix {
        let mut directives = Vec::new();
        let mut space = " ";
        let test = |negated| {
            if negated {
                negate(source, self.expression, self.test)
            } else {
                let test = self.test.without_parentheses().span();
                self.expression.file_span(test).source_text(source).into()
            }
        };
        for (class, negated) in [(&self.when_true, false), (&self.when_false, true)] {
            if !class.trim().is_empty() {
                directives.push(format!("class:{}={{{}}}", class.trim(), test(negated)));
            } else if !class.is_empty() {
                space = class;
            }
        }
        let directives = directives.join(" ");

        let mut edits = Vec::new();
        let has_before = trim_neighbours(source, parts[..index].iter().rev(), &mut edits, |text| {
            text.trim_end()
        });
        let has_after = trim_neighbours(source, parts[index + 1..].iter(), &mut edits, |text| {
            text.trim_start()
        });
        if !has_before && !has_after {
            return Fix {
                span: attribute,
                replacement: directives,
            };
        }
        let separator = if has_before && has_after { space } else { "" };
        edits.push((parts[index].span(), separator.to_string()));
        edits.push((Span::empty(attribute.end), format!(" {directives}")));
        merge_edits(source, edits)
    }
}

/// Remove the whitespace next to the ternary. Returns whether any other content is left.
fn trim_neighbours<'p>(
    source: &str,
    parts: impl Iterator<Item = &'p ValuePart<'p>>,
    edits: &mut Vec<(Span, String)>,
    trim: impl Fn(&str) -> &str,
) -> bool {
    for part in parts {
        let ValuePart::Literal(span) = part else {
            return true;
        };
        let text = span.source_text(source);
        let trimmed = trim(text);
        if trimmed != text {
            edits.push((*span, trimmed.to_string()));
        }
        if !trimmed.is_empty() {
            return true;
        }
    }
    false
}

/// Whether the closest character in `parts` is, or may be, part of a class name.
fn touches_word<'p>(
    source: &str,
    parts: impl Iterator<Item = &'p ValuePart<'p>>,
    closest: impl Fn(&str) -> Option<char>,
) -> bool {
    for part in parts {
        let Some(strings) = possible_strings(source, part) else {
            return true;
        };
        if let Some(ch) = strings.iter().find_map(|text| closest(text)) {
            return !ch.is_whitespace();
        }
    }
    false
}

/// Every string `part` can evaluate to, or `None` if unknown.
fn possible_strings(source: &str, part: &ValuePart<'_>) -> Option<Vec<String>> {
    let expression = match part {
        ValuePart::Literal(span) => return Some(vec![span.source_text(source).to_string()]),
        ValuePart::Mustache { expression, .. } => expression.as_ref()?.ast,
    };
    let mut strings = Vec::new();
    match expression {
        Expression::ConditionalExpression(ternary) => ternary_strings(ternary, &mut strings)?,
        _ => strings.push(constant_string(expression)?),
    }
    Some(strings)
}

fn ternary_strings(ternary: &ConditionalExpression<'_>, out: &mut Vec<String>) -> Option<()> {
    for branch in [&ternary.consequent, &ternary.alternate] {
        match branch.without_parentheses() {
            Expression::ConditionalExpression(nested) => ternary_strings(nested, out)?,
            branch => out.push(constant_string(branch)?),
        }
    }
    Some(())
}

/// The value of a string built only from string literals.
fn constant_string(expression: &Expression<'_>) -> Option<String> {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => Some(literal.value.as_str()?.to_string()),
        Expression::TemplateLiteral(template) => {
            let mut text = String::new();
            for (i, quasi) in template.quasis.iter().enumerate() {
                text.push_str(quasi.value.cooked?.as_str()?);
                if let Some(expression) = template.expressions.get(i) {
                    text.push_str(&constant_string(expression)?);
                }
            }
            Some(text)
        }
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            Some(constant_string(&binary.left)? + &constant_string(&binary.right)?)
        }
        _ => None,
    }
}

/// Source of the opposite of `test`.
fn negate(source: &str, expression: &TemplateExpression<'_>, test: &Expression<'_>) -> String {
    let test = test.without_parentheses();
    let text = expression.file_span(test.span()).source_text(source);
    let needs_parentheses = match test {
        Expression::BinaryExpression(binary) => {
            let opposite = match binary.operator {
                BinaryOperator::Equality => Some("!="),
                BinaryOperator::StrictEquality => Some("!=="),
                BinaryOperator::Inequality => Some("=="),
                BinaryOperator::StrictInequality => Some("==="),
                _ => None,
            };
            if let Some(opposite) = opposite {
                let start = binary.span.start;
                let left_len = (binary.left.span().end - start) as usize;
                let (left, rest) = text.split_at(left_len);
                return left.to_string() + &rest.replacen(binary.operator.as_str(), opposite, 1);
            }
            true
        }
        Expression::UnaryExpression(unary) if unary.operator == UnaryOperator::LogicalNot => {
            let argument = unary.argument.without_parentheses().span();
            return expression.file_span(argument).source_text(source).into();
        }
        Expression::ArrowFunctionExpression(_)
        | Expression::AssignmentExpression(_)
        | Expression::ConditionalExpression(_)
        | Expression::LogicalExpression(_)
        | Expression::SequenceExpression(_)
        | Expression::UnaryExpression(_)
        | Expression::UpdateExpression(_) => true,
        _ => false,
    };
    if needs_parentheses {
        format!("!({text})")
    } else {
        format!("!{text}")
    }
}
