//! A whole component as one JavaScript program.
//!
//! Scripts and template expressions share scopes in Svelte: a handler can call a
//! script import, and an `{#each}` variable is only visible inside its block.
//! Like `svelte-eslint-parser`, this rebuilds the component as plain code so one
//! semantic model covers all of it. Expressions are copied verbatim, blocks turn
//! into equivalent JavaScript blocks, and spans map back to the original file.

use crate::ast::{
    Attribute, AttributeValue, AttributeValuePart, DirectiveKind, Element, ElementKind, Fragment,
    SvelteAst, TemplateNode,
};
use oxc::allocator::Allocator;
use oxc::ast::ast::{Argument, BindingPattern, Expression, VariableDeclarator};
use oxc::ast::AstKind;
use oxc::parser::{ParseOptions, Parser};
use oxc::semantic::{NodeId, Semantic, SymbolId};
use oxc::span::{SourceType, Span};
use oxc::syntax::identifier::is_identifier_name;
use oxc::syntax::keyword::is_reserved_keyword;
use rustc_hash::FxHashMap;

/// Callee of the generated call that stands for an `{#each}` block.
const EACH_CALLEE: &str = "$$each";
/// Callee of the generated call that scopes `let:`, `then` and `catch` bindings.
const SCOPE_CALLEE: &str = "$$scope";

/// All spans in `semantic` are program spans. Use [`Self::source_span`] to report.
pub(crate) struct ComponentProgram<'a> {
    pub(crate) semantic: Semantic<'a>,
    pub(crate) is_typescript: bool,
    /// False when the template doesn't parse, so uses in it are unknown.
    pub(crate) has_template: bool,
    chunks: Vec<Chunk>,
    /// Template expressions by the source offset where their `{…}` content starts.
    expressions: FxHashMap<u32, &'a Expression<'a>>,
}

/// A piece of source copied verbatim into the program.
struct Chunk {
    start: u32,
    end: u32,
    source_start: u32,
}

/// The `{#each array as pattern}` block that declares a variable.
pub(crate) struct EachBinding<'a> {
    pub(crate) array: &'a Expression<'a>,
    pub(crate) pattern: &'a BindingPattern<'a>,
}

impl<'a> ComponentProgram<'a> {
    /// `None` when the scripts don't parse. Broken template code is left out.
    pub(crate) fn parse(
        allocator: &'a Allocator,
        ast: &SvelteAst<'_>,
        source: &str,
    ) -> Option<Self> {
        let is_typescript = [&ast.module, &ast.instance]
            .into_iter()
            .flatten()
            .any(|script| matches!(script.lang.as_deref(), Some("ts" | "typescript")));

        let mut builder = Builder {
            source,
            text: String::with_capacity(source.len()),
            chunks: Vec::new(),
        };
        for script in [&ast.module, &ast.instance].into_iter().flatten() {
            builder.copy(script.content_span);
            builder.text.push_str("\n;\n");
        }
        let (scripts_len, scripts_chunks) = (builder.text.len(), builder.chunks.len());
        builder.nodes(&ast.html.nodes);

        let mut has_template = true;
        let program = match parse_program(allocator, &builder.text, is_typescript) {
            Some(program) => program,
            None => {
                has_template = false;
                builder.text.truncate(scripts_len);
                builder.chunks.truncate(scripts_chunks);
                parse_program(allocator, &builder.text, is_typescript)?
            }
        };

        let mut component = Self {
            semantic: crate::linter::semantic_builder().build(program).semantic,
            is_typescript,
            has_template,
            chunks: builder.chunks,
            expressions: FxHashMap::default(),
        };
        component.expressions = component
            .semantic
            .nodes()
            .iter()
            .filter_map(|node| {
                let AstKind::ExpressionStatement(statement) = node.kind() else {
                    return None;
                };
                if !component.is_generated(statement.span.start) {
                    return None;
                }
                let start = component.source_offset(statement.span.start + 1)?;
                Some((start, &statement.expression))
            })
            .collect();
        Some(component)
    }

    /// Map a program span to the component source. `None` for generated code.
    pub(crate) fn source_span(&self, span: Span) -> Option<Span> {
        let start = self.source_offset(span.start)?;
        Some(Span::new(start, start + span.size()))
    }

    /// The template expression whose `{…}` content covers `source_span`.
    pub(crate) fn expression_at(&self, source_span: Span) -> Option<&'a Expression<'a>> {
        self.expressions.get(&source_span.start).copied()
    }

    /// The symbol a reference points to.
    pub(crate) fn symbol_of(
        &self,
        identifier: &oxc::ast::ast::IdentifierReference<'_>,
    ) -> Option<SymbolId> {
        let reference = identifier.reference_id.get()?;
        self.semantic.scoping().get_reference(reference).symbol_id()
    }

    /// The declarator of a plain `const x = …`, not of a destructured variable.
    pub(crate) fn plain_declarator(&self, symbol: SymbolId) -> Option<&'a VariableDeclarator<'a>> {
        let declaration = self.semantic.scoping().symbol_declaration(symbol);
        match self.semantic.nodes().kind(declaration) {
            AstKind::VariableDeclarator(declarator)
                if matches!(declarator.id, BindingPattern::BindingIdentifier(_)) =>
            {
                Some(declarator)
            }
            _ => None,
        }
    }

    /// The `{#each}` block that declares `symbol` in its `as` pattern.
    pub(crate) fn each_binding(&self, symbol: SymbolId) -> Option<EachBinding<'a>> {
        let nodes = self.semantic.nodes();
        let declaration = self.semantic.scoping().symbol_declaration(symbol);
        let AstKind::FormalParameter(parameter) = nodes.kind(declaration) else {
            return None;
        };
        let call = nodes
            .ancestor_kinds(declaration)
            .find_map(|kind| match kind {
                AstKind::CallExpression(call) => Some(call),
                _ => None,
            })?;
        if !self.is_generated(call.span.start) || !call.callee.is_specific_id(EACH_CALLEE) {
            return None;
        }
        let [array, Argument::ArrowFunctionExpression(body)] = call.arguments.as_slice() else {
            return None;
        };
        let item = body.params.items.first()?;
        (item.span == parameter.span).then_some(EachBinding {
            array: array.as_expression()?,
            pattern: &item.pattern,
        })
    }

    /// Whether `node` sits in a function the user wrote. `{#snippet}` counts as one.
    pub(crate) fn is_in_function(&self, node: NodeId) -> bool {
        self.semantic
            .nodes()
            .ancestor_kinds(node)
            .any(|kind| match kind {
                AstKind::Function(_) => true,
                AstKind::ArrowFunctionExpression(arrow) => !self.is_generated(arrow.span.start),
                _ => false,
            })
    }

    /// Whether the code at this program offset isn't in the source.
    pub(crate) fn is_generated(&self, offset: u32) -> bool {
        self.source_offset(offset).is_none()
    }

    fn source_offset(&self, offset: u32) -> Option<u32> {
        let next = self.chunks.partition_point(|chunk| chunk.start <= offset);
        let chunk = &self.chunks[next.checked_sub(1)?];
        (offset < chunk.end).then(|| chunk.source_start + offset - chunk.start)
    }
}

fn parse_program<'a>(
    allocator: &'a Allocator,
    text: &str,
    is_typescript: bool,
) -> Option<&'a oxc::ast::ast::Program<'a>> {
    let source_type = if is_typescript {
        SourceType::ts()
    } else {
        SourceType::mjs()
    };
    // ESTree has no parenthesized expressions, so leave them out here too.
    let options = ParseOptions {
        preserve_parens: false,
        ..ParseOptions::default()
    };
    let parsed = Parser::new(allocator, allocator.alloc_str(text), source_type)
        .with_options(options)
        .parse();
    (!parsed.diagnostics.has_errors()).then(|| &*allocator.alloc(parsed.program))
}

/// The first piece of an attribute value, which decides how a URL starts.
pub(crate) enum ValueStart<'e> {
    Text { value: &'e str, span: Span },
    Expression { content: Span, mustache: Span },
}

/// `None` for boolean attributes and empty values.
pub(crate) fn value_start<'e>(element: &'e Element<'_>, index: usize) -> Option<ValueStart<'e>> {
    let Attribute::NormalAttribute { value, .. } = &element.attributes[index] else {
        return None;
    };
    let meta = element.attribute_meta.get(index)?;
    match value {
        AttributeValue::True => None,
        AttributeValue::Static(value) => (!value.is_empty()).then_some(ValueStart::Text {
            value,
            span: meta.value_span?,
        }),
        AttributeValue::Expression(_) => Some(ValueStart::Expression {
            content: meta.expression_span?,
            mustache: meta.mustache_span?,
        }),
        AttributeValue::Concat(parts) => {
            let part_meta = meta.parts.first()?;
            match parts.first()? {
                AttributeValuePart::Static(value) => Some(ValueStart::Text {
                    value,
                    span: part_meta.span,
                }),
                AttributeValuePart::Expression(_) => Some(ValueStart::Expression {
                    content: part_meta.expression_span?,
                    mustache: part_meta.mustache_span?,
                }),
            }
        }
    }
}

struct Builder<'s> {
    source: &'s str,
    text: String,
    chunks: Vec<Chunk>,
}

impl Builder<'_> {
    fn source_text(&self, span: Span) -> &str {
        &self.source[span.start as usize..span.end as usize]
    }

    fn copy(&mut self, span: Span) {
        let start = self.text.len() as u32;
        self.chunks.push(Chunk {
            start,
            end: start + span.size(),
            source_start: span.start,
        });
        self.text
            .push_str(&self.source[span.start as usize..span.end as usize]);
    }

    /// The newline keeps a trailing `//` comment from hiding the generated code.
    fn expression(&mut self, span: Span) {
        if !self.source_text(span).trim().is_empty() {
            self.text.push('(');
            self.copy(span);
            self.text.push_str("\n);\n");
        }
    }

    /// `bind:value={name}` also writes to `name`.
    fn bound_expression(&mut self, span: Span) {
        if self.is_variable(span) {
            self.copy(span);
            self.text.push_str("++;\n");
        } else {
            self.expression(span);
        }
    }

    fn is_variable(&self, span: Span) -> bool {
        let text = self.source_text(span).trim();
        is_identifier_name(text) && !is_reserved_keyword(text)
    }

    /// Open a function whose parameters are the given patterns.
    fn open_scope(&mut self, patterns: &[Option<Span>]) {
        self.text.push_str("async (");
        for pattern in patterns {
            match pattern {
                Some(span) => self.copy(*span),
                None => self.text.push_str("$$unused"),
            }
            self.text.push_str("\n,");
        }
        self.text.push_str(") => {\n");
    }

    fn close_scope(&mut self) {
        self.text.push_str("});\n");
    }

    fn block(&mut self, fragment: &Fragment<'_>) {
        self.text.push_str("{\n");
        self.nodes(&fragment.nodes);
        self.text.push_str("}\n");
    }

    fn binding_block(&mut self, binding: Option<Span>, fragment: &Fragment<'_>) {
        self.text.push_str(SCOPE_CALLEE);
        self.text.push('(');
        match binding {
            Some(_) => self.open_scope(&[binding]),
            None => self.open_scope(&[]),
        }
        self.nodes(&fragment.nodes);
        self.close_scope();
    }

    fn nodes(&mut self, nodes: &[TemplateNode<'_>]) {
        for node in nodes {
            self.node(node);
        }
    }

    fn node(&mut self, node: &TemplateNode<'_>) {
        match node {
            TemplateNode::Text(_) | TemplateNode::Comment(_) => {}
            TemplateNode::Element(element) => self.element(element),
            TemplateNode::MustacheTag(tag) => self.expression(tag.expression_span),
            TemplateNode::RawMustacheTag(tag) => self.expression(tag.expression_span),
            TemplateNode::RenderTag(tag) => self.expression(tag.expression_span),
            TemplateNode::DebugTag(tag) => {
                for span in &tag.identifier_spans {
                    self.expression(*span);
                }
            }
            TemplateNode::ConstTag(tag) => {
                self.text.push_str("const ");
                self.copy(tag.declaration_span);
                self.text.push_str("\n;\n");
            }
            TemplateNode::DeclarationTag(tag) => {
                self.copy(tag.declaration_span);
                self.text.push_str("\n;\n");
            }
            TemplateNode::IfBlock(block) => {
                self.text.push_str("if (");
                self.copy(block.test_span);
                self.text.push_str("\n) ");
                self.block(&block.consequent);
                if let Some(alternate) = &block.alternate {
                    self.text.push_str("else ");
                    match alternate.as_ref() {
                        // `{:else}` is stored as an if block without a test.
                        TemplateNode::IfBlock(block) if block.test.trim().is_empty() => {
                            self.block(&block.consequent);
                        }
                        node => self.node(node),
                    }
                }
            }
            TemplateNode::EachBlock(block) => {
                self.text.push_str(EACH_CALLEE);
                self.text.push('(');
                self.copy(block.expression_span);
                self.text.push_str("\n, ");
                let item = (!block.context.trim().is_empty()).then_some(block.context_span);
                match block.index_span {
                    Some(index) => self.open_scope(&[item, Some(index)]),
                    None => self.open_scope(&[item]),
                }
                if let Some(key) = block.key_span {
                    self.expression(key);
                }
                self.nodes(&block.body.nodes);
                self.close_scope();
                if let Some(fallback) = &block.fallback {
                    self.block(fallback);
                }
            }
            TemplateNode::AwaitBlock(block) => {
                self.expression(block.expression_span);
                if let Some(pending) = &block.pending {
                    self.block(pending);
                }
                if let Some(then) = &block.then {
                    self.binding_block(block.then_binding_span, then);
                }
                if let Some(catch) = &block.catch {
                    self.binding_block(block.catch_binding_span, catch);
                }
            }
            TemplateNode::KeyBlock(block) => {
                self.expression(block.expression_span);
                self.block(&block.body);
            }
            TemplateNode::SnippetBlock(block) => {
                self.text.push_str("async function ");
                self.copy(block.name_span);
                if let Some(span) = block.type_params_span {
                    self.text.push('<');
                    self.copy(span);
                    self.text.push('>');
                }
                self.text.push('(');
                if let Some(span) = block.params_span {
                    self.copy(span);
                }
                self.text.push_str("\n) ");
                self.block(&block.body);
            }
        }
    }

    fn element(&mut self, element: &Element<'_>) {
        if element.kind() == ElementKind::Component {
            self.expression(element.name_span);
        }
        let let_bindings: Vec<Option<Span>> = element
            .attributes
            .iter()
            .zip(&element.attribute_meta)
            .filter(|(attribute, _)| {
                matches!(
                    attribute,
                    Attribute::Directive {
                        kind: DirectiveKind::Let,
                        ..
                    }
                )
            })
            .map(|(_, meta)| meta.expression_span.or(meta.directive_subject_span))
            .collect();

        if let_bindings.is_empty() {
            self.text.push_str("{\n");
        } else {
            self.text.push_str(SCOPE_CALLEE);
            self.text.push('(');
            self.open_scope(&let_bindings);
        }
        self.attributes(element);
        self.nodes(&element.children);
        if let_bindings.is_empty() {
            self.text.push_str("}\n");
        } else {
            self.close_scope();
        }
    }

    fn attributes(&mut self, element: &Element<'_>) {
        for (attribute, meta) in element.attributes.iter().zip(&element.attribute_meta) {
            let mut is_binding = false;
            if let Attribute::Directive { kind, value, .. } = attribute {
                match kind {
                    DirectiveKind::Let => continue,
                    // The name is an expression: `use:action`, `in:fade`.
                    DirectiveKind::Use
                    | DirectiveKind::Transition
                    | DirectiveKind::In
                    | DirectiveKind::Out
                    | DirectiveKind::Animate => {
                        if let Some(name) = meta.directive_subject_span {
                            self.expression(name);
                        }
                    }
                    // Without a value, `bind:value` stands for `bind:value={value}`.
                    DirectiveKind::Binding
                    | DirectiveKind::Class
                    | DirectiveKind::StyleDirective => {
                        is_binding = matches!(kind, DirectiveKind::Binding);
                        if let (AttributeValue::True, Some(name)) =
                            (value, meta.directive_subject_span)
                        {
                            if is_binding {
                                self.bound_expression(name);
                            } else if self.is_variable(name) {
                                self.expression(name);
                            }
                        }
                    }
                    DirectiveKind::EventHandler => {}
                }
            }
            let parts = meta.parts.iter().filter_map(|part| part.expression_span);
            for span in meta.expression_span.into_iter().chain(parts) {
                if is_binding {
                    self.bound_expression(span);
                } else {
                    self.expression(span);
                }
            }
        }
    }
}
