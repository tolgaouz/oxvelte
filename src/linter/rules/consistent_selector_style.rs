//! `svelte/consistent-selector-style` — enforce a consistent style for CSS selectors.
//!
//! Every class, ID and type selector is checked against the preferred styles in
//! order. A preferred style is suggested when it would select the same elements.

use super::css_selector::{simple_selectors, SelectorKind};
use super::postcss::{self, Node, NodeKind, Syntax};
use super::valid_style_parse::style_syntax;
use crate::ast::{
    Attribute, AttributeValue, AttributeValuePart, DirectiveKind, Element, Fragment, TemplateNode,
};
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{BindingPattern, Expression, TemplateLiteral};
use oxc::ast::AstKind;
use oxc::semantic::Semantic;
use oxc::span::Span;
use rustc_hash::{FxHashMap, FxHashSet};

pub struct ConsistentSelectorStyle;

impl Rule for ConsistentSelectorStyle {
    fn name(&self) -> &'static str {
        "svelte/consistent-selector-style"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(style) = &ctx.ast.css else { return };
        let Some(syntax) = style_syntax(style) else {
            return;
        };
        let Ok(nodes) = postcss::parse(&style.content, syntax) else {
            return;
        };

        let options = ctx
            .config
            .options
            .as_ref()
            .and_then(|options| options.get(0));
        let check_global = options
            .and_then(|options| options.get("checkGlobal"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let preferences = options
            .and_then(|options| options.get("style"))
            .and_then(serde_json::Value::as_array)
            .map_or(
                vec![SelectorKind::Type, SelectorKind::Id, SelectorKind::Class],
                |styles| styles.iter().filter_map(parse_kind).collect(),
            );

        let mut template = Template::default();
        let scripts = [ctx.instance_semantic, ctx.module_semantic];
        template.add_fragment(&ctx.ast.html, false, &scripts);

        let mut checker = Checker {
            css: &style.content,
            syntax,
            check_global,
            preferences,
            template,
            reports: Vec::new(),
        };
        checker.check_nodes(&nodes);
        for (message, span) in checker.reports {
            ctx.diagnostic(message, span.move_right(style.content_span.start));
        }
    }
}

fn parse_kind(value: &serde_json::Value) -> Option<SelectorKind> {
    match value.as_str()? {
        "class" => Some(SelectorKind::Class),
        "id" => Some(SelectorKind::Id),
        "type" => Some(SelectorKind::Type),
        _ => None,
    }
}

fn describe(kind: SelectorKind) -> &'static str {
    match kind {
        SelectorKind::Class => "class",
        SelectorKind::Id => "ID",
        SelectorKind::Type => "element type",
    }
}

struct Checker<'s> {
    css: &'s str,
    syntax: Syntax,
    check_global: bool,
    preferences: Vec<SelectorKind>,
    template: Template,
    reports: Vec<(String, Span)>,
}

impl Checker<'_> {
    fn check_nodes(&mut self, nodes: &[Node<'_>]) {
        for node in nodes {
            match &node.kind {
                NodeKind::Rule { selector, nodes } => {
                    self.check_selector(*selector);
                    if self.check_global || selector.source_text(self.css) != ":global" {
                        self.check_nodes(nodes);
                    }
                }
                NodeKind::AtRule(nodes) => self.check_nodes(nodes),
                NodeKind::NestedDeclaration | NodeKind::Declaration(_) | NodeKind::Comment => {}
            }
        }
    }

    fn check_selector(&mut self, span: Span) {
        let text = span.source_text(self.css);
        for selector in simple_selectors(text, self.syntax, self.check_global) {
            if let Some(better) = self.better_kind(selector.kind, &selector.name) {
                self.reports.push((
                    format!(
                        "Selector should select by {} instead of {}",
                        describe(better),
                        describe(selector.kind)
                    ),
                    selector.span.move_right(span.start),
                ));
            }
        }
    }

    /// The most preferred kind that could replace a selector, if it isn't its own kind.
    fn better_kind(&self, kind: SelectorKind, name: &str) -> Option<SelectorKind> {
        let template = &self.template;
        let selection = match kind {
            SelectorKind::Class if template.toggled_classes.contains(name) => return None,
            SelectorKind::Class => template.classes.select(name)?,
            SelectorKind::Id => template.ids.select(name)?,
            SelectorKind::Type => {
                let elements = template.types.get(name).into_iter().flatten();
                elements.map(|&element| (element, true)).collect()
            }
        };
        self.preferences
            .iter()
            .copied()
            .find(|&preferred| {
                preferred == kind
                    || match preferred {
                        SelectorKind::Class => true,
                        SelectorKind::Id => template.can_use_id(&selection),
                        SelectorKind::Type => template.can_use_type(&selection),
                    }
            })
            .filter(|&preferred| preferred != kind)
    }
}

/// Index into `Template::elements`.
type ElementId = usize;

struct HtmlElement {
    name: String,
    /// Inside an each block, a snippet or a component.
    may_repeat: bool,
}

/// The HTML elements of a component, by what selects them.
#[derive(Default)]
struct Template {
    elements: Vec<HtmlElement>,
    classes: Selections,
    ids: Selections,
    types: FxHashMap<String, Vec<ElementId>>,
    /// Classes with a `class:name` directive.
    toggled_classes: FxHashSet<String>,
}

/// The elements that have some attribute value.
#[derive(Default)]
struct Selections {
    exact: FxHashMap<String, Vec<ElementId>>,
    /// Elements whose value has a known start or end.
    affixes: Vec<(Affixes, ElementId)>,
    /// Some element can have any value.
    is_unknown: bool,
}

type Affixes = (Option<String>, Option<String>);

impl Selections {
    /// Elements that can have the value `name`, and whether they always do.
    /// `None` when any element could have it.
    fn select(&self, name: &str) -> Option<Vec<(ElementId, bool)>> {
        if self.is_unknown {
            return None;
        }
        let exact = self.exact.get(name).into_iter().flatten();
        let affixes = self.affixes.iter().filter(|((prefix, suffix), _)| {
            prefix
                .as_ref()
                .is_none_or(|prefix| name.starts_with(prefix.as_str()))
                && suffix
                    .as_ref()
                    .is_none_or(|suffix| name.ends_with(suffix.as_str()))
        });
        Some(
            exact
                .map(|&element| (element, true))
                .chain(affixes.map(|&(_, element)| (element, false)))
                .collect(),
        )
    }

    fn add_exact(&mut self, value: &str, element: ElementId) {
        self.exact
            .entry(value.to_string())
            .or_default()
            .push(element);
    }

    fn add_expression(
        &mut self,
        expression: Option<&Expression<'_>>,
        element: ElementId,
        scripts: &Scripts<'_, '_>,
    ) {
        let affix = |side| expression.and_then(|expression| affix(expression, side, scripts, 0));
        match (affix(Side::Start), affix(Side::End)) {
            (None, None) => self.is_unknown = true,
            affixes => self.affixes.push((affixes, element)),
        }
    }
}

impl Template {
    fn can_use_id(&self, selection: &[(ElementId, bool)]) -> bool {
        match selection {
            [] => true,
            [(element, _)] => !self.elements[*element].may_repeat,
            _ => false,
        }
    }

    fn can_use_type(&self, selection: &[(ElementId, bool)]) -> bool {
        let Some(&(first, _)) = selection.first() else {
            return true;
        };
        let name = &self.elements[first].name;
        let same_type = &self.types[name];
        selection.iter().all(|&(element, is_exact)| {
            let element = &self.elements[element];
            element.name == *name && (is_exact || !element.may_repeat)
        }) && same_type.len() == selection.len()
            && same_type
                .iter()
                .all(|element| selection.iter().any(|(selected, _)| selected == element))
    }

    fn add_fragment(
        &mut self,
        fragment: &Fragment<'_>,
        may_repeat: bool,
        scripts: &Scripts<'_, '_>,
    ) {
        self.add_nodes(&fragment.nodes, may_repeat, scripts);
    }

    fn add_nodes(
        &mut self,
        nodes: &[TemplateNode<'_>],
        may_repeat: bool,
        scripts: &Scripts<'_, '_>,
    ) {
        for node in nodes {
            match node {
                TemplateNode::Element(element) => {
                    if element.kind().is_html() {
                        self.add_element(element, may_repeat, scripts);
                    }
                    let may_repeat = may_repeat || element.kind().is_component();
                    self.add_nodes(&element.children, may_repeat, scripts);
                }
                TemplateNode::IfBlock(block) => {
                    self.add_fragment(&block.consequent, may_repeat, scripts);
                    if let Some(alternate) = &block.alternate {
                        self.add_nodes(std::slice::from_ref(alternate), may_repeat, scripts);
                    }
                }
                TemplateNode::EachBlock(block) => {
                    for fragment in std::iter::once(&block.body).chain(&block.fallback) {
                        self.add_fragment(fragment, true, scripts);
                    }
                }
                TemplateNode::AwaitBlock(block) => {
                    for fragment in [&block.pending, &block.then, &block.catch]
                        .into_iter()
                        .flatten()
                    {
                        self.add_fragment(fragment, may_repeat, scripts);
                    }
                }
                TemplateNode::KeyBlock(block) => {
                    self.add_fragment(&block.body, may_repeat, scripts);
                }
                TemplateNode::SnippetBlock(block) => self.add_fragment(&block.body, true, scripts),
                _ => {}
            }
        }
    }

    fn add_element(&mut self, element: &Element<'_>, may_repeat: bool, scripts: &Scripts<'_, '_>) {
        let id = self.elements.len();
        self.elements.push(HtmlElement {
            name: element.name.clone(),
            may_repeat,
        });
        self.types.entry(element.name.clone()).or_default().push(id);

        for (index, attribute) in element.attributes.iter().enumerate() {
            let (name, value) = match attribute {
                Attribute::Directive {
                    kind: DirectiveKind::Class,
                    name,
                    ..
                } => {
                    self.toggled_classes.insert(name.clone());
                    continue;
                }
                Attribute::NormalAttribute { name, value, .. } => (name.as_str(), value),
                _ => continue,
            };
            let is_class = name == "class";
            let selections = match name {
                "class" => &mut self.classes,
                "id" => &mut self.ids,
                _ => continue,
            };
            let add_text = |text: &str, selections: &mut Selections| {
                if is_class {
                    for class in text.split_whitespace() {
                        selections.add_exact(class, id);
                    }
                } else {
                    selections.add_exact(text, id);
                }
            };
            match value {
                AttributeValue::True => {}
                AttributeValue::Static(text) => add_text(text, selections),
                AttributeValue::Expression(_) => {
                    // `{class}` and `{id}` are ignored upstream too.
                    if element.attribute_meta[index].equals_span.is_some() {
                        let expression = element.attribute_expression_ast(index);
                        selections.add_expression(expression, id, scripts);
                    }
                }
                AttributeValue::Concat(parts) => {
                    for (part_index, part) in parts.iter().enumerate() {
                        match part {
                            AttributeValuePart::Static(text) => add_text(text, selections),
                            AttributeValuePart::Expression(_) => {
                                let expression =
                                    element.attribute_part_expression_ast(index, part_index);
                                selections.add_expression(expression, id, scripts);
                            }
                        }
                    }
                }
            }
        }
    }
}

type Scripts<'s, 'a> = [Option<&'s Semantic<'a>>; 2];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Start,
    End,
}

/// Variables that refer to each other deeper than this are treated as unknown.
const MAX_DEPTH: usize = 32;

/// The literal text `expression` always starts or ends with.
fn affix(
    expression: &Expression<'_>,
    side: Side,
    scripts: &Scripts<'_, '_>,
    depth: usize,
) -> Option<String> {
    if depth > MAX_DEPTH {
        return None;
    }
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => Some(literal.value.as_str()?.to_string()),
        Expression::BinaryExpression(binary) => {
            let operand = match side {
                Side::Start => &binary.left,
                Side::End => &binary.right,
            };
            affix(operand, side, scripts, depth + 1)
        }
        Expression::TemplateLiteral(template) => template_affix(template, side, scripts, depth),
        Expression::Identifier(identifier) => {
            let name = identifier.name.as_str();
            let init = variable_init(name, scripts).or_else(|| {
                // `$store` reads the store in `store`.
                variable_init(name.strip_prefix('$')?, scripts)
            })?;
            affix(init, side, scripts, depth + 1)
        }
        _ => None,
    }
}

fn template_affix(
    template: &TemplateLiteral<'_>,
    side: Side,
    scripts: &Scripts<'_, '_>,
    depth: usize,
) -> Option<String> {
    let (quasi, expression) = match side {
        Side::Start => (template.quasis.first()?, template.expressions.first()),
        Side::End => (template.quasis.last()?, template.expressions.last()),
    };
    if !quasi.value.raw.is_empty() {
        return Some(quasi.value.raw.to_string());
    }
    affix(expression?, side, scripts, depth + 1)
}

/// The initial value of a top-level script variable.
fn variable_init<'s, 'a>(name: &str, scripts: &Scripts<'s, 'a>) -> Option<&'s Expression<'a>> {
    scripts.iter().flatten().find_map(|semantic| {
        let scoping = semantic.scoping();
        let symbol = scoping.find_binding(scoping.root_scope_id(), name.into())?;
        let nodes = semantic.nodes();
        let declaration = scoping.symbol_declaration(symbol);
        let declarator = std::iter::once(declaration)
            .chain(nodes.ancestor_ids(declaration))
            .find_map(|node| match nodes.kind(node) {
                AstKind::VariableDeclarator(declarator) => Some(declarator),
                _ => None,
            })?;
        match declarator.id {
            BindingPattern::BindingIdentifier(_) => declarator.init.as_ref(),
            _ => None,
        }
    })
}
