//! Port of `parseStyleAttributeValue` from eslint-plugin-svelte's css-utils:
//! the declarations of a `style="..."` attribute with their source positions.

use super::postcss::{self, NodeKind, Syntax};
use crate::ast::{Attribute, AttributeMeta, AttributeValue, DirectiveKind, Element};
use oxc::ast::ast::Expression;
use oxc::span::{GetSpan, Span};

pub(super) struct StyleRoot {
    pub(super) nodes: Vec<StyleNode>,
}

pub(super) enum StyleNode {
    Declaration(StyleDeclaration),
    Comment(Span),
    Inline(StyleInline),
}

pub(super) struct StyleDeclaration {
    pub(super) prop: StyleProperty,
    pub(super) span: Span,
    /// The property name contains `{...}`.
    pub(super) has_interpolated_prop: bool,
    /// A `{...}` is neither in the property name nor in the value.
    pub(super) has_unknown_interpolation: bool,
}

#[derive(Clone)]
pub(super) struct StyleProperty {
    pub(super) name: String,
    pub(super) span: Span,
}

/// A `{...}` that stands where a declaration could be.
pub(super) struct StyleInline {
    pub(super) span: Span,
    /// The styles in each string the expression can evaluate to.
    styles: Vec<StyleRoot>,
}

/// An expression whose AST spans start `offset` bytes before the source file's.
#[derive(Clone, Copy)]
struct Interpolation<'a> {
    expression: Option<&'a Expression<'a>>,
    offset: i64,
    /// Range that decides which declaration the interpolation belongs to.
    span: Span,
    /// Range to report.
    report_span: Span,
}

/// Whether this is `{style}`, which upstream treats as another kind of attribute.
pub(super) fn is_shorthand(meta: &AttributeMeta<'_>) -> bool {
    meta.equals_span.is_none() && meta.mustache_span.is_some()
}

/// Parse the value of a `style` attribute. `None` when it can't be analyzed.
pub(super) fn parse_style_attribute<'a>(
    source: &str,
    value: &AttributeValue,
    meta: &AttributeMeta<'a>,
) -> Option<StyleRoot> {
    let mut span = meta.value_span?;
    let mut interpolations = Vec::new();
    match value {
        AttributeValue::True => return None,
        AttributeValue::Static(_) => {}
        AttributeValue::Expression(_) => {
            span = meta.mustache_span?;
            interpolations.extend(interpolation(
                source,
                span,
                meta.expression_span,
                meta.expression_ast,
            ));
        }
        AttributeValue::Concat(_) => {
            span = Span::new(meta.parts.first()?.span.start, meta.parts.last()?.span.end);
            for part in &meta.parts {
                if let Some(mustache) = part.mustache_span {
                    interpolations.extend(interpolation(
                        source,
                        mustache,
                        part.expression_span,
                        part.expression_ast,
                    ));
                }
            }
        }
    }
    parse_root(source, span, interpolations)
}

/// Properties an element sets in its `style` attribute and `style:` directives,
/// in source order. Properties in one group come from the branches of one
/// expression, so they don't necessarily apply together.
pub(super) fn style_property_groups(
    source: &str,
    element: &Element<'_>,
) -> Vec<Vec<StyleProperty>> {
    let mut groups = Vec::new();
    for (attribute, meta) in element.attributes.iter().zip(&element.attribute_meta) {
        match attribute {
            Attribute::Directive {
                kind: DirectiveKind::StyleDirective,
                name,
                span,
                ..
            } => groups.push(vec![StyleProperty {
                name: name.clone(),
                span: meta.directive_subject_span.unwrap_or(*span),
            }]),
            Attribute::NormalAttribute { name, value, .. }
                if name == "style" && !is_shorthand(meta) =>
            {
                if let Some(root) = parse_style_attribute(source, value, meta) {
                    root.collect_property_groups(&mut groups);
                }
            }
            _ => {}
        }
    }
    groups
}

impl StyleRoot {
    fn collect_property_groups(&self, groups: &mut Vec<Vec<StyleProperty>>) {
        for node in &self.nodes {
            match node {
                StyleNode::Declaration(declaration) => groups.push(vec![declaration.prop.clone()]),
                StyleNode::Inline(inline) => {
                    let mut nested = Vec::new();
                    for root in &inline.styles {
                        root.collect_property_groups(&mut nested);
                    }
                    groups.push(nested.concat());
                }
                StyleNode::Comment(_) => {}
            }
        }
    }
}

/// The `-webkit-` in `-webkit-mask`, or an empty string.
pub(super) fn vendor_prefix(property: &str) -> &str {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    property
        .strip_prefix('-')
        .and_then(|rest| rest.find(|c| !is_word(c)))
        .filter(|&len| len > 0 && property[len + 1..].starts_with('-'))
        .map_or("", |len| &property[..len + 2])
}

fn interpolation<'a>(
    source: &str,
    mustache: Span,
    expression_span: Option<Span>,
    expression: Option<&'a Expression<'a>>,
) -> Option<Interpolation<'a>> {
    let text = expression_span?.source_text(source);
    let start = expression_span?.start as usize + text.len() - text.trim_start().len();
    Some(Interpolation {
        expression,
        offset: start as i64 - "void (".len() as i64,
        span: mustache,
        report_span: mustache,
    })
}

fn parse_root(
    source: &str,
    span: Span,
    interpolations: Vec<Interpolation<'_>>,
) -> Option<StyleRoot> {
    let css_nodes = postcss::parse(span.source_text(source), Syntax::Template).ok()?;
    let mut pending = interpolations.into_iter().peekable();
    let mut nodes = Vec::new();
    for css_node in css_nodes {
        let node_span = shift(css_node.span, span.start.into());
        while let Some(before) = pending.next_if(|item| item.span.end <= node_span.start) {
            nodes.push(StyleNode::Inline(inline(source, before)));
        }
        let mut inside = Vec::new();
        while let Some(item) = pending.next_if(|item| item.span.start < node_span.end) {
            inside.push(item.span.start);
        }
        nodes.push(match css_node.kind {
            NodeKind::Comment if inside.is_empty() => StyleNode::Comment(node_span),
            NodeKind::Declaration(declaration) => {
                let prop_span = Span::sized(node_span.start, declaration.prop.len() as u32);
                let value_start = prop_span.end + declaration.between_len as u32;
                let value_span = Span::sized(value_start, declaration.value_len as u32);
                let contains = |span: Span, index: u32| span.start <= index && index < span.end;
                StyleNode::Declaration(StyleDeclaration {
                    prop: StyleProperty {
                        name: declaration.prop.to_string(),
                        span: prop_span,
                    },
                    span: node_span,
                    has_interpolated_prop: inside.iter().any(|&index| contains(prop_span, index)),
                    has_unknown_interpolation: inside
                        .iter()
                        .any(|&index| !contains(prop_span, index) && !contains(value_span, index)),
                })
            }
            _ => return None,
        });
    }
    nodes.extend(pending.map(|item| StyleNode::Inline(inline(source, item))));
    Some(StyleRoot { nodes })
}

fn inline(source: &str, item: Interpolation<'_>) -> StyleInline {
    let mut styles = Vec::new();
    if let Some(expression) = item.expression {
        collect_inline_styles(source, expression, item.offset, &mut styles);
    }
    StyleInline {
        span: item.report_span,
        styles,
    }
}

fn collect_inline_styles(
    source: &str,
    expression: &Expression<'_>,
    offset: i64,
    styles: &mut Vec<StyleRoot>,
) {
    let unquoted = |span: Span| {
        let span = shift(span, offset);
        Span::new(span.start + 1, span.end - 1)
    };
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => {
            styles.extend(parse_root(source, unquoted(literal.span), Vec::new()));
        }
        Expression::TemplateLiteral(template) => {
            let interpolations = template
                .expressions
                .iter()
                .zip(template.quasis.windows(2))
                .map(|(expression, quasis)| Interpolation {
                    expression: Some(expression),
                    offset,
                    span: shift(expression.without_parentheses().span(), offset),
                    report_span: shift(Span::new(quasis[0].span.end, quasis[1].span.start), offset),
                })
                .collect();
            styles.extend(parse_root(source, unquoted(template.span), interpolations));
        }
        Expression::ConditionalExpression(conditional) => {
            collect_inline_styles(source, &conditional.consequent, offset, styles);
            collect_inline_styles(source, &conditional.alternate, offset, styles);
        }
        Expression::LogicalExpression(logical) => {
            collect_inline_styles(source, &logical.left, offset, styles);
            collect_inline_styles(source, &logical.right, offset, styles);
        }
        _ => {}
    }
}

fn shift(span: Span, offset: i64) -> Span {
    let shift = |position: u32| (i64::from(position) + offset) as u32;
    Span::new(shift(span.start), shift(span.end))
}
