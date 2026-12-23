//! `svelte/no-bind-value-on-checkable-inputs` — disallow useless `bind:value` on
//! `<input type="checkbox">` and `<input type="radio">`.

use super::static_value::{static_value, StaticValue};
use crate::ast::{
    Attribute, AttributeValue, AttributeValuePart, DirectiveKind, Element, TemplateNode,
};
use crate::linter::{walk_template_nodes, LintContext, Rule};
use oxc::semantic::Semantic;

pub struct NoBindValueOnCheckableInputs;

impl Rule for NoBindValueOnCheckableInputs {
    fn name(&self) -> &'static str {
        "svelte/no-bind-value-on-checkable-inputs"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let semantic = ctx.instance_semantic;
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::Element(el) = node else {
                return;
            };
            if el.name != "input" {
                return;
            }
            let message = match input_type(el, semantic).as_deref() {
                Some("checkbox") => "`bind:value` does not work on checkbox inputs. Did you mean `bind:checked` or `bind:group`?",
                Some("radio") => "`bind:value` does not work on radio inputs. Did you mean `bind:group`?",
                _ => return,
            };
            let bind_value = el.attributes.iter().find_map(|attr| match attr {
                Attribute::Directive {
                    kind: DirectiveKind::Binding,
                    name,
                    span,
                    ..
                } if name == "value" => Some(*span),
                _ => None,
            });
            if let Some(span) = bind_value {
                ctx.diagnostic(message, span);
            }
        });
    }
}

/// Lowercased static value of the `type` attribute.
fn input_type(el: &Element<'_>, semantic: Option<&Semantic<'_>>) -> Option<String> {
    let (idx, value) = el
        .attributes
        .iter()
        .enumerate()
        .find_map(|(idx, attr)| match attr {
            Attribute::NormalAttribute { name, value, .. } if name.eq_ignore_ascii_case("type") => {
                Some((idx, value))
            }
            _ => None,
        })?;
    // `{type}` shorthand is a dynamic type.
    el.attribute_meta.get(idx)?.equals_span?;
    let expression = match value {
        AttributeValue::Static(text) => return Some(text.to_lowercase()),
        AttributeValue::Expression(_) => el.attribute_expression_ast(idx)?,
        AttributeValue::Concat(parts) => match parts.as_slice() {
            [AttributeValuePart::Static(text)] => return Some(text.to_lowercase()),
            [AttributeValuePart::Expression(_)] => el.attribute_part_expression_ast(idx, 0)?,
            _ => return None,
        },
        AttributeValue::True => return None,
    };
    match static_value(expression, semantic)? {
        StaticValue::String(text) => Some(text.to_lowercase()),
        _ => None,
    }
}
