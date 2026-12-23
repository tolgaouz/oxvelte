//! `svelte/no-unused-class-name` — disallow class names in the template that are not
//! defined in the `<style>` block.

use super::css_selector::{simple_selectors, SelectorKind};
use super::name_pattern::name_patterns;
use super::postcss::{self, Node, NodeKind, Syntax};
use super::valid_style_parse::style_syntax;
use crate::ast::{Attribute, AttributeValue, AttributeValuePart, DirectiveKind, TemplateNode};
use crate::linter::{walk_template_nodes, LintContext, Rule};
use std::collections::HashSet;
pub struct NoUnusedClassName;

impl Rule for NoUnusedClassName {
    fn name(&self) -> &'static str {
        "svelte/no-unused-class-name"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let option = ctx.config.options.as_ref().and_then(|v| v.get(0));
        let allowed = name_patterns(option.and_then(|v| v.get("allowedClassNames")));
        let mut css_classes = HashSet::new();
        if let Some(style) = &ctx.ast.css {
            // Without a parsed stylesheet there is no way to know what it uses.
            let Some(syntax) = style_syntax(style) else {
                return;
            };
            let Ok(nodes) = postcss::parse(&style.content, syntax) else {
                return;
            };
            collect_css_classes(&nodes, &style.content, syntax, &mut css_classes);
        }

        walk_template_nodes(&ctx.ast.html, &mut |node| {
            if let TemplateNode::Element(el) = node {
                // Components and `<svelte:*>` specials that don't render a DOM
                // node accept a `class` *prop* rather than a class attribute —
                // matching them against this component's CSS would produce
                // false positives. Only inspect HTML elements and
                // `<svelte:element>`.
                match el.kind() {
                    crate::ast::ElementKind::Html => {}
                    crate::ast::ElementKind::SvelteSpecial(crate::ast::SvelteSpecial::Element) => {}
                    _ => return,
                }
                let mut element_classes = Vec::new();

                for attr in &el.attributes {
                    match attr {
                        Attribute::NormalAttribute { name, value, .. } if name == "class" => {
                            let mut add = |text: &str| {
                                element_classes.extend(text.split_whitespace().map(String::from));
                            };
                            match value {
                                AttributeValue::Static(text) => add(text),
                                AttributeValue::Concat(parts) => {
                                    for part in parts {
                                        if let AttributeValuePart::Static(text) = part {
                                            add(text);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        Attribute::Directive {
                            kind: DirectiveKind::Class,
                            name: cls_name,
                            ..
                        } => {
                            element_classes.push(cls_name.clone());
                        }
                        _ => {}
                    }
                }

                for cls in &element_classes {
                    if css_classes.contains(cls.as_str())
                        || allowed.iter().any(|pattern| pattern.matches(cls))
                    {
                        continue;
                    }
                    ctx.diagnostic(format!("Unused class \"{}\".", cls), el.span);
                }
            }
        });
    }
}

fn collect_css_classes(
    nodes: &[Node<'_>],
    css: &str,
    syntax: Syntax,
    classes: &mut HashSet<String>,
) {
    for node in nodes {
        match &node.kind {
            NodeKind::Rule { selector, nodes } => {
                let selectors = simple_selectors(selector.source_text(css), syntax, true);
                classes.extend(
                    selectors
                        .into_iter()
                        .filter(|selector| selector.kind == SelectorKind::Class)
                        .map(|selector| selector.name),
                );
                collect_css_classes(nodes, css, syntax, classes);
            }
            NodeKind::AtRule(nodes) => collect_css_classes(nodes, css, syntax, classes),
            NodeKind::NestedDeclaration | NodeKind::Declaration(_) | NodeKind::Comment => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(css: &str) -> Vec<String> {
        let nodes = postcss::parse(css, Syntax::Css).unwrap_or_default();
        let mut classes = HashSet::new();
        collect_css_classes(&nodes, css, Syntax::Css, &mut classes);
        let mut classes: Vec<_> = classes.into_iter().collect();
        classes.sort();
        classes
    }

    #[test]
    fn ignores_declaration_strings_and_urls() {
        assert_eq!(
            classes(r#".used { content: ".not-a-selector"; background: url(".also-not"); }"#),
            ["used"]
        );
    }

    #[test]
    fn descends_into_selector_pseudos_and_at_rules() {
        assert_eq!(
            classes(":global(.global) :is(.a, .b) :not(.c) {} @media print { .d { .e {} } }"),
            ["a", "b", "c", "d", "e", "global"]
        );
    }
}
