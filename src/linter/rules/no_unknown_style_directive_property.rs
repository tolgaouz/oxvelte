//! `svelte/no-unknown-style-directive-property` — disallow unknown CSS properties in style directives.
//! ⭐ Recommended

use super::name_pattern::name_patterns;
use super::style_attribute::vendor_prefix;
use crate::ast::{Attribute, DirectiveKind, TemplateNode};
use crate::linter::{walk_template_nodes, LintContext, Rule};
use rustc_hash::FxHashSet;
use std::sync::OnceLock;

#[derive(serde::Deserialize)]
struct KnownCssProperties {
    properties: Vec<String>,
}

fn known_css_properties() -> &'static FxHashSet<String> {
    static PROPERTIES: OnceLock<FxHashSet<String>> = OnceLock::new();
    PROPERTIES.get_or_init(|| {
        let data: KnownCssProperties =
            serde_json::from_str(include_str!("known_css_properties_0_37_0.json"))
                .expect("known-css-properties 0.37.0 data should be valid JSON");
        data.properties.into_iter().collect()
    })
}

pub struct NoUnknownStyleDirectiveProperty;

impl Rule for NoUnknownStyleDirectiveProperty {
    fn name(&self) -> &'static str {
        "svelte/no-unknown-style-directive-property"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let option = ctx
            .config
            .options
            .as_ref()
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first());

        let ignore_properties = name_patterns(option.and_then(|v| v.get("ignoreProperties")));
        let ignore_prefixed = option
            .and_then(|v| v.get("ignorePrefixed"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::Element(element) = node else {
                return;
            };
            for (attribute, meta) in element.attributes.iter().zip(&element.attribute_meta) {
                let Attribute::Directive {
                    kind: DirectiveKind::StyleDirective,
                    name,
                    span,
                    ..
                } = attribute
                else {
                    continue;
                };
                let is_valid = name.starts_with("--")
                    || known_css_properties().contains(name)
                    || ignore_properties
                        .iter()
                        .any(|pattern| pattern.matches(name))
                    || (ignore_prefixed && !vendor_prefix(name).is_empty());
                if !is_valid {
                    ctx.diagnostic(
                        format!("Unexpected unknown style directive property '{name}'."),
                        meta.directive_subject_span.unwrap_or(*span),
                    );
                }
            }
        });
    }
}
