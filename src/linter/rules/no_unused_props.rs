//! `svelte/no-unused-props` — disallow unused component props.
//! ⭐ Recommended

use super::component_model::RUNES;
use super::name_pattern::{name_patterns, NamePattern};
use super::type_resolver::{Resolved, Shape, TypeResolver};
use crate::ast::{Attribute, ElementKind, SvelteAst, TemplateNode};
use crate::linter::component_program::ComponentProgram;
use crate::linter::{walk_template_nodes, LintContext, Rule};
use oxc::ast::ast::{
    BindingIdentifier, BindingPattern, Expression, ObjectPattern, PropertyKey, VariableDeclarator,
};
use oxc::ast::AstKind;
use oxc::semantic::NodeId;
use oxc::span::{GetSpan, Span};
use rustc_hash::FxHashSet;

/// Property names from the props object down, like `["user", "name"]`.
type PropertyPath = Vec<String>;

pub struct NoUnusedProps;

impl Rule for NoUnusedProps {
    fn name(&self) -> &'static str {
        "svelte/no-unused-props"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        if ctx.runes_explicit_false
            || (!ctx.svelte_version.is_unknown() && !ctx.svelte_version.includes_major(5))
        {
            return;
        }
        let Some(script) = ctx.instance_semantic else {
            return;
        };
        let declarators: Vec<_> = script
            .nodes()
            .iter()
            .filter_map(|node| as_props_declarator(node.kind()))
            .filter_map(|declarator| Some((declarator, declarator.type_annotation.as_deref()?)))
            .collect();
        if declarators.is_empty() {
            return;
        }

        let Some(component) = ctx
            .component_program()
            .filter(|component| component.has_template)
        else {
            return;
        };
        let Some(resolver) = TypeResolver::new(ctx) else {
            return;
        };
        let template = TemplateUses::collect(ctx.ast, &component);
        let options = Options::from_config(ctx.config.options.as_ref());

        for (declarator, annotation) in declarators {
            let start = ctx.instance_content_offset + declarator.span.start;
            let Some((declared, usage)) = props_usage(&component, &template, start) else {
                continue;
            };
            let mut check = PropsCheck {
                resolver: &resolver,
                options: &options,
                declared,
                usage: usage.normalized(options.allow_unused_nested),
                checking: Vec::new(),
                reported: FxHashSet::default(),
                messages: Vec::new(),
            };
            let props_type = resolver.resolve(&resolver.annotation(annotation, ctx));
            check.check_type(&props_type, &[]);

            let span = Span::new(
                ctx.instance_content_offset + declarator.id.span().start,
                ctx.instance_content_offset + annotation.span.end,
            );
            for message in check.messages {
                ctx.diagnostic(message, span);
            }
        }
    }
}

fn as_props_declarator<'a>(kind: AstKind<'a>) -> Option<&'a VariableDeclarator<'a>> {
    let AstKind::VariableDeclarator(declarator) = kind else {
        return None;
    };
    match &declarator.init {
        Some(Expression::CallExpression(call)) if call.callee.is_specific_id("$props") => {
            Some(declarator)
        }
        _ => None,
    }
}

#[derive(Default)]
struct Options {
    check_imported_types: bool,
    allow_unused_nested: bool,
    ignored_types: Vec<NamePattern>,
    ignored_properties: Vec<NamePattern>,
}

impl Options {
    fn from_config(config: Option<&serde_json::Value>) -> Self {
        let Some(options) = config.and_then(|config| config.get(0)) else {
            return Self::default();
        };
        let flag = |key| options.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
        Self {
            check_imported_types: flag("checkImportedTypes"),
            allow_unused_nested: flag("allowUnusedNestedProperties"),
            ignored_types: name_patterns(options.get("ignoreTypePatterns")),
            ignored_properties: name_patterns(options.get("ignorePropertyPatterns")),
        }
    }
}

/// Which properties the component touches.
#[derive(Default)]
struct Usage {
    read: Vec<PropertyPath>,
    /// Spread into an object, a component or an element, which copies every property.
    object_spread: Vec<PropertyPath>,
    /// Spread into an array or call arguments, which only iterates the value.
    iterable_spread: Vec<PropertyPath>,
}

impl Usage {
    fn normalized(self, first_level_only: bool) -> Self {
        let normalize = |mut paths: Vec<PropertyPath>| {
            paths.sort_by_key(Vec::len);
            let mut kept: Vec<PropertyPath> = Vec::new();
            for path in paths {
                if !kept.iter().any(|shorter| path.starts_with(shorter)) {
                    kept.push(path);
                }
            }
            if first_level_only {
                kept.iter_mut().for_each(|path| path.truncate(1));
            }
            kept
        };
        Self {
            read: normalize(self.read),
            object_spread: normalize(self.object_spread),
            iterable_spread: normalize(self.iterable_spread),
        }
    }
}

/// Template uses that look like any other expression in the component program.
#[derive(Default)]
struct TemplateUses {
    /// Expressions of `{...spread}` attributes, as program spans.
    spreads: FxHashSet<Span>,
    /// Where the names of components start, like `Menu` in `<Menu.Item>`.
    component_names: FxHashSet<u32>,
}

impl TemplateUses {
    fn collect(ast: &SvelteAst<'_>, component: &ComponentProgram<'_>) -> Self {
        let mut uses = Self::default();
        walk_template_nodes(&ast.html, &mut |node| {
            let TemplateNode::Element(element) = node else {
                return;
            };
            if element.kind() == ElementKind::Component {
                let name = component.expression_at(element.name_span);
                uses.component_names
                    .extend(name.map(|name| name.span().start));
            }
            let spreads = element
                .attributes
                .iter()
                .zip(&element.attribute_meta)
                .filter(|(attribute, _)| matches!(attribute, Attribute::Spread { .. }))
                .filter_map(|(_, meta)| component.expression_at(meta.expression_span?));
            uses.spreads.extend(spreads.map(|spread| spread.span()));
        });
        uses
    }
}

/// The destructured prop names and the usage of the props declared at `start` in the file.
/// `None` when every prop may be used.
fn props_usage(
    component: &ComponentProgram<'_>,
    template: &TemplateUses,
    start: u32,
) -> Option<(Vec<String>, Usage)> {
    let declarator = component
        .semantic
        .nodes()
        .iter()
        .filter_map(|node| as_props_declarator(node.kind()))
        .find(|declarator| {
            component
                .source_span(declarator.span)
                .is_some_and(|span| span.start == start)
        })?;
    let mut collector = UsageCollector {
        component,
        template,
        visited: FxHashSet::default(),
        usage: Usage::default(),
    };
    let mut declared = Vec::new();
    match &declarator.id {
        BindingPattern::ObjectPattern(pattern) => {
            declared = declared_names(pattern)?;
            for property in pattern.properties.iter().filter(|p| !p.key.is_computed()) {
                let name = match &property.key {
                    PropertyKey::StaticIdentifier(id) => id.name.to_string(),
                    PropertyKey::StaticStringLiteral(literal) => {
                        literal.value.display().to_string()
                    }
                    _ => continue,
                };
                if let BindingPattern::BindingIdentifier(id) = without_default(&property.value) {
                    collector.add_binding(id, &[name]);
                }
            }
        }
        BindingPattern::BindingIdentifier(id) => collector.add_binding(id, &[]),
        _ => {}
    }
    let usage = collector.usage;
    let uses_whole_object = usage.read.iter().any(Vec::is_empty);
    (!uses_whole_object).then_some((declared, usage))
}

/// `None` when the pattern has a rest element or names nothing.
fn declared_names(pattern: &ObjectPattern<'_>) -> Option<Vec<String>> {
    if pattern.rest.is_some() {
        return None;
    }
    let names: Vec<String> = pattern
        .properties
        .iter()
        .filter_map(|property| match &property.key {
            PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
            PropertyKey::Identifier(id) => Some(id.name.to_string()),
            PropertyKey::StaticStringLiteral(literal) | PropertyKey::StringLiteral(literal) => {
                matches!(property.value, BindingPattern::BindingIdentifier(_))
                    .then(|| literal.value.display().to_string())
            }
            _ => None,
        })
        .collect();
    (!names.is_empty()).then_some(names)
}

fn without_default<'b, 'a>(pattern: &'b BindingPattern<'a>) -> &'b BindingPattern<'a> {
    match pattern {
        BindingPattern::AssignmentPattern(assignment) => &assignment.left,
        _ => pattern,
    }
}

enum Spread {
    Object,
    Iterable,
}

struct UsageCollector<'s, 'a> {
    component: &'s ComponentProgram<'a>,
    template: &'s TemplateUses,
    /// Start of every binding already followed, since variables can alias in circles.
    visited: FxHashSet<u32>,
    usage: Usage,
}

impl<'a> UsageCollector<'_, 'a> {
    /// Record how the variable `id`, which holds the property at `path`, is used.
    fn add_binding(&mut self, id: &BindingIdentifier<'a>, path: &[String]) {
        if !self.visited.insert(id.span.start) {
            return;
        }
        let scoping = self.component.semantic.scoping();
        let symbol = id.symbol_id();
        for reference in scoping.get_resolved_references(symbol) {
            self.add_reference(reference.node_id(), path);
        }
        // `$name` reads the store held by a top-level `name`.
        let store_name = format!("${}", id.name);
        if scoping.symbol_scope_id(symbol) == scoping.root_scope_id()
            && !RUNES.contains(&store_name.as_str())
        {
            for (name, references) in scoping.root_unresolved_references() {
                if name.as_str() == store_name {
                    for reference in references {
                        let node = scoping.get_reference(*reference).node_id();
                        self.add_reference(node, path);
                    }
                }
            }
        }
        // `var` can declare the same variable again, which writes to it.
        let is_redeclared = scoping
            .symbol_redeclarations(symbol)
            .iter()
            .any(|other| other.span != id.span && other.flags.is_variable());
        if is_redeclared {
            self.usage.read.push(path.to_vec());
        }
    }

    fn add_reference(&mut self, node: NodeId, prefix: &[String]) {
        let nodes = self.component.semantic.nodes();
        let mut path = prefix.to_vec();
        let mut spread = None;
        let mut current = node;
        if self
            .template
            .component_names
            .contains(&nodes.kind(node).span().start)
        {
            self.usage.read.push(path);
            return;
        }
        loop {
            let value = nodes.kind(current).span();
            match nodes.parent_kind(current) {
                AstKind::TSTypeQuery(_) | AstKind::TSQualifiedName(_) if current == node => return,
                AstKind::TSNonNullExpression(_)
                | AstKind::TSAsExpression(_)
                | AstKind::TSSatisfiesExpression(_) => {}
                AstKind::PrivateFieldExpression(member) if member.object.span() == value => {}
                AstKind::StaticMemberExpression(member) if member.object.span() == value => {
                    path.push(member.property.name.to_string());
                }
                AstKind::ComputedMemberExpression(member) if member.object.span() == value => {
                    match &member.expression {
                        Expression::StringLiteral(key) => {
                            path.push(key.value.display().to_string())
                        }
                        Expression::NumericLiteral(key) => path.push(key.value.to_string()),
                        Expression::TemplateLiteral(key) if key.expressions.is_empty() => {
                            let text = &key.quasis[0].value;
                            path.push(text.cooked.unwrap_or(text.raw.into()).display().to_string());
                        }
                        key if key.is_literal() => {}
                        // `object[key]` may read any property.
                        _ => break,
                    }
                }
                AstKind::SpreadElement(_) => {
                    let container = nodes.parent_kind(nodes.parent_id(current));
                    spread = Some(match container {
                        AstKind::ObjectExpression(_) => Spread::Object,
                        _ => Spread::Iterable,
                    });
                    break;
                }
                AstKind::ExpressionStatement(_) if self.template.spreads.contains(&value) => {
                    spread = Some(Spread::Object);
                    break;
                }
                _ => break,
            }
            current = nodes.parent_id(current);
        }

        if let Some(pattern) = self.destructuring_pattern(current) {
            self.add_pattern(pattern, &path);
        } else {
            match spread {
                Some(Spread::Object) => self.usage.object_spread.push(path),
                Some(Spread::Iterable) => self.usage.iterable_spread.push(path),
                None => self.usage.read.push(path),
            }
        }
    }

    /// The pattern in `const { a } = node` or `const { a } = $derived(node)`.
    fn destructuring_pattern(&self, node: NodeId) -> Option<&'a ObjectPattern<'a>> {
        let nodes = self.component.semantic.nodes();
        let mut target = node;
        if let AstKind::CallExpression(call) = nodes.parent_kind(node) {
            let is_first_argument = call
                .arguments
                .first()
                .is_some_and(|argument| argument.span() == nodes.kind(node).span());
            if call.callee.is_specific_id("$derived") && is_first_argument {
                target = nodes.parent_id(node);
            }
        }
        let AstKind::VariableDeclarator(declarator) = nodes.parent_kind(target) else {
            return None;
        };
        let init = declarator.init.as_ref()?;
        match &declarator.id {
            BindingPattern::ObjectPattern(pattern) if init.span() == nodes.kind(target).span() => {
                Some(pattern)
            }
            _ => None,
        }
    }

    /// `const { a, b: { c } } = props` reads whatever `a` and `c` are used for.
    fn add_pattern(&mut self, pattern: &'a ObjectPattern<'a>, prefix: &[String]) {
        if pattern.rest.is_some() {
            self.usage.object_spread.push(prefix.to_vec());
        }
        for property in &pattern.properties {
            let key = property
                .key
                .static_name()
                .filter(|_| !property.key.is_computed());
            let Some(key) = key else {
                // A computed key may read any property.
                self.usage.object_spread.push(prefix.to_vec());
                continue;
            };
            let path = [prefix, &[key.display().to_string()]].concat();
            match without_default(&property.value) {
                BindingPattern::ObjectPattern(nested) => self.add_pattern(nested, &path),
                BindingPattern::BindingIdentifier(id) => self.add_binding(id, &path),
                _ => self.usage.read.push(path),
            }
        }
    }
}

struct PropsCheck<'r, 'a> {
    resolver: &'r TypeResolver<'a>,
    options: &'r Options,
    /// Names in the `$props()` pattern, empty for `const props = $props()`.
    declared: Vec<String>,
    usage: Usage,
    /// Types being checked further up the current path, to stop recursive types.
    checking: Vec<String>,
    reported: FxHashSet<PropertyPath>,
    messages: Vec<String>,
}

impl<'a> PropsCheck<'_, 'a> {
    fn check_type(&mut self, ty: &Resolved<'a>, parent: &[String]) {
        if (self.options.allow_unused_nested && !parent.is_empty())
            || self.resolver.is_class(&ty.shape)
            || self.checking.contains(&ty.display)
            || self.is_ignored(ty)
        {
            return;
        }
        self.checking.push(ty.display.clone());
        self.check_properties(ty, parent);
        self.checking.pop();
    }

    fn is_ignored(&self, ty: &Resolved<'a>) -> bool {
        let symbol = match &ty.shape {
            // `__type` is the checker's name for types without a declared name.
            Shape::Object(object) => Some(object.name.unwrap_or("__type")),
            Shape::Mapped { .. } | Shape::Record { .. } => Some("__type"),
            _ => None,
        };
        self.options.ignored_types.iter().any(|pattern| {
            pattern.matches(&ty.display) || symbol.is_some_and(|name| pattern.matches(name))
        })
    }

    fn check_properties(&mut self, ty: &Resolved<'a>, parent: &[String]) {
        let properties = self.resolver.properties(&ty.shape);
        // The checker only lists base types for interfaces without type parameters.
        let bases = match &ty.shape {
            Shape::Object(object) if !object.is_generic => &object.bases[..],
            _ => &[],
        };
        if properties.is_empty() && bases.is_empty() {
            return;
        }
        for base in bases {
            self.check_type(&self.resolver.resolve(base), parent);
        }

        for property in properties {
            if property.is_inaccessible
                || !(property.is_internal || self.options.check_imported_types)
                || self
                    .options
                    .ignored_properties
                    .iter()
                    .any(|pattern| pattern.matches(&property.name))
            {
                continue;
            }
            let path = [parent, std::slice::from_ref(&property.name)].concat();
            let is_spread = self.usage.object_spread.iter().any(|p| path.starts_with(p));
            if is_spread || self.reported.contains(&path) {
                continue;
            }

            let is_below = |used: &PropertyPath| used.len() > path.len() && used.starts_with(&path);
            let is_used_below = self.usage.read.iter().any(is_below);
            let is_used = self.usage.read.contains(&path)
                || self.usage.object_spread.iter().any(is_below)
                || self
                    .usage
                    .iterable_spread
                    .iter()
                    .any(|p| p.is_empty() || p.starts_with(&path));
            if is_used && !is_used_below {
                continue;
            }

            let is_declared = parent.is_empty() && self.declared.contains(&property.name);
            if is_used_below || is_declared {
                self.check_type(&self.resolver.resolve(&property.ty()), &path);
                continue;
            }
            self.messages.push(if parent.is_empty() {
                format!("'{}' is an unused Props property.", property.name)
            } else {
                let parent = parent.join(".");
                format!("'{}' in '{parent}' is an unused property.", property.name)
            });
            self.reported.insert(path);
        }

        if parent.is_empty()
            && !self.declared.is_empty()
            && self.resolver.has_typed_index_signature(&ty.shape)
        {
            self.messages.push(
                "Index signature is unused. Consider using rest operator (...) to capture \
                 remaining properties."
                    .to_string(),
            );
        }
    }
}
