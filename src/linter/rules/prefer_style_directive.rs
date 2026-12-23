//! `svelte/prefer-style-directive` — prefer `style:` directives over `style` attributes.
//! 🔧 Fixable

use super::attribute_parts::{merge_edits, value_parts, TemplateExpression, ValuePart};
use super::style_declarations::{parse_style, StyleDeclaration, StyleNode};
use crate::ast::{Attribute, DirectiveKind, Element, ElementKind, SvelteSpecial, TemplateNode};
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use oxc::ast::ast::Expression;
use oxc::span::{GetSpan, Span};

const MESSAGE: &str = "Can use style directives instead.";

pub struct PreferStyleDirective;

impl Rule for PreferStyleDirective {
    fn name(&self) -> &'static str {
        "svelte/prefer-style-directive"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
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
                if let Attribute::NormalAttribute { name, span, .. } = attr {
                    if name == "style" {
                        check_style(ctx, el, *span, &value_parts(ctx.source, el, idx));
                    }
                }
            }
        });
    }
}

fn check_style(ctx: &mut LintContext, el: &Element<'_>, attribute: Span, parts: &[ValuePart<'_>]) {
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
        return;
    };
    let (mustaches, expressions): (Vec<_>, Vec<_>) = parts
        .iter()
        .filter_map(|part| match part {
            ValuePart::Mustache { span, expression } => Some((*span, *expression)),
            ValuePart::Literal(_) => None,
        })
        .unzip();
    let style = Span::new(first.span().start, last.span().end);
    let Some(nodes) = parse_style(ctx.source, style, &mustaches) else {
        return;
    };
    let spans: Vec<Span> = nodes.iter().map(|node| node.span(&mustaches)).collect();

    for (index, node) in nodes.iter().enumerate() {
        match node {
            StyleNode::Declaration(declaration) => {
                if declaration.important
                    || declaration.has_mustache_outside_value
                    || has_style_directive(el, &declaration.property)
                {
                    continue;
                }
                let quote = directive_quote(ctx.source, declaration.value, &mustaches);
                let value = declaration.value.source_text(ctx.source);
                let directive = format!("style:{}={quote}{value}{quote}", declaration.property);
                let fix = move_to_directive(ctx.source, attribute, &spans, index, directive);
                ctx.diagnostic_with_fix(MESSAGE, declaration.span, fix);
            }
            StyleNode::Mustache(mustache) => {
                let Some(conditional) = expressions[*mustache]
                    .and_then(|expression| ConditionalStyle::new(ctx.source, expression))
                    .filter(|style| !has_style_directive(el, &style.declaration.property))
                else {
                    continue;
                };
                let span = conditional.expression.span();
                // A `style:` directive in this form would lose the `!important`.
                if conditional.declaration.important {
                    ctx.diagnostic(MESSAGE, span);
                    continue;
                }
                let directive = conditional.directive(ctx.source);
                let fix = move_to_directive(ctx.source, attribute, &spans, index, directive);
                ctx.diagnostic_with_fix(MESSAGE, span, fix);
            }
            StyleNode::Comment(_) => {}
        }
    }
}

fn has_style_directive(el: &Element<'_>, property: &str) -> bool {
    el.attributes.iter().any(|attr| {
        matches!(
            attr,
            Attribute::Directive { kind: DirectiveKind::StyleDirective, name, .. }
                if name == property
        )
    })
}

/// Double quotes, unless the text outside of mustaches has some already.
fn directive_quote(source: &str, value: Span, mustaches: &[Span]) -> char {
    let has_double_quote = value.source_text(source).match_indices('"').any(|(i, _)| {
        let offset = value.start + i as u32;
        !mustaches
            .iter()
            .any(|m| m.start <= offset && offset < m.end)
    });
    if has_double_quote {
        '\''
    } else {
        '"'
    }
}

/// Take node `index` out of the attribute and put `directive` next to it.
fn move_to_directive(
    source: &str,
    attribute: Span,
    nodes: &[Span],
    index: usize,
    directive: String,
) -> Fix {
    if nodes.len() == 1 {
        return Fix {
            span: attribute,
            replacement: directive,
        };
    }
    let node = nodes[index];
    let removed = match nodes.get(index + 1) {
        Some(next) => Span::new(node.start, next.start),
        None => Span::new(nodes[index - 1].end, node.end),
    };
    let inserted = if index == 0 {
        (Span::empty(attribute.start), format!("{directive} "))
    } else {
        (Span::empty(attribute.end), format!(" {directive}"))
    };
    merge_edits(source, vec![(removed, String::new()), inserted])
}

/// `test ? 'color: red' : ''`, or with the branches swapped.
struct ConditionalStyle<'a> {
    expression: TemplateExpression<'a>,
    declaration: StyleDeclaration,
    consequent: Span,
    alternate: Span,
    is_consequent: bool,
}

impl<'a> ConditionalStyle<'a> {
    fn new(source: &str, expression: TemplateExpression<'a>) -> Option<Self> {
        let Expression::ConditionalExpression(ternary) = expression.ast else {
            return None;
        };
        let (Expression::StringLiteral(consequent), Expression::StringLiteral(alternate)) = (
            ternary.consequent.without_parentheses(),
            ternary.alternate.without_parentheses(),
        ) else {
            return None;
        };
        let is_consequent = alternate.value.is_empty();
        if !is_consequent && !consequent.value.is_empty() {
            return None;
        }
        let consequent = expression.file_span(consequent.span());
        let alternate = expression.file_span(alternate.span());
        let style = if is_consequent { consequent } else { alternate };
        let content = Span::new(style.start + 1, style.end - 1);
        let mut nodes = parse_style(source, content, &[])?;
        let (Some(StyleNode::Declaration(declaration)), true) = (nodes.pop(), nodes.is_empty())
        else {
            return None;
        };
        Some(Self {
            expression,
            declaration,
            consequent,
            alternate,
            is_consequent,
        })
    }

    fn directive(&self, source: &str) -> String {
        let value = self.declaration.value.source_text(source);
        let quoted = |literal: Span| {
            let quote = &source[literal.start as usize..literal.start as usize + 1];
            format!("{quote}{value}{quote}")
        };
        let null = "null".to_string();
        let (consequent, alternate) = if self.is_consequent {
            (quoted(self.consequent), null)
        } else {
            (null, quoted(self.alternate))
        };
        let whole = self.expression.span();
        let test = Span::new(whole.start, self.consequent.start).source_text(source);
        let between = Span::new(self.consequent.end, self.alternate.start).source_text(source);
        let rest = Span::new(self.alternate.end, whole.end).source_text(source);
        format!(
            "style:{}={{{test}{consequent}{between}{alternate}{rest}}}",
            self.declaration.property
        )
    }
}
