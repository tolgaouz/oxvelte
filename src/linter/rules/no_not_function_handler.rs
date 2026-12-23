//! `svelte/no-not-function-handler` — disallow non-function event handlers.
//! ⭐ Recommended

use super::attribute_parts::is_shorthand_attribute;
use super::declaration_kind;
use crate::ast::{Attribute, DirectiveKind, TemplateNode};
use crate::linter::component_program::ComponentProgram;
use crate::linter::{walk_template_nodes, LintContext, Rule};
use oxc::ast::ast::{Expression, VariableDeclarationKind};
use oxc::ast::AstKind;
use oxc::semantic::SymbolId;
use oxc::span::GetSpan;
use rustc_hash::FxHashSet;

pub struct NoNotFunctionHandler;

impl Rule for NoNotFunctionHandler {
    fn name(&self) -> &'static str {
        "svelte/no-not-function-handler"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::Element(el) = node else {
                return;
            };
            for (idx, attr) in el.attributes.iter().enumerate() {
                let is_handler = match attr {
                    Attribute::Directive { kind, .. } => {
                        matches!(kind, DirectiveKind::EventHandler)
                    }
                    Attribute::NormalAttribute { name, .. } => {
                        is_event_attribute(name) && !is_shorthand_attribute(el, idx)
                    }
                    Attribute::Spread { .. } => false,
                };
                if !is_handler {
                    continue;
                }
                let Some(program) = ctx.component_program() else {
                    return;
                };
                let meta = &el.attribute_meta[idx];
                let parts = meta.parts.iter().filter_map(|part| part.expression_span);
                for content in meta.expression_span.into_iter().chain(parts) {
                    let Some(expression) = program.expression_at(content) else {
                        continue;
                    };
                    let (Some(phrase), Some(span)) = (
                        value_phrase(&program, expression),
                        program.source_span(expression.span()),
                    ) else {
                        continue;
                    };
                    ctx.diagnostic(format!("Unexpected {phrase} in event handler."), span);
                }
            }
        });
    }
}

/// Events that take part in `on<event>` and `on<event>capture` attributes.
const EVENTS: &[&str] = &[
    "abort",
    "animationend",
    "animationiteration",
    "animationstart",
    "auxclick",
    "beforeinput",
    "beforematch",
    "beforetoggle",
    "blur",
    "cancel",
    "canplay",
    "canplaythrough",
    "change",
    "click",
    "close",
    "compositionend",
    "compositionstart",
    "compositionupdate",
    "contentvisibilityautostatechange",
    "contextmenu",
    "copy",
    "cuechange",
    "cut",
    "dblclick",
    "drag",
    "dragend",
    "dragenter",
    "dragexit",
    "dragleave",
    "dragover",
    "dragstart",
    "drop",
    "durationchange",
    "emptied",
    "encrypted",
    "ended",
    "error",
    "focus",
    "focusin",
    "focusout",
    "formdata",
    "fullscreenchange",
    "fullscreenerror",
    "gamepadconnected",
    "gamepaddisconnected",
    "gotpointercapture",
    "input",
    "introend",
    "introstart",
    "invalid",
    "keydown",
    "keypress",
    "keyup",
    "load",
    "loadeddata",
    "loadedmetadata",
    "loadstart",
    "lostpointercapture",
    "message",
    "messageerror",
    "mousedown",
    "mouseenter",
    "mouseleave",
    "mousemove",
    "mouseout",
    "mouseover",
    "mouseup",
    "outroend",
    "outrostart",
    "paste",
    "pause",
    "play",
    "playing",
    "pointercancel",
    "pointerdown",
    "pointerenter",
    "pointerleave",
    "pointermove",
    "pointerout",
    "pointerover",
    "pointerup",
    "progress",
    "ratechange",
    "reset",
    "resize",
    "scroll",
    "scrollend",
    "seeked",
    "seeking",
    "select",
    "selectionchange",
    "selectstart",
    "stalled",
    "submit",
    "suspend",
    "timeupdate",
    "toggle",
    "touchcancel",
    "touchend",
    "touchmove",
    "touchstart",
    "transitioncancel",
    "transitionend",
    "transitionrun",
    "transitionstart",
    "visibilitychange",
    "volumechange",
    "waiting",
    "wheel",
];

/// Events without a `capture` variant.
const NO_CAPTURE: &[&str] = &[
    "gamepadconnected",
    "gamepaddisconnected",
    "mouseenter",
    "mouseleave",
];

fn is_event_attribute(name: &str) -> bool {
    name.strip_prefix("on").is_some_and(|event| {
        EVENTS.contains(&event)
            || event
                .strip_suffix("capture")
                .is_some_and(|event| EVENTS.contains(&event) && !NO_CAPTURE.contains(&event))
    })
}

/// What a value that can't be a function is called, or `None` if it may be one.
/// `null` is allowed, it removes the handler.
fn non_function_phrase(expression: &Expression<'_>) -> Option<&'static str> {
    match expression.without_parentheses() {
        Expression::ArrayExpression(_) => Some("array"),
        Expression::ObjectExpression(_) => Some("object"),
        Expression::ClassExpression(_) => Some("class"),
        Expression::StringLiteral(_) | Expression::TemplateLiteral(_) => Some("string value"),
        Expression::BooleanLiteral(_) => Some("boolean value"),
        Expression::NumericLiteral(_) => Some("number value"),
        Expression::BigIntLiteral(_) => Some("bigint value"),
        Expression::RegExpLiteral(_) => Some("regex value"),
        _ => None,
    }
}

/// Like [`non_function_phrase`], but follows `const` variables to their value.
fn value_phrase<'a>(
    program: &ComponentProgram<'a>,
    expression: &'a Expression<'a>,
) -> Option<&'static str> {
    let mut expression = expression;
    let mut visited = FxHashSet::default();
    while let Expression::Identifier(identifier) = expression {
        let symbol = program
            .symbol_of(identifier)
            .or_else(|| subscribed_store(program, &identifier.name))?;
        if !visited.insert(symbol) {
            return None;
        }
        let declaration = program.semantic.scoping().symbol_declaration(symbol);
        let AstKind::VariableDeclarator(declarator) = program.semantic.nodes().kind(declaration)
        else {
            return None;
        };
        if declaration_kind(&program.semantic, declarator) != Some(VariableDeclarationKind::Const) {
            return None;
        }
        expression = declarator.init.as_ref()?;
    }
    non_function_phrase(expression)
}

/// `$store` reads the store held by the variable `store`.
fn subscribed_store(program: &ComponentProgram<'_>, name: &str) -> Option<SymbolId> {
    let scoping = program.semantic.scoping();
    scoping.find_binding(scoping.root_scope_id(), name.strip_prefix('$')?.into())
}
