//! `svelte/require-event-prefix` — require event handler props to use the `on` prefix.

use super::type_resolver::{Shape, Signature, Ty, TypeResolver};
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{Expression, TSType, TSTypeName};
use oxc::ast::AstKind;
use oxc::span::Span;

/// Return types nested deeper than this count as a value, which also stops cycles.
const MAX_DEPTH: usize = 16;

pub struct RequireEventPrefix;

impl Rule for RequireEventPrefix {
    fn name(&self) -> &'static str {
        "svelte/require-event-prefix"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        if !ctx.svelte_version.is_unknown() && !ctx.svelte_version.includes_major(5) {
            return;
        }
        let Some(semantic) = ctx.instance_semantic else {
            return;
        };
        let props: Vec<_> = semantic
            .nodes()
            .iter()
            .filter_map(|node| {
                let AstKind::VariableDeclarator(declarator) = node.kind() else {
                    return None;
                };
                let Some(Expression::CallExpression(call)) = &declarator.init else {
                    return None;
                };
                call.callee
                    .is_specific_id("$props")
                    .then_some((call.span, declarator.type_annotation.as_deref()?))
            })
            .collect();
        if props.is_empty() {
            return;
        }

        let Some(resolver) = TypeResolver::new(ctx) else {
            return;
        };
        let check = EventCheck {
            resolver: &resolver,
            check_async: ctx
                .config
                .options
                .as_ref()
                .and_then(|options| options.get(0)?.get("checkAsyncFunctions")?.as_bool())
                .unwrap_or(false),
            has_component_generics: has_component_generics(ctx),
        };
        let offset = ctx.instance_content_offset;
        let mut spans = Vec::new();
        for (call, annotation) in props {
            let props_type = resolver.resolve(&resolver.annotation(annotation, ctx));
            for property in resolver.properties(&props_type.shape) {
                if !property.name.starts_with("on") && check.is_event_like(&property.signatures) {
                    // Props declared in another file are reported on the `$props()` call.
                    spans.push(
                        property
                            .span
                            .unwrap_or(Span::new(offset + call.start, offset + call.end)),
                    );
                }
            }
        }
        for span in spans {
            ctx.diagnostic("Component event name must start with \"on\".", span);
        }
    }
}

fn has_component_generics(ctx: &LintContext<'_>) -> bool {
    [&ctx.ast.instance, &ctx.ast.module]
        .into_iter()
        .flatten()
        .any(|script| script.has_generics)
}

#[derive(Clone, Copy, PartialEq)]
enum ReturnKind {
    Void,
    Async,
    Other,
}

struct EventCheck<'r, 'a> {
    resolver: &'r TypeResolver<'a>,
    check_async: bool,
    has_component_generics: bool,
}

impl<'a> EventCheck<'_, 'a> {
    /// Whether every overload is known to return no value.
    fn is_event_like(&self, signatures: &[Signature<'a>]) -> bool {
        let kinds: Vec<ReturnKind> = signatures
            .iter()
            .map(|signature| {
                // Upstream only trusts explicit annotations in generic components.
                if self.has_component_generics
                    && !signature.return_type.is_some_and(is_explicit_no_value)
                {
                    return ReturnKind::Other;
                }
                self.return_kind(&signature.return_ty(), 0)
            })
            .collect();
        !kinds.is_empty()
            && !kinds.contains(&ReturnKind::Other)
            && (kinds.contains(&ReturnKind::Void) || self.check_async)
    }

    fn return_kind(&self, ty: &Ty<'a>, depth: usize) -> ReturnKind {
        if depth > MAX_DEPTH {
            return ReturnKind::Other;
        }
        let shape = self.resolver.resolve(ty).shape;
        match &shape {
            Shape::NoValue => ReturnKind::Void,
            Shape::Union(parts) => {
                let kinds: Vec<ReturnKind> = parts
                    .iter()
                    .filter(|part| !matches!(self.resolver.resolve(part).shape, Shape::Never))
                    .map(|part| self.return_kind(part, depth + 1))
                    .collect();
                if kinds.is_empty() || kinds.contains(&ReturnKind::Other) {
                    ReturnKind::Other
                } else if kinds.contains(&ReturnKind::Void) {
                    ReturnKind::Void
                } else {
                    ReturnKind::Async
                }
            }
            _ => match self.resolver.awaited(&shape) {
                Some(value) if self.return_kind(&value, depth + 1) != ReturnKind::Other => {
                    ReturnKind::Async
                }
                _ => ReturnKind::Other,
            },
        }
    }
}

/// `void`, `undefined`, `null`, and unions or promises of those, without following aliases.
fn is_explicit_no_value(node: &TSType<'_>) -> bool {
    match node {
        TSType::TSParenthesizedType(inner) => is_explicit_no_value(&inner.type_annotation),
        TSType::TSUnionType(union) => union.types.iter().all(is_explicit_no_value),
        TSType::TSTypeReference(reference) => {
            let is_promise = matches!(
                &reference.type_name,
                TSTypeName::IdentifierReference(id) if id.name == "Promise" || id.name == "PromiseLike"
            );
            let args = reference
                .type_arguments
                .as_ref()
                .map(|args| &args.params[..]);
            is_promise && matches!(args, Some([value]) if is_explicit_no_value(value))
        }
        TSType::TSVoidKeyword(_) | TSType::TSUndefinedKeyword(_) | TSType::TSNullKeyword(_) => true,
        _ => false,
    }
}
