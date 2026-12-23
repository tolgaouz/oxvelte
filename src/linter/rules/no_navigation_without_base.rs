//! `svelte/no-navigation-without-base` — disallow using navigation (links, `goto`,
//! `pushState`, `replaceState`) without the base path.

use super::no_goto_without_base::leading_expression;
use super::reference_tracker::Trace;
use super::sveltekit::{
    contains_absolute_url, is_absolute_url, is_empty_string, navigation_calls, option_flag,
    path_references, uses_kit,
};
use crate::ast::{Attribute, TemplateNode};
use crate::linter::component_program::{value_start, ComponentProgram, ValueStart};
use crate::linter::{walk_template_nodes, LintContext, Rule};
use oxc::ast::ast::Expression;
use oxc::span::{GetSpan, Span};
use rustc_hash::FxHashSet;

pub struct NoNavigationWithoutBase;

impl Rule for NoNavigationWithoutBase {
    fn name(&self) -> &'static str {
        "svelte/no-navigation-without-base"
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let check_links = !option_flag(ctx, "ignoreLinks");
        if !uses_kit(ctx, 1..=2) {
            return;
        }
        let Some(program) = ctx.component_program() else {
            return;
        };
        let base_references =
            path_references(&program, |name| (name == "base").then_some(Trace::Read));

        for navigation in navigation_calls(&program) {
            let ignore_option = match navigation.name.as_str() {
                "goto" => "ignoreGoto",
                "pushState" => "ignorePushState",
                _ => "ignoreReplaceState",
            };
            if option_flag(ctx, ignore_option) {
                continue;
            }
            let Some(url) = navigation.call.arguments.first() else {
                continue;
            };
            let is_allowed = url.as_expression().is_some_and(|url| {
                (navigation.name != "goto" && is_empty_string(url))
                    || starts_with_base(&program, url, &base_references)
            });
            if is_allowed {
                continue;
            }
            if let Some(span) = program.source_span(url.span()) {
                ctx.diagnostic(
                    format!(
                        "Found a {}() call with a url that isn't prefixed with the base path.",
                        navigation.name
                    ),
                    span,
                );
            }
        }

        if check_links {
            walk_template_nodes(&ctx.ast.html, &mut |node| {
                let TemplateNode::Element(element) = node else {
                    return;
                };
                if element.name != "a" {
                    return;
                }
                for (index, attribute) in element.attributes.iter().enumerate() {
                    // The shorthand `{href}` is not checked, like upstream.
                    let is_href = matches!(
                        attribute,
                        Attribute::NormalAttribute { name, .. } if name == "href"
                    ) && element.attribute_meta[index].equals_span.is_some();
                    if !is_href {
                        continue;
                    }
                    let (is_allowed, span) = match value_start(element, index) {
                        None => continue,
                        Some(ValueStart::Text { value, span }) => {
                            (is_absolute_url(value) || value.starts_with('#'), span)
                        }
                        Some(ValueStart::Expression { content, mustache }) => {
                            let Some(url) = program.expression_at(content) else {
                                continue;
                            };
                            let is_allowed = starts_with_base(&program, url, &base_references)
                                || contains_absolute_url(url)
                                || is_fragment(url);
                            (is_allowed, mustache)
                        }
                    };
                    if !is_allowed {
                        ctx.diagnostic(
                            "Found a link with a url that isn't prefixed with the base path.",
                            span,
                        );
                    }
                }
            });
        }
    }
}

fn starts_with_base(
    program: &ComponentProgram<'_>,
    url: &Expression<'_>,
    base_references: &FxHashSet<Span>,
) -> bool {
    prefix_variable(program, url, &mut FxHashSet::default())
        .is_some_and(|prefix| base_references.contains(&prefix))
}

/// The span of the identifier that a URL starts with, following variables.
/// `visited` stops at variables that refer to themselves.
fn prefix_variable(
    program: &ComponentProgram<'_>,
    url: &Expression<'_>,
    visited: &mut FxHashSet<Span>,
) -> Option<Span> {
    match url {
        Expression::BinaryExpression(binary) => prefix_variable(program, &binary.left, visited),
        Expression::StaticMemberExpression(member) => Some(member.property.span),
        Expression::TemplateLiteral(template) => {
            prefix_variable(program, leading_expression(template)?, visited)
        }
        Expression::Identifier(identifier) => {
            let init = visited
                .insert(identifier.span)
                .then(|| program.symbol_of(identifier))
                .flatten()
                .and_then(|symbol| program.plain_declarator(symbol)?.init.as_ref());
            init.and_then(|init| prefix_variable(program, init, visited))
                .or(Some(identifier.span))
        }
        _ => None,
    }
}

fn is_fragment(url: &Expression<'_>) -> bool {
    match url {
        Expression::StringLiteral(literal) => literal.value.starts_with('#'),
        Expression::BinaryExpression(binary) => is_fragment(&binary.left),
        Expression::TemplateLiteral(template) => {
            template.expressions.first().is_some_and(is_fragment)
                || template
                    .quasis
                    .first()
                    .is_some_and(|first| first.value.raw.starts_with('#'))
        }
        _ => false,
    }
}
