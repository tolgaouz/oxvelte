//! The whole component as a single JavaScript program.
//!
//! Rules that follow variables need to see the module script, the instance script
//! and the template in one scope tree. Like `svelte-eslint-parser`, we copy all of
//! them into one virtual program, wrap template blocks in matching scopes, and run
//! semantic analysis once. Every copied piece remembers where it came from, so
//! spans can be mapped back to the file.
//!
//! Parentheses are dropped from this AST to match the ESTree shape upstream sees.

use super::reference_tracker::{track_imports, Trace};
use super::static_value::static_value;
use crate::ast::{
    Attribute, AttributeValue, AwaitBlock, DirectiveKind, EachBlock, Element, Fragment, IfBlock,
    SnippetBlock, SvelteAst, TemplateNode,
};
use oxc::allocator::Allocator;
use oxc::ast::ast::{
    AssignmentTarget, AssignmentTargetMaybeDefault, AssignmentTargetProperty, CallExpression,
    Expression, IdentifierReference, ImportOrExportKind, Statement,
};
use oxc::ast::AstKind;
use oxc::parser::{ParseOptions, Parser};
use oxc::semantic::{NodeId, Reference, ReferenceId, Semantic, SymbolId};
use oxc::span::{GetSpan, SourceType, Span};
use rustc_hash::FxHashMap;

pub(super) const RUNES: &[&str] = &[
    "$state",
    "$derived",
    "$effect",
    "$props",
    "$bindable",
    "$inspect",
    "$host",
];

/// Which part of the file a piece of code comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    ModuleScript,
    InstanceScript,
    Template,
}

/// The place a template expression was written in.
#[derive(Clone, Copy)]
pub(super) enum Slot<'a> {
    /// `{expr}` or `{@html expr}`.
    Text,
    /// The value, or one part of the value, of `element.attributes[index]`.
    Attribute {
        element: &'a Element<'a>,
        index: usize,
    },
    /// `name` in `use:name`, `transition:name`, `in:name`, `out:name` and `animate:name`.
    DirectiveName,
    Each(&'a EachBlock<'a>),
    Await,
    Other,
}

struct Piece {
    virtual_start: u32,
    source: Span,
    origin: Origin,
}

pub(crate) struct ComponentModel<'a> {
    semantic: Semantic<'a>,
    pieces: Vec<Piece>,
    /// Start of the statement wrapping each template expression, in order.
    slots: Vec<(u32, Slot<'a>)>,
    /// `$name` references that read the store `name`.
    store_references: FxHashMap<SymbolId, Vec<ReferenceId>>,
}

impl<'a> ComponentModel<'a> {
    /// Returns `None` when a script doesn't parse.
    ///
    /// `runes_disabled` is true when runes mode is turned off explicitly, which
    /// makes names like `$state` ordinary store references.
    pub(crate) fn build(
        ast: &'a SvelteAst<'a>,
        source: &'a str,
        allocator: &'a Allocator,
        instance: Option<&Semantic<'_>>,
        module: Option<&Semantic<'_>>,
        runes_disabled: bool,
    ) -> Option<Self> {
        let is_ts = [&ast.instance, &ast.module]
            .into_iter()
            .flatten()
            .any(|script| matches!(script.lang.as_deref(), Some("ts" | "typescript")));
        let source_type = if is_ts {
            SourceType::ts()
        } else {
            SourceType::mjs()
        };
        let reactive = reactive_variables(instance, module);

        // One broken template expression must not hide the rest of the component,
        // so on failure build again and leave out the parts that don't parse.
        let (program, builder) = [false, true].into_iter().find_map(|check_parts| {
            let mut builder = Builder::new(source, source_type, check_parts);
            builder.component(ast, &reactive);
            let code = allocator.alloc_str(&builder.code);
            let parsed = parser(allocator, code, source_type).parse();
            (!parsed.fatal_error && !parsed.diagnostics.has_errors())
                .then_some((parsed.program, builder))
        })?;
        let semantic = crate::linter::semantic_builder()
            .build(allocator.alloc(program))
            .semantic;

        let mut store_references: FxHashMap<SymbolId, Vec<ReferenceId>> = FxHashMap::default();
        let scoping = semantic.scoping();
        for (name, references) in scoping.root_unresolved_references() {
            let name = name.as_str();
            let Some(store_name) = store_name(name) else {
                continue;
            };
            if !runes_disabled && RUNES.contains(&name) {
                continue;
            }
            if let Some(symbol) = scoping.get_root_binding(store_name.into()) {
                store_references
                    .entry(symbol)
                    .or_default()
                    .extend(references.iter().copied());
            }
        }

        Some(Self {
            semantic,
            pieces: builder.pieces,
            slots: builder.slots,
            store_references,
        })
    }

    pub(super) fn semantic(&self) -> &Semantic<'a> {
        &self.semantic
    }

    pub(super) fn kind(&self, node: NodeId) -> AstKind<'a> {
        self.semantic.nodes().kind(node)
    }

    pub(super) fn parent_id(&self, node: NodeId) -> NodeId {
        self.semantic.nodes().parent_id(node)
    }

    pub(super) fn parent_kind(&self, node: NodeId) -> AstKind<'a> {
        self.semantic.nodes().parent_kind(node)
    }

    fn piece_at(&self, offset: u32) -> Option<&Piece> {
        let index = self
            .pieces
            .partition_point(|piece| piece.virtual_start <= offset);
        let piece = &self.pieces[index.checked_sub(1)?];
        (offset < piece.virtual_start + piece.source.size()).then_some(piece)
    }

    /// Map a span of the virtual program back to the file.
    /// `None` for code that only exists in the virtual program.
    pub(super) fn source_span(&self, span: Span) -> Option<Span> {
        let piece = self.piece_at(span.start)?;
        let start = piece.source.start + (span.start - piece.virtual_start);
        Some(Span::new(start, start + span.size()))
    }

    pub(super) fn origin(&self, span: Span) -> Option<Origin> {
        self.piece_at(span.start).map(|piece| piece.origin)
    }

    /// The template slot whose whole expression is `node`.
    pub(super) fn slot(&self, node: NodeId) -> Option<Slot<'a>> {
        let AstKind::ExpressionStatement(statement) = self.parent_kind(node) else {
            return None;
        };
        self.slot_at(statement.span.start)
    }

    fn slot_at(&self, statement_start: u32) -> Option<Slot<'a>> {
        self.slots
            .binary_search_by_key(&statement_start, |(start, _)| *start)
            .ok()
            .map(|index| self.slots[index].1)
    }

    /// Every template expression with the place it was written in.
    pub(super) fn template_expressions(
        &self,
    ) -> impl Iterator<Item = (Slot<'a>, &'a Expression<'a>)> + '_ {
        self.semantic.nodes().iter().filter_map(|node| {
            let AstKind::ExpressionStatement(statement) = node.kind() else {
                return None;
            };
            Some((self.slot_at(statement.span.start)?, &statement.expression))
        })
    }

    /// Whether `node` is the target of a `bind:` directive, which reads and writes it.
    pub(super) fn is_bind_target(&self, node: NodeId) -> bool {
        self.bind_directive(node).is_some()
    }

    /// The span of the `bind:` directive whose expression is `node`.
    pub(super) fn bind_directive(&self, node: NodeId) -> Option<Span> {
        let Slot::Attribute { element, index } = self.slot(node)? else {
            return None;
        };
        match &element.attributes[index] {
            Attribute::Directive {
                kind: DirectiveKind::Binding,
                span,
                ..
            } => Some(*span),
            _ => None,
        }
    }

    /// The variable an identifier refers to. `$name` refers to the store `name`.
    pub(super) fn resolve(&self, identifier: &IdentifierReference<'_>) -> Option<SymbolId> {
        let scoping = self.semantic.scoping();
        let reference = scoping.get_reference(identifier.reference_id.get()?);
        reference.symbol_id().or_else(|| {
            let store_name = store_name(&identifier.name)?;
            scoping.find_binding(reference.scope_id(), store_name.into())
        })
    }

    pub(super) fn is_top_level(&self, symbol: SymbolId) -> bool {
        let scoping = self.semantic.scoping();
        scoping.symbol_scope_id(symbol) == scoping.root_scope_id()
    }

    /// Variables whose name is written inside `span` of the source file.
    pub(super) fn symbols_declared_in(&self, span: Span) -> impl Iterator<Item = SymbolId> + '_ {
        let scoping = self.semantic.scoping();
        scoping.symbol_ids().filter(move |symbol| {
            self.source_span(scoping.symbol_span(*symbol))
                .is_some_and(|name| span.contains_inclusive(name))
        })
    }

    /// Every reference to `symbol`, including `$name` store references.
    pub(super) fn references(&self, symbol: SymbolId) -> impl Iterator<Item = &Reference> + '_ {
        let scoping = self.semantic.scoping();
        let store_references = self.store_references.get(&symbol);
        scoping.get_resolved_references(symbol).chain(
            store_references
                .into_iter()
                .flatten()
                .map(|id| scoping.get_reference(*id)),
        )
    }

    /// Calls of `writable`, `readable` and `derived` from `svelte/store`, with the
    /// name of the function.
    pub(super) fn store_calls(&self) -> Vec<(&'a CallExpression<'a>, String)> {
        track_imports(&self.semantic, &["svelte/store"], |name| {
            matches!(name, "writable" | "readable" | "derived").then_some(Trace::Call)
        })
        .into_iter()
        .filter_map(|tracked| match self.kind(tracked.node) {
            AstKind::CallExpression(call) => Some((call, tracked.name)),
            _ => None,
        })
        .collect()
    }

    /// Top-level `$:` assignments (`$: name = …`) in the instance script.
    pub(super) fn reactive_statements(
        &self,
    ) -> impl Iterator<Item = &'a oxc::ast::ast::LabeledStatement<'a>> + '_ {
        self.semantic
            .nodes()
            .program()
            .body
            .iter()
            .filter_map(|statement| match statement {
                Statement::LabeledStatement(labeled)
                    if labeled.label.name == "$"
                        && self.origin(labeled.span) == Some(Origin::InstanceScript) =>
                {
                    Some(&**labeled)
                }
                _ => None,
            })
    }

    /// Whether `symbol` is declared implicitly by `$: name = …`.
    pub(super) fn is_reactive_variable(&self, symbol: SymbolId) -> bool {
        let span = self.semantic.scoping().symbol_span(symbol);
        self.piece_at(span.start).is_none()
    }

    /// Whether the Svelte compiler would pick runes mode for this component when
    /// nothing sets it explicitly.
    pub(crate) fn infers_runes(&self) -> bool {
        self.has_rune_reference() || self.has_top_level_await()
    }

    fn has_rune_reference(&self) -> bool {
        let scoping = self.semantic.scoping();
        RUNES.iter().any(|name| {
            scoping
                .root_unresolved_references()
                .get(*name)
                .is_some_and(|references| {
                    references.iter().any(|id| {
                        let flags = scoping.get_reference(*id).flags();
                        flags.is_value() && !flags.is_value_as_type()
                    })
                })
                && !self.is_store_subscription(name)
        })
    }

    /// `$state` reads a store when the component declares `state`, except in
    /// `let state = $state(0)`.
    fn is_store_subscription(&self, rune: &str) -> bool {
        let scoping = self.semantic.scoping();
        let Some(symbol) = scoping.get_root_binding(rune[1..].into()) else {
            return false;
        };
        let flags = scoping.symbol_flags(symbol);
        if !flags.is_value() && !flags.is_import() {
            return false;
        }
        let declaration = scoping.symbol_declaration(symbol);
        match self.kind(declaration) {
            AstKind::VariableDeclarator(declarator) => {
                !declarator.init.as_ref().is_some_and(is_rune_call)
            }
            AstKind::ImportSpecifier(specifier) => {
                let AstKind::ImportDeclaration(import) = self.parent_kind(declaration) else {
                    return true;
                };
                specifier.import_kind == ImportOrExportKind::Value
                    && import.import_kind == ImportOrExportKind::Value
                    && !(rune == "$derived" && import.source.value == "svelte/store")
            }
            _ => true,
        }
    }

    /// `await` outside of functions, in the instance script or in the template.
    fn has_top_level_await(&self) -> bool {
        let nodes = self.semantic.nodes();
        nodes.iter().any(|node| {
            let AstKind::AwaitExpression(expression) = node.kind() else {
                return false;
            };
            self.origin(expression.span) != Some(Origin::ModuleScript)
                && !nodes.ancestors(node.id()).any(|ancestor| {
                    matches!(
                        ancestor.kind(),
                        AstKind::Function(_) | AstKind::ArrowFunctionExpression(_)
                    ) && self.source_span(ancestor.kind().span()).is_some()
                })
        })
    }
}

fn is_rune_call(expression: &Expression<'_>) -> bool {
    let Expression::CallExpression(call) = expression.get_inner_expression() else {
        return false;
    };
    let mut callee = call.callee.get_inner_expression();
    while let Expression::StaticMemberExpression(member) = callee {
        callee = member.object.get_inner_expression();
    }
    if let Expression::CallExpression(call) = callee {
        callee = call.callee.get_inner_expression();
    }
    matches!(callee, Expression::Identifier(id) if RUNES.contains(&id.name.as_str()))
}

/// The name of the property a member expression reads, if it's known.
pub(super) fn member_name(node: AstKind<'_>) -> Option<String> {
    match node {
        AstKind::StaticMemberExpression(member) => Some(member.property.name.to_string()),
        AstKind::ComputedMemberExpression(member) => {
            static_value(&member.expression, None).map(|value| value.to_js_string())
        }
        _ => None,
    }
}

/// The store an identifier subscribes to: `count` for `$count`.
/// `$$props` and the like don't belong to a store.
pub(super) fn store_name(identifier: &str) -> Option<&str> {
    match identifier.strip_prefix('$')? {
        "" => None,
        name if name.starts_with('$') => None,
        name => Some(name),
    }
}

fn parser<'a>(allocator: &'a Allocator, code: &'a str, source_type: SourceType) -> Parser<'a> {
    Parser::new(allocator, code, source_type).with_options(ParseOptions {
        preserve_parens: false,
        ..ParseOptions::default()
    })
}

/// Names that top-level `$: name = …` statements declare implicitly.
fn reactive_variables(
    instance: Option<&Semantic<'_>>,
    module: Option<&Semantic<'_>>,
) -> Vec<String> {
    let Some(instance) = instance else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for statement in &instance.nodes().program().body {
        let Statement::LabeledStatement(labeled) = statement else {
            continue;
        };
        let Statement::ExpressionStatement(body) = &labeled.body else {
            continue;
        };
        if labeled.label.name != "$" {
            continue;
        }
        if let Expression::AssignmentExpression(assignment) = body.expression.without_parentheses()
        {
            collect_target_names(&assignment.left, &mut names);
        }
    }
    let is_declared = |name: &str| {
        [Some(instance), module]
            .into_iter()
            .flatten()
            .any(|semantic| semantic.scoping().get_root_binding(name.into()).is_some())
    };
    names.retain(|name| store_name(name).is_none() && !is_declared(name));
    names.sort_unstable();
    names.dedup();
    names
}

fn collect_target_names(target: &AssignmentTarget<'_>, names: &mut Vec<String>) {
    let rest = match target {
        AssignmentTarget::AssignmentTargetIdentifier(id) => {
            names.push(id.name.to_string());
            return;
        }
        AssignmentTarget::ArrayAssignmentTarget(pattern) => {
            for element in pattern
                .elements
                .iter()
                .filter_map(|e| e.as_assignment_target_maybe_default())
            {
                collect_element_names(element, names);
            }
            &pattern.rest
        }
        AssignmentTarget::ObjectAssignmentTarget(pattern) => {
            for property in &pattern.properties {
                match property {
                    AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(property) => {
                        names.push(property.binding.name.to_string());
                    }
                    AssignmentTargetProperty::AssignmentTargetPropertyProperty(property) => {
                        collect_element_names(&property.binding, names);
                    }
                }
            }
            &pattern.rest
        }
        _ => return,
    };
    if let Some(rest) = rest {
        collect_target_names(&rest.target, names);
    }
}

fn collect_element_names(element: &AssignmentTargetMaybeDefault<'_>, names: &mut Vec<String>) {
    match element {
        AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(target) => {
            collect_target_names(&target.binding, names);
        }
        _ => {
            if let Some(target) = element.as_assignment_target() {
                collect_target_names(target, names);
            }
        }
    }
}

/// Writes the virtual program.
struct Builder<'a> {
    source: &'a str,
    source_type: SourceType,
    /// Parse each template part on its own first and leave out the broken ones.
    check_parts: bool,
    code: String,
    pieces: Vec<Piece>,
    slots: Vec<(u32, Slot<'a>)>,
    origin: Origin,
}

impl<'a> Builder<'a> {
    fn new(source: &'a str, source_type: SourceType, check_parts: bool) -> Self {
        Self {
            source,
            source_type,
            check_parts,
            code: String::with_capacity(source.len() + source.len() / 4),
            pieces: Vec::new(),
            slots: Vec::new(),
            origin: Origin::ModuleScript,
        }
    }

    fn component(&mut self, ast: &'a SvelteAst<'a>, reactive: &[String]) {
        for (script, origin) in [
            (&ast.module, Origin::ModuleScript),
            (&ast.instance, Origin::InstanceScript),
        ] {
            if let Some(script) = script {
                self.origin = origin;
                self.copy(script.content_span);
                self.code.push_str("\n;\n");
            }
        }
        if !reactive.is_empty() {
            self.code.push_str("let ");
            self.code.push_str(&reactive.join(","));
            self.code.push_str(";\n");
        }
        self.origin = Origin::Template;
        self.nodes(&ast.html.nodes);
    }

    fn copy(&mut self, span: Span) {
        self.pieces.push(Piece {
            virtual_start: self.code.len() as u32,
            source: span,
            origin: self.origin,
        });
        self.code.push_str(self.text(span));
    }

    fn text(&self, span: Span) -> &'a str {
        &self.source[span.start as usize..span.end as usize]
    }

    /// Trim whitespace. `None` if nothing is left, or if the part doesn't parse
    /// between `prefix` and `suffix`.
    fn usable(&self, span: Span, prefix: &str, suffix: &str) -> Option<Span> {
        let text = self.text(span);
        let start = span.start + (text.len() - text.trim_start().len()) as u32;
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if self.check_parts {
            let allocator = Allocator::default();
            let code = format!("async function _() {{{prefix}{text}{suffix}}}");
            let parsed = parser(&allocator, &code, self.source_type).parse();
            if parsed.diagnostics.has_errors() {
                return None;
            }
        }
        Some(Span::new(start, start + text.len() as u32))
    }

    /// Whether a directive name is a variable or a member of one.
    /// `font-size` in `style:font-size` isn't.
    fn is_variable(&self, name: Span) -> bool {
        let allocator = Allocator::default();
        let parsed = parser(&allocator, self.text(name), self.source_type).parse_expression();
        let Ok(mut expression) = parsed else {
            return false;
        };
        while let Expression::StaticMemberExpression(member) = expression {
            expression = member.unbox().object;
        }
        expression.is_identifier_reference()
    }

    fn expression(&mut self, span: Span, slot: Slot<'a>) {
        let Some(span) = self.usable(span, "(", "\n);") else {
            return;
        };
        self.slots.push((self.code.len() as u32, slot));
        self.code.push('(');
        self.copy(span);
        // The line break ends a trailing `// comment`.
        self.code.push_str("\n);\n");
    }

    fn declaration(&mut self, keyword: &str, span: Span) {
        if let Some(span) = self.usable(span, keyword, "\n;") {
            self.code.push_str(keyword);
            self.copy(span);
            self.code.push_str("\n;\n");
        }
    }

    /// Write `(params) => { body }` as a statement.
    fn scope(&mut self, params: &[Span], body: impl FnOnce(&mut Self)) {
        self.code.push_str("(async (");
        for param in params {
            if let Some(param) = self.usable(*param, "((", "\n) => {})") {
                self.copy(param);
                self.code.push_str("\n,");
            }
        }
        self.code.push_str(") => {\n");
        body(self);
        self.code.push_str("});\n");
    }

    fn block(&mut self, fragment: &'a Fragment<'a>) {
        self.braced(&fragment.nodes);
    }

    fn braced(&mut self, nodes: &'a [TemplateNode<'a>]) {
        self.code.push_str("{\n");
        self.nodes(nodes);
        self.code.push_str("}\n");
    }

    fn nodes(&mut self, nodes: &'a [TemplateNode<'a>]) {
        for node in nodes {
            self.node(node);
        }
    }

    fn node(&mut self, node: &'a TemplateNode<'a>) {
        match node {
            TemplateNode::Text(_) | TemplateNode::Comment(_) => {}
            TemplateNode::Element(element) => self.element(element),
            TemplateNode::MustacheTag(tag) => self.expression(tag.expression_span, Slot::Text),
            TemplateNode::RawMustacheTag(tag) => self.expression(tag.expression_span, Slot::Text),
            TemplateNode::RenderTag(tag) => self.expression(tag.expression_span, Slot::Other),
            TemplateNode::DebugTag(tag) => {
                for span in &tag.identifier_spans {
                    self.expression(*span, Slot::Other);
                }
            }
            TemplateNode::ConstTag(tag) => self.declaration("const ", tag.declaration_span),
            TemplateNode::DeclarationTag(tag) => self.declaration("", tag.declaration_span),
            TemplateNode::IfBlock(block) => self.if_block(block),
            TemplateNode::EachBlock(block) => self.each_block(block),
            TemplateNode::AwaitBlock(block) => self.await_block(block),
            TemplateNode::KeyBlock(block) => {
                self.expression(block.expression_span, Slot::Other);
                self.block(&block.body);
            }
            TemplateNode::SnippetBlock(block) => self.snippet_block(block),
        }
    }

    fn if_block(&mut self, block: &'a IfBlock<'a>) {
        // `{:else}` is stored as an `{#if}` without a test.
        if !block.test_span.is_empty() {
            self.code.push_str("if (");
            match self.usable(block.test_span, "(", "\n);") {
                Some(test) => self.copy(test),
                None => self.code.push('0'),
            }
            self.code.push_str("\n) ");
        }
        self.block(&block.consequent);
        if let Some(alternate) = &block.alternate {
            self.code.push_str("else ");
            self.braced(std::slice::from_ref(alternate));
        }
    }

    fn each_block(&mut self, block: &'a EachBlock<'a>) {
        self.expression(block.expression_span, Slot::Each(block));
        let params: Vec<Span> = std::iter::once(block.context_span)
            .chain(block.index_span)
            .collect();
        self.scope(&params, |builder| {
            if let Some(key) = block.key_span {
                builder.expression(key, Slot::Other);
            }
            builder.nodes(&block.body.nodes);
        });
        if let Some(fallback) = &block.fallback {
            self.block(fallback);
        }
    }

    fn await_block(&mut self, block: &'a AwaitBlock<'a>) {
        self.expression(block.expression_span, Slot::Await);
        if let Some(pending) = &block.pending {
            self.block(pending);
        }
        for (fragment, binding) in [
            (&block.then, block.then_binding_span),
            (&block.catch, block.catch_binding_span),
        ] {
            if let Some(fragment) = fragment {
                self.scope(binding.as_slice(), |builder| builder.nodes(&fragment.nodes));
            }
        }
    }

    fn snippet_block(&mut self, block: &'a SnippetBlock<'a>) {
        let Some(name) = self.usable(block.name_span, "function ", "() {}") else {
            return;
        };
        self.code.push_str("async function ");
        self.copy(name);
        if let Some(span) = block
            .type_params_span
            .and_then(|span| self.usable(span, "function f<", ">() {}"))
        {
            self.code.push('<');
            self.copy(span);
            self.code.push('>');
        }
        self.code.push('(');
        if let Some(params) = block
            .params_span
            .and_then(|span| self.usable(span, "((", "\n) => {})"))
        {
            self.copy(params);
        }
        self.code.push_str("\n) ");
        self.block(&block.body);
    }

    fn element(&mut self, element: &'a Element<'a>) {
        let lets: Vec<Span> = element
            .attributes
            .iter()
            .zip(&element.attribute_meta)
            .filter_map(|(attribute, meta)| match attribute {
                Attribute::Directive {
                    kind: DirectiveKind::Let,
                    ..
                } => meta.expression_span.or(meta.directive_subject_span),
                _ => None,
            })
            .collect();
        if lets.is_empty() {
            self.attributes(element);
            if !element.children.is_empty() {
                self.braced(&element.children);
            }
            return;
        }
        // `let:` on a component is for its children. On a slotted element the
        // element's own attributes can use it too.
        let is_component = !element.kind().is_html();
        if is_component {
            self.attributes(element);
        }
        self.scope(&lets, |builder| {
            if !is_component {
                builder.attributes(element);
            }
            builder.nodes(&element.children);
        });
    }

    fn attributes(&mut self, element: &'a Element<'a>) {
        for (index, (attribute, meta)) in element
            .attributes
            .iter()
            .zip(&element.attribute_meta)
            .enumerate()
        {
            let slot = Slot::Attribute { element, index };
            if let Attribute::Directive { kind, value, .. } = attribute {
                let names_variable = match kind {
                    DirectiveKind::Let => continue,
                    DirectiveKind::Use
                    | DirectiveKind::Transition
                    | DirectiveKind::In
                    | DirectiveKind::Out
                    | DirectiveKind::Animate => Some(Slot::DirectiveName),
                    // `bind:value`, `class:active` and `style:color` are shorthands.
                    DirectiveKind::Binding
                    | DirectiveKind::Class
                    | DirectiveKind::StyleDirective
                        if matches!(value, AttributeValue::True) =>
                    {
                        Some(slot)
                    }
                    _ => None,
                };
                if let (Some(slot), Some(name)) = (names_variable, meta.directive_subject_span) {
                    if self.is_variable(name) {
                        self.expression(name, slot);
                    }
                }
            }
            for span in meta
                .expression_span
                .into_iter()
                .chain(meta.parts.iter().filter_map(|part| part.expression_span))
            {
                self.expression(span, slot);
            }
        }
    }
}
