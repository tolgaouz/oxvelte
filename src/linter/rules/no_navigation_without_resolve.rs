//! `svelte/no-navigation-without-resolve` — disallow internal navigation (links,
//! `goto()`, `pushState()`, `replaceState()`) without a `resolve()`.
//! ⭐ Recommended

use super::reference_tracker::{property_name, Trace};
use super::resolved_pathname::{is_resolved_pathname, is_resolved_pathname_variable};
use super::static_value::{static_value, StaticValue};
use super::sveltekit::{
    contains_absolute_url, is_absolute_url, is_empty_string, navigation_calls, option_flag,
    path_references, uses_kit,
};
use crate::ast::{Attribute, AttributeValue, AttributeValuePart, Element, TemplateNode};
use crate::linter::component_program::{value_start, ComponentProgram, ValueStart};
use crate::linter::{walk_template_nodes, LintContext, Rule};
use oxc::ast::ast::{
    ArrayExpression, ArrayExpressionElement, BindingPattern, Expression, IdentifierReference,
    ObjectExpression, ObjectPropertyKind,
};
use oxc::semantic::SymbolId;
use oxc::span::{GetSpan, Span};
use oxc::syntax::operator::BinaryOperator;
use rustc_hash::FxHashSet;

pub struct NoNavigationWithoutResolve;

impl Rule for NoNavigationWithoutResolve {
    fn name(&self) -> &'static str {
        "svelte/no-navigation-without-resolve"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn applies_to_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let check_links = !option_flag(ctx, "ignoreLinks");
        if !uses_kit(ctx, 1..=3) {
            return;
        }
        let Some(program) = ctx.component_program() else {
            return;
        };
        let mut checker = Checker {
            program: &program,
            resolve_references: path_references(&program, |name| {
                matches!(name, "resolve" | "asset").then_some(Trace::Read)
            }),
            visited: FxHashSet::default(),
            allowed: Allowed::default(),
        };

        for navigation in navigation_calls(&program) {
            let ignore_option = match navigation.name.as_str() {
                "goto" => "ignoreGoto",
                "pushState" => "ignorePushState",
                _ => "ignoreReplaceState",
            };
            if option_flag(ctx, ignore_option) {
                continue;
            }
            let allowed = Allowed {
                empty: navigation.name != "goto",
                ..Allowed::default()
            };
            let Some(url) = navigation.call.arguments.first() else {
                continue;
            };
            if url
                .as_expression()
                .is_some_and(|url| checker.check(url, allowed))
            {
                continue;
            }
            if let Some(span) = program.source_span(url.span()) {
                ctx.diagnostic(
                    format!("Unexpected {}() call without resolve().", navigation.name),
                    span,
                );
            }
        }

        if check_links {
            walk_template_nodes(&ctx.ast.html, &mut |node| {
                let TemplateNode::Element(element) = node else {
                    return;
                };
                if element.name != "a" || has_rel_external(&program, element) {
                    return;
                }
                for (index, attribute) in element.attributes.iter().enumerate() {
                    let Attribute::NormalAttribute { name, span, .. } = attribute else {
                        continue;
                    };
                    if name.trim() == "href" && !checker.check_link(element, index) {
                        ctx.diagnostic("Unexpected href link without resolve().", *span);
                    }
                }
            });
        }
    }
}

/// Whether `rel` is known to contain the token `external`.
fn has_rel_external(program: &ComponentProgram<'_>, element: &Element<'_>) -> bool {
    let rel = element.attributes.iter().zip(&element.attribute_meta).find(
        |(attribute, _)| matches!(attribute, Attribute::NormalAttribute { name, .. } if name.trim() == "rel"),
    );
    let Some((Attribute::NormalAttribute { value, .. }, meta)) = rel else {
        return false;
    };
    let text_at = |span: Option<Span>| {
        span.and_then(|span| program.expression_at(span))
            .map_or(UNKNOWN_TEXT.to_string(), |expression| {
                known_text(program, expression)
            })
    };
    let value = match value {
        AttributeValue::True => return false,
        AttributeValue::Static(value) => value.clone(),
        AttributeValue::Expression(_) => text_at(meta.expression_span),
        AttributeValue::Concat(parts) => parts
            .iter()
            .zip(&meta.parts)
            .map(|(part, meta)| match part {
                AttributeValuePart::Static(value) => value.clone(),
                AttributeValuePart::Expression(_) => text_at(meta.expression_span),
            })
            .collect(),
    };
    value.split_whitespace().any(|token| token == "external")
}

/// Stands for text we can't know. It could extend a neighboring token, so it must
/// not look like a token boundary.
const UNKNOWN_TEXT: &str = "\0";

fn known_text(program: &ComponentProgram<'_>, expression: &Expression<'_>) -> String {
    if let Some(StaticValue::String(value)) = static_value(expression, Some(&program.semantic)) {
        return value;
    }
    let Expression::TemplateLiteral(template) = expression else {
        return UNKNOWN_TEXT.to_string();
    };
    let mut text = String::new();
    for (index, quasi) in template.quasis.iter().enumerate() {
        let cooked = quasi.value.cooked.and_then(|text| text.as_str());
        text.push_str(cooked.unwrap_or(&quasi.value.raw));
        if let Some(embedded) = template.expressions.get(index) {
            text.push_str(&known_text(program, embedded));
        }
    }
    text
}

/// URLs that are fine without `resolve()`.
#[derive(Clone, Copy, Default)]
struct Allowed {
    absolute: bool,
    empty: bool,
    fragment: bool,
    nullish: bool,
}

struct Checker<'p, 'a> {
    program: &'p ComponentProgram<'a>,
    resolve_references: FxHashSet<Span>,
    /// Identifiers already looked up for the current URL. Each one resolves only
    /// once, which also stops cycles.
    visited: FxHashSet<Span>,
    allowed: Allowed,
}

/// What an object literal assigns to a property.
enum PropertyLookup<'a> {
    Found(&'a Expression<'a>),
    Absent,
    /// Possibly set, by a spread or a computed key we can't resolve.
    Unknown,
}

impl<'a> Checker<'_, 'a> {
    fn check(&mut self, url: &'a Expression<'a>, allowed: Allowed) -> bool {
        self.visited.clear();
        self.allowed = allowed;
        self.is_value_allowed(url)
    }

    fn check_link(&mut self, element: &Element<'_>, index: usize) -> bool {
        match value_start(element, index) {
            None => true,
            Some(ValueStart::Text { value, .. }) => {
                is_absolute_url(value) || value.starts_with('#')
            }
            Some(ValueStart::Expression { content, .. }) => {
                let allowed = Allowed {
                    absolute: true,
                    empty: false,
                    fragment: true,
                    nullish: true,
                };
                self.program
                    .expression_at(content)
                    .is_none_or(|url| self.check(url, allowed))
            }
        }
    }

    fn is_value_allowed(&mut self, value: &'a Expression<'a>) -> bool {
        match value {
            Expression::Identifier(identifier) => {
                if let Some(symbol) = self.find_variable(identifier) {
                    if let Some(declarator) = self.program.plain_declarator(symbol) {
                        return is_resolved_pathname_variable(
                            self.program,
                            symbol,
                            self.allowed.nullish,
                        ) || declarator
                            .init
                            .as_ref()
                            .is_some_and(|init| self.is_value_allowed(init));
                    }
                    if self.is_each_item_allowed(symbol, None) {
                        return true;
                    }
                }
            }
            Expression::StaticMemberExpression(_) | Expression::ComputedMemberExpression(_) => {
                if self.is_member_allowed(value) {
                    return true;
                }
            }
            Expression::ConditionalExpression(conditional) => {
                return self.is_value_allowed(&conditional.consequent)
                    && self.is_value_allowed(&conditional.alternate);
            }
            _ => {}
        }
        (self.allowed.absolute && contains_absolute_url(value))
            || (self.allowed.empty && is_empty_string(value))
            || (self.allowed.fragment && self.is_fragment(value))
            || (self.allowed.nullish && is_nullish(value))
            || is_resolved_pathname(self.program, value, self.allowed.nullish)
            || self.is_resolve_call(value)
    }

    /// Check every value an `{#each}` variable (or its member `key`) can take.
    fn is_each_item_allowed(&mut self, symbol: SymbolId, key: Option<&str>) -> bool {
        let Some(each) = self.program.each_binding(symbol) else {
            return false;
        };
        let Some(array) = self.resolve_array(each.array) else {
            return false;
        };
        array.elements.iter().all(|element| {
            let mut bound = element
                .as_expression()
                .and_then(|element| self.destructured_value(each.pattern, element, symbol));
            if let Some(key) = key {
                bound = bound.and_then(|bound| self.access(bound, key));
            }
            bound.is_some_and(|bound| self.is_value_allowed(bound))
        })
    }

    fn is_member_allowed(&mut self, value: &'a Expression<'a>) -> bool {
        let Some((object, key)) = self.member_access(value) else {
            return false;
        };
        let object = if let Expression::Identifier(identifier) = object {
            let Some(symbol) = self.find_variable(identifier) else {
                return false;
            };
            if self.is_each_item_allowed(symbol, Some(&key)) {
                return true;
            }
            let declarator = self.program.plain_declarator(symbol);
            let Some(init) = declarator.and_then(|declarator| declarator.init.as_ref()) else {
                return false;
            };
            init
        } else {
            object
        };
        self.access(object, &key)
            .is_some_and(|target| self.is_value_allowed(target))
    }

    fn find_variable(&mut self, identifier: &IdentifierReference<'_>) -> Option<SymbolId> {
        if !self.visited.insert(identifier.span) {
            return None;
        }
        self.program.symbol_of(identifier)
    }

    fn variable_init(
        &mut self,
        identifier: &IdentifierReference<'_>,
    ) -> Option<&'a Expression<'a>> {
        let symbol = self.find_variable(identifier)?;
        self.program.plain_declarator(symbol)?.init.as_ref()
    }

    /// The object and property name of a member expression.
    fn member_access(&self, value: &'a Expression<'a>) -> Option<(&'a Expression<'a>, String)> {
        match value {
            Expression::StaticMemberExpression(member) => {
                Some((&member.object, member.property.name.to_string()))
            }
            Expression::ComputedMemberExpression(member) => {
                let key = static_value(&member.expression, Some(&self.program.semantic))?;
                Some((&member.object, key.to_js_string()))
            }
            _ => None,
        }
    }

    /// The value that `symbol` gets when `pattern` destructures `value`.
    fn destructured_value(
        &mut self,
        pattern: &BindingPattern<'_>,
        value: &'a Expression<'a>,
        symbol: SymbolId,
    ) -> Option<&'a Expression<'a>> {
        match pattern {
            BindingPattern::BindingIdentifier(identifier) => {
                (identifier.symbol_id() == symbol).then_some(value)
            }
            BindingPattern::ObjectPattern(object) => {
                object.properties.iter().find_map(|property| {
                    let semantic = Some(&self.program.semantic);
                    let key = property_name(&property.key, semantic)?;
                    let value = self.object_property(value, &key)?;
                    self.destructured_value(&property.value, value, symbol)
                })
            }
            BindingPattern::ArrayPattern(array) => {
                array
                    .elements
                    .iter()
                    .enumerate()
                    .find_map(|(index, element)| {
                        let value = self.array_element(value, index)?;
                        self.destructured_value(element.as_binding_pattern()?, value, symbol)
                    })
            }
            BindingPattern::AssignmentPattern(_) => None,
        }
    }

    fn access(&mut self, value: &'a Expression<'a>, key: &str) -> Option<&'a Expression<'a>> {
        match array_index(key) {
            Some(index) => self.array_element(value, index),
            None => self.object_property(value, key),
        }
    }

    fn array_element(
        &mut self,
        value: &'a Expression<'a>,
        index: usize,
    ) -> Option<&'a Expression<'a>> {
        let array = self.resolve_array(value)?;
        self.flatten_elements(array, index)?
            .get(index)
            .copied()
            .flatten()
    }

    /// The first `index + 1` elements with spreads expanded, holes are `None`.
    /// `None` when a spread before that has an unknown length.
    fn flatten_elements(
        &mut self,
        array: &'a ArrayExpression<'a>,
        index: usize,
    ) -> Option<Vec<Option<&'a Expression<'a>>>> {
        let mut flattened = Vec::new();
        for element in &array.elements {
            if flattened.len() > index {
                break;
            }
            match element {
                ArrayExpressionElement::SpreadElement(spread) => {
                    let array = self.resolve_array(&spread.argument)?;
                    flattened.extend(self.flatten_elements(array, index - flattened.len())?);
                }
                element => flattened.push(element.as_expression()),
            }
        }
        Some(flattened)
    }

    fn object_property(
        &mut self,
        value: &'a Expression<'a>,
        key: &str,
    ) -> Option<&'a Expression<'a>> {
        match self.lookup_property(value, key) {
            PropertyLookup::Found(value) => Some(value),
            PropertyLookup::Absent | PropertyLookup::Unknown => None,
        }
    }

    /// The last write wins, but one we can't resolve hides everything before it.
    fn lookup_property(&mut self, value: &'a Expression<'a>, key: &str) -> PropertyLookup<'a> {
        let Some(object) = self.resolve_object(value) else {
            return PropertyLookup::Unknown;
        };
        let mut result = PropertyLookup::Absent;
        for property in &object.properties {
            match property {
                ObjectPropertyKind::SpreadProperty(spread) => {
                    match self.lookup_property(&spread.argument, key) {
                        PropertyLookup::Absent => {}
                        lookup => result = lookup,
                    }
                }
                ObjectPropertyKind::ObjectProperty(property) => {
                    let semantic = Some(&self.program.semantic);
                    match property_name(&property.key, semantic) {
                        Some(name) if name == key => {
                            result = PropertyLookup::Found(&property.value);
                        }
                        Some(_) => {}
                        None => result = PropertyLookup::Unknown,
                    }
                }
                ObjectPropertyKind::MethodProperty(method) => {
                    let name = property_name(&method.key, Some(&self.program.semantic));
                    if name.is_none_or(|name| name == key) {
                        result = PropertyLookup::Unknown;
                    }
                }
            }
        }
        result
    }

    fn resolve_array(&mut self, value: &'a Expression<'a>) -> Option<&'a ArrayExpression<'a>> {
        match value {
            Expression::ArrayExpression(array) => Some(array),
            _ => {
                let source = self.literal_source(value)?;
                self.resolve_array(source)
            }
        }
    }

    fn resolve_object(&mut self, value: &'a Expression<'a>) -> Option<&'a ObjectExpression<'a>> {
        match value {
            Expression::ObjectExpression(object) => Some(object),
            _ => {
                let source = self.literal_source(value)?;
                self.resolve_object(source)
            }
        }
    }

    /// One step from a variable or member expression towards the literal behind it.
    fn literal_source(&mut self, value: &'a Expression<'a>) -> Option<&'a Expression<'a>> {
        if let Expression::Identifier(identifier) = value {
            return self.variable_init(identifier);
        }
        let (object, key) = self.member_access(value)?;
        self.access(object, &key)
    }

    fn is_resolve_call(&self, value: &Expression<'_>) -> bool {
        let Expression::CallExpression(call) = value else {
            return false;
        };
        match &call.callee {
            Expression::Identifier(callee) => self.resolve_references.contains(&callee.span),
            Expression::StaticMemberExpression(callee) => {
                self.resolve_references.contains(&callee.property.span)
            }
            _ => false,
        }
    }

    /// Whether the URL starts with `#`.
    fn is_fragment(&mut self, value: &'a Expression<'a>) -> bool {
        match value {
            Expression::StringLiteral(literal) => literal.value.starts_with('#'),
            Expression::TemplateLiteral(template) => {
                template
                    .expressions
                    .first()
                    .is_some_and(|first| self.is_fragment(first))
                    || template
                        .quasis
                        .first()
                        .is_some_and(|first| first.value.raw.starts_with('#'))
            }
            Expression::BinaryExpression(binary) => {
                binary.operator == BinaryOperator::Addition && self.is_fragment(&binary.left)
            }
            Expression::Identifier(identifier) => self
                .variable_init(identifier)
                .is_some_and(|init| self.is_fragment(init)),
            _ => false,
        }
    }
}

fn is_nullish(value: &Expression<'_>) -> bool {
    matches!(value, Expression::NullLiteral(_)) || value.is_specific_id("undefined")
}

/// The index a canonical array key like `"0"` refers to.
fn array_index(key: &str) -> Option<usize> {
    let index: usize = key.parse().ok()?;
    (index.to_string() == key).then_some(index)
}
