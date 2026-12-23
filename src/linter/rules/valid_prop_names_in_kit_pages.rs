//! `svelte/valid-prop-names-in-kit-pages` — disallow invalid props in SvelteKit
//! route components.
//! ⭐ Recommended

use super::sveltekit::route_component;
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{BindingPattern, Expression, PropertyKey, VariableDeclarator};
use oxc::ast::AstKind;
use oxc::semantic::{NodeId, Semantic};
use oxc::span::Span;

const LEGACY_PROPS: &[&str] = &["data", "form", "params", "snapshot", "errors"];
const PAGE_PROPS: &[&str] = &["data", "form", "params", "snapshot"];
const LAYOUT_PROPS: &[&str] = &["data", "form", "params", "snapshot", "children"];
const ERROR_PROPS: &[&str] = &["error"];

pub struct ValidPropNamesInKitPages;

impl Rule for ValidPropNamesInKitPages {
    fn name(&self) -> &'static str {
        "svelte/valid-prop-names-in-kit-pages"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(semantic) = ctx.instance_semantic else {
            return;
        };
        let Some(component) = route_component(ctx) else {
            return;
        };
        // Ranges like `catalog:` say nothing about the version, assume the current one.
        let version = &ctx.svelte_version;
        let is_svelte5 =
            version.includes_major(5) || !(version.includes_major(3) || version.includes_major(4));
        let rune_props = match component {
            "+layout.svelte" if is_svelte5 => LAYOUT_PROPS,
            "+error.svelte" if is_svelte5 => ERROR_PROPS,
            _ => PAGE_PROPS,
        };

        let mut invalid = Vec::new();
        for node in semantic.nodes().iter() {
            let AstKind::VariableDeclarator(declarator) = node.kind() else {
                continue;
            };
            // Svelte 3 and 4: `export let foo` or `export let { foo } = bar`
            if is_exported(semantic, node.id()) {
                match &declarator.id {
                    BindingPattern::BindingIdentifier(identifier) => {
                        if !LEGACY_PROPS.contains(&identifier.name.as_str()) {
                            invalid.push(declarator.span);
                        }
                    }
                    _ => invalid.extend(invalid_keys(declarator, LEGACY_PROPS)),
                }
            }
            // Svelte 5: `let { foo } = $props()`
            if is_props_call(declarator) {
                invalid.extend(invalid_keys(declarator, rune_props));
            }
        }

        let offset = ctx.instance_content_offset;
        for span in invalid {
            ctx.diagnostic(
                "disallow invalid props in SvelteKit route components.",
                Span::new(offset + span.start, offset + span.end),
            );
        }
    }
}

fn is_exported(semantic: &Semantic<'_>, declarator: NodeId) -> bool {
    let nodes = semantic.nodes();
    let declaration = nodes.parent_id(declarator);
    matches!(
        nodes.parent_kind(declaration),
        AstKind::ExportDeclaration(_)
    )
}

fn is_props_call(declarator: &VariableDeclarator<'_>) -> bool {
    matches!(
        &declarator.init,
        Some(Expression::CallExpression(call)) if call.callee.is_specific_id("$props")
    )
}

/// Spans of the destructured property names that are not in `expected`.
fn invalid_keys<'d>(
    declarator: &'d VariableDeclarator<'_>,
    expected: &'d [&'d str],
) -> impl Iterator<Item = Span> + 'd {
    let properties = match &declarator.id {
        BindingPattern::ObjectPattern(object) => object.properties.as_slice(),
        _ => &[],
    };
    properties
        .iter()
        .filter_map(move |property| match &property.key {
            PropertyKey::StaticIdentifier(key) if !expected.contains(&key.name.as_str()) => {
                Some(key.span)
            }
            _ => None,
        })
}
