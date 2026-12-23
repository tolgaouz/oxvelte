//! `svelte/no-dupe-style-properties` — disallow duplicate style properties.
//! ⭐ Recommended

use super::style_attribute::style_property_groups;
use crate::ast::TemplateNode;
use crate::linter::{walk_template_nodes, LintContext, Rule};
use oxc::span::Span;
use rustc_hash::{FxHashMap, FxHashSet};

pub struct NoDupeStyleProperties;

impl Rule for NoDupeStyleProperties {
    fn name(&self) -> &'static str {
        "svelte/no-dupe-style-properties"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::Element(element) = node else {
                return;
            };
            let mut reported = FxHashSet::default();
            let mut declared: FxHashMap<String, Span> = FxHashMap::default();
            for group in style_property_groups(ctx.source, element) {
                for property in &group {
                    let Some(&previous) = declared.get(&property.name) else {
                        continue;
                    };
                    for span in [previous, property.span] {
                        if reported.insert(span) {
                            ctx.diagnostic(
                                format!("Duplicate property '{}'.", property.name),
                                span,
                            );
                        }
                    }
                }
                declared.extend(
                    group
                        .into_iter()
                        .map(|property| (property.name, property.span)),
                );
            }
        });
    }
}
