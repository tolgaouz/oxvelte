//! Finds out whether an expression is a store from the types written in the code.
//!
//! Upstream asks the TypeScript checker. We follow annotations, initializers and
//! imports of local files instead, and only answer "store" when that is certain.
//! Everything we can't follow is [`Type::Unknown`], which is never a store.

use super::component_model::{ComponentModel, Slot};
use oxc::allocator::Allocator;
use oxc::ast::ast::{
    ArrayExpressionElement, AssignmentTarget, BindingPattern, ChainElement, ChainExpression,
    Declaration, ExportSpecifier, Expression, FormalParameters, IdentifierReference,
    MemberExpression, ObjectPropertyKind, Statement, StringLiteral, TSLiteral, TSSignature, TSType,
    TSTypeAnnotation, TSTypeName, VariableDeclarator,
};
use oxc::ast::AstKind;
use oxc::parser::Parser;
use oxc::semantic::{NodeId, Semantic, SymbolId};
use oxc::span::{GetSpan, SourceType, Span};
use oxc::syntax::operator::{BinaryOperator, LogicalOperator};
use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Files followed through imports in one chain.
const MAX_FILE_DEPTH: usize = 8;

#[derive(Debug, Clone)]
pub(super) enum Type {
    /// Not followed. Says nothing about the value.
    Unknown,
    /// `any` or `unknown` in the code, which also swallow the rest of a union.
    Any,
    /// `null` or `undefined`.
    Nullish,
    Store,
    Function(Rc<FunctionType>),
    Object(Rc<Vec<(String, Type)>>),
    Array(Rc<Type>),
    Union(Rc<Vec<Type>>),
    Intersection(Rc<Vec<Type>>),
    /// `import * as module`.
    Module(Rc<ModuleRef>),
}

#[derive(Debug)]
pub(super) struct FunctionType {
    params: Vec<Type>,
    returns: Type,
}

#[derive(Debug)]
pub(super) struct ModuleRef {
    source: String,
    importer: Option<PathBuf>,
}

impl Type {
    fn function(params: Vec<Type>, returns: Type) -> Self {
        Self::Function(Rc::new(FunctionType { params, returns }))
    }

    fn union(types: Vec<Type>) -> Self {
        Self::Union(Rc::new(types))
    }

    /// Whether this is a store. `consistent` needs every type of a union to be one.
    pub(super) fn is_store(&self, consistent: bool) -> bool {
        match self {
            Self::Store => true,
            Self::Union(_) if self.is_any() => false,
            Self::Union(types) if consistent => {
                !types.is_empty() && types.iter().all(|t| t.is_store(true))
            }
            Self::Union(types) | Self::Intersection(types) => {
                types.iter().any(|t| t.is_store(consistent))
            }
            Self::Object(members) => members
                .iter()
                .any(|(name, member)| name == "subscribe" && member.is_store_subscribe()),
            _ => false,
        }
    }

    fn is_any(&self) -> bool {
        match self {
            Self::Any => true,
            Self::Union(types) => types.iter().any(Type::is_any),
            _ => false,
        }
    }

    /// A store's `subscribe` takes the `run` and `invalidate` callbacks.
    fn is_store_subscribe(&self) -> bool {
        matches!(self, Self::Function(function)
            if function.params.len() >= 2
                && function.params[..2].iter().all(Type::is_callable))
    }

    /// Whether this may be called.
    pub(super) fn is_callable(&self) -> bool {
        match self {
            Self::Function(_) => true,
            Self::Union(types) | Self::Intersection(types) => types.iter().any(Type::is_callable),
            _ => false,
        }
    }

    fn may_be_nullish(&self) -> bool {
        match self {
            Self::Unknown | Self::Any | Self::Nullish => true,
            Self::Union(types) => types.iter().any(Type::may_be_nullish),
            _ => false,
        }
    }

    fn without_nullish(self) -> Self {
        match self {
            Self::Nullish => Self::union(Vec::new()),
            Self::Union(types) => Self::union(
                types
                    .iter()
                    .filter(|t| !matches!(t, Self::Nullish))
                    .map(|t| t.clone().without_nullish())
                    .collect(),
            ),
            other => other,
        }
    }

    fn element(&self) -> Self {
        match self {
            Self::Array(element) => (**element).clone(),
            Self::Union(types) => Self::union(types.iter().map(Type::element).collect()),
            _ => Self::Unknown,
        }
    }

    fn returns(&self) -> Self {
        match self {
            Self::Function(function) => function.returns.clone(),
            _ => Self::Unknown,
        }
    }
}

/// Types of exports, by importing directory-resolved file and name.
type ExportCache = Rc<RefCell<FxHashMap<(PathBuf, String), Type>>>;

/// Works out types inside one file.
pub(super) struct TypeResolver<'c, 'a> {
    semantic: &'c Semantic<'a>,
    /// Set for the linted component, unset for imported files.
    component: Option<&'c ComponentModel<'a>>,
    path: Option<PathBuf>,
    file_depth: usize,
    /// `Unknown` while a symbol is being worked out, so cycles end.
    symbols: RefCell<FxHashMap<SymbolId, Type>>,
    exports: ExportCache,
}

impl<'c, 'a> TypeResolver<'c, 'a> {
    pub(super) fn new(component: &'c ComponentModel<'a>, path: Option<&str>) -> Self {
        Self {
            semantic: component.semantic(),
            component: Some(component),
            path: path.map(PathBuf::from),
            file_depth: 0,
            symbols: RefCell::default(),
            exports: ExportCache::default(),
        }
    }

    pub(super) fn expression(&self, expression: &Expression<'_>) -> Type {
        if let Some(member) = expression.as_member_expression() {
            return self.member(member);
        }
        match expression {
            Expression::Identifier(id) => self.identifier(id),
            Expression::NullLiteral(_) => Type::Nullish,
            Expression::ParenthesizedExpression(inner) => self.expression(&inner.expression),
            Expression::TSAsExpression(cast) => self.ts_type(&cast.type_annotation),
            Expression::TSTypeAssertion(cast) => self.ts_type(&cast.type_annotation),
            Expression::TSSatisfiesExpression(inner) => self.expression(&inner.expression),
            Expression::TSNonNullExpression(inner) => {
                self.expression(&inner.expression).without_nullish()
            }
            Expression::ChainExpression(chain) => {
                let value = match chain.expression.as_member_expression() {
                    Some(member) => self.member(member),
                    None => match &chain.expression {
                        ChainElement::CallExpression(call) => {
                            self.expression(&call.callee).without_nullish().returns()
                        }
                        _ => Type::Unknown,
                    },
                };
                if self.may_short_circuit(chain) {
                    Type::union(vec![value, Type::Nullish])
                } else {
                    value
                }
            }
            Expression::CallExpression(call) => {
                if let (Some(arguments), true) =
                    (&call.type_arguments, self.is_get_context(&call.callee))
                {
                    return arguments
                        .params
                        .first()
                        .map_or(Type::Unknown, |context| self.ts_type(context));
                }
                self.expression(&call.callee).returns()
            }
            Expression::ArrowFunctionExpression(arrow) => self.function(
                &arrow.params,
                arrow.return_type.as_deref(),
                arrow.get_expression().filter(|_| !arrow.r#async),
            ),
            Expression::FunctionExpression(function) => {
                self.function(&function.params, function.return_type.as_deref(), None)
            }
            Expression::ObjectExpression(object) => {
                let mut members = Vec::new();
                for property in &object.properties {
                    let (key, value) = match property {
                        ObjectPropertyKind::ObjectProperty(property) => {
                            (&property.key, self.expression(&property.value))
                        }
                        ObjectPropertyKind::MethodProperty(method) => {
                            let function = &method.value;
                            let return_type = function.return_type.as_deref();
                            (
                                &method.key,
                                self.function(&function.params, return_type, None),
                            )
                        }
                        ObjectPropertyKind::SpreadProperty(_) => continue,
                    };
                    if let Some(name) = key.static_name() {
                        members.push((name.display().to_string(), value));
                    }
                }
                Type::Object(Rc::new(members))
            }
            Expression::ArrayExpression(array) => {
                let elements = array
                    .elements
                    .iter()
                    .map(|element| match element {
                        ArrayExpressionElement::SpreadElement(spread) => {
                            self.expression(&spread.argument).element()
                        }
                        element => element
                            .as_expression()
                            .map_or(Type::Nullish, |element| self.expression(element)),
                    })
                    .collect();
                Type::Array(Rc::new(Type::union(elements)))
            }
            Expression::ConditionalExpression(conditional) => Type::union(vec![
                self.expression(&conditional.consequent),
                self.expression(&conditional.alternate),
            ]),
            Expression::LogicalExpression(logical) => {
                let left = self.expression(&logical.left);
                let right = self.expression(&logical.right);
                match logical.operator {
                    LogicalOperator::Or | LogicalOperator::Coalesce if !left.may_be_nullish() => {
                        left
                    }
                    LogicalOperator::Or | LogicalOperator::Coalesce => {
                        Type::union(vec![left.without_nullish(), right])
                    }
                    // A store is always truthy, so `store && value` is `value`.
                    LogicalOperator::And if left.is_store(true) => right,
                    LogicalOperator::And => Type::union(vec![Type::Unknown, right]),
                }
            }
            Expression::AssignmentExpression(assignment) if assignment.operator.is_assign() => {
                self.expression(&assignment.right)
            }
            Expression::SequenceExpression(sequence) => sequence
                .expressions
                .last()
                .map_or(Type::Unknown, |last| self.expression(last)),
            // Awaiting a store gives the store. We don't model promises.
            Expression::AwaitExpression(inner) => match self.expression(&inner.argument) {
                Type::Store => Type::Store,
                _ => Type::Unknown,
            },
            _ => Type::Unknown,
        }
    }

    /// Whether a `?.` in the chain may stop it and give `undefined`.
    fn may_short_circuit(&self, chain: &ChainExpression<'_>) -> bool {
        let step = |optional: bool, object: &Expression<'_>| {
            optional && self.expression(object).may_be_nullish()
        };
        let (mut stops, mut object) = match &chain.expression {
            ChainElement::CallExpression(call) => (step(call.optional, &call.callee), &call.callee),
            element => match element.as_member_expression() {
                Some(member) => (step(member.optional(), member.object()), member.object()),
                None => return true,
            },
        };
        while !stops {
            let (optional, inner) = match object {
                Expression::CallExpression(call) => (call.optional, &call.callee),
                object => match object.as_member_expression() {
                    Some(member) => (member.optional(), member.object()),
                    None => break,
                },
            };
            stops = step(optional, inner);
            object = inner;
        }
        stops
    }

    pub(super) fn member(&self, member: &MemberExpression<'_>) -> Type {
        let object = self.expression(member.object());
        match member.static_property_name() {
            Some(name) => self.property(&object, name.as_str().unwrap_or_default()),
            None => object.element(),
        }
    }

    fn property(&self, object: &Type, name: &str) -> Type {
        match object {
            Type::Object(members) => members
                .iter()
                .rev()
                .find(|(member, _)| member == name)
                .map_or(Type::Unknown, |(_, member)| member.clone()),
            Type::Intersection(types) => types
                .iter()
                .map(|t| self.property(t, name))
                .find(|t| !matches!(t, Type::Unknown))
                .unwrap_or(Type::Unknown),
            Type::Union(types) => Type::union(
                types
                    .iter()
                    .filter(|t| !matches!(t, Type::Nullish))
                    .map(|t| self.property(t, name))
                    .collect(),
            ),
            Type::Module(module) => self.export(&module.source, module.importer.as_deref(), name),
            _ => Type::Unknown,
        }
    }

    pub(super) fn identifier(&self, id: &IdentifierReference<'_>) -> Type {
        let Some(reference) = id
            .reference_id
            .get()
            .map(|reference| self.semantic.scoping().get_reference(reference))
        else {
            return Type::Unknown;
        };
        let Some(symbol) = reference.symbol_id() else {
            return match id.name.as_str() {
                "undefined" => Type::Nullish,
                _ => Type::Unknown,
            };
        };
        let declared = self.symbol(symbol);
        if self.is_checked_truthy(reference.node_id(), symbol) {
            declared.without_nullish()
        } else {
            declared
        }
    }

    /// Whether `node` only runs after a check like `if (symbol)`.
    fn is_checked_truthy(&self, node: NodeId, symbol: SymbolId) -> bool {
        let nodes = self.semantic.nodes();
        let is_reassigned = self.semantic.scoping().symbol_is_mutated(symbol);
        let span = nodes.kind(node).span();
        for ancestor in nodes.ancestor_kinds(node) {
            let (test, checked) = match ancestor {
                AstKind::IfStatement(statement) => (&statement.test, statement.consequent.span()),
                AstKind::ConditionalExpression(conditional) => {
                    (&conditional.test, conditional.consequent.span())
                }
                AstKind::LogicalExpression(logical) if logical.operator == LogicalOperator::And => {
                    (&logical.left, logical.right.span())
                }
                // The variable may have changed by the time a callback runs.
                AstKind::Function(_) | AstKind::ArrowFunctionExpression(_) if is_reassigned => {
                    return false;
                }
                _ => continue,
            };
            if checked.contains_inclusive(span) && self.implies_truthy(test, symbol) {
                return true;
            }
        }
        false
    }

    fn implies_truthy(&self, test: &Expression<'_>, symbol: SymbolId) -> bool {
        match test {
            Expression::Identifier(id) => id.reference_id.get().is_some_and(|reference| {
                self.semantic.scoping().get_reference(reference).symbol_id() == Some(symbol)
            }),
            Expression::LogicalExpression(logical) if logical.operator == LogicalOperator::And => {
                self.implies_truthy(&logical.left, symbol)
                    || self.implies_truthy(&logical.right, symbol)
            }
            Expression::BinaryExpression(binary)
                if binary.operator == BinaryOperator::Inequality
                    && binary.right.is_null_or_undefined() =>
            {
                self.implies_truthy(&binary.left, symbol)
            }
            _ => false,
        }
    }

    fn symbol(&self, symbol: SymbolId) -> Type {
        if let Some(known) = self.symbols.borrow().get(&symbol) {
            return known.clone();
        }
        self.symbols.borrow_mut().insert(symbol, Type::Unknown);
        let resolved = self.declared_type(symbol);
        self.symbols.borrow_mut().insert(symbol, resolved.clone());
        resolved
    }

    fn declared_type(&self, symbol: SymbolId) -> Type {
        let scoping = self.semantic.scoping();
        let nodes = self.semantic.nodes();
        if self
            .component
            .is_some_and(|component| component.is_reactive_variable(symbol))
        {
            return self.reactive_variable(symbol);
        }
        let name_span = scoping.symbol_span(symbol);
        let declaration = scoping.symbol_declaration(symbol);
        match nodes.kind(declaration) {
            AstKind::VariableDeclarator(declarator) => {
                let whole = self.declarator(declarator);
                self.pattern(&declarator.id, whole, name_span)
                    .unwrap_or(Type::Unknown)
            }
            AstKind::FormalParameter(param) => {
                let whole = if let Some(annotation) = &param.type_annotation {
                    self.ts_type(&annotation.type_annotation)
                } else if let Some(initializer) = &param.initializer {
                    self.expression(initializer)
                } else {
                    self.each_item(name_span)
                };
                self.pattern(&param.pattern, whole, name_span)
                    .unwrap_or(Type::Unknown)
            }
            AstKind::Function(function) => {
                self.function(&function.params, function.return_type.as_deref(), None)
            }
            AstKind::TSTypeAliasDeclaration(alias) => self.ts_type(&alias.type_annotation),
            AstKind::TSInterfaceDeclaration(interface) => {
                let mut parts = vec![self.signatures(&interface.body.body)];
                parts.extend(
                    interface
                        .extends
                        .iter()
                        .map(|parent| self.type_name(&parent.type_name)),
                );
                Type::Intersection(Rc::new(parts))
            }
            AstKind::ImportSpecifier(_)
            | AstKind::ImportDefaultSpecifier(_)
            | AstKind::ImportNamespaceSpecifier(_) => self.import(declaration),
            _ => Type::Unknown,
        }
    }

    fn declarator(&self, declarator: &VariableDeclarator<'_>) -> Type {
        if let Some(annotation) = &declarator.type_annotation {
            return self.ts_type(&annotation.type_annotation);
        }
        match declarator.init.as_ref().map(|init| self.expression(init)) {
            // `let store = null` takes its type from later assignments.
            None | Some(Type::Nullish) => Type::Unknown,
            Some(init) => init,
        }
    }

    /// The type of the name at `name_span` when `pattern` is matched with `whole`.
    /// `None` if the pattern doesn't declare it.
    fn pattern(&self, pattern: &BindingPattern<'_>, whole: Type, name_span: Span) -> Option<Type> {
        match pattern {
            BindingPattern::BindingIdentifier(id) => (id.span == name_span).then_some(whole),
            BindingPattern::ObjectPattern(object) => {
                object.properties.iter().find_map(|property| {
                    let value = property.key.static_name().map_or(Type::Unknown, |name| {
                        self.property(&whole, name.as_str().unwrap_or_default())
                    });
                    self.pattern(&property.value, value, name_span)
                })
            }
            BindingPattern::ArrayPattern(array) => array
                .elements
                .iter()
                .filter_map(|element| element.as_binding_pattern())
                .find_map(|element| self.pattern(element, whole.element(), name_span)),
            BindingPattern::AssignmentPattern(pattern) => {
                let value = Type::union(vec![
                    whole.without_nullish(),
                    self.expression(&pattern.right),
                ]);
                self.pattern(&pattern.left, value, name_span)
            }
        }
    }

    /// The item type of the `{#each}` block that declares the name at `name_span`.
    fn each_item(&self, name_span: Span) -> Type {
        let item = self.component.and_then(|component| {
            let name = component.source_span(name_span)?;
            component
                .template_expressions()
                .find_map(|(slot, list)| match slot {
                    Slot::Each(block) if block.context_span.contains_inclusive(name) => {
                        Some(self.expression(list).element())
                    }
                    _ => None,
                })
        });
        item.unwrap_or(Type::Unknown)
    }

    /// The type of `name` in `$: name = value`.
    fn reactive_variable(&self, symbol: SymbolId) -> Type {
        let name = self.semantic.scoping().symbol_name(symbol);
        self.component
            .into_iter()
            .flat_map(ComponentModel::reactive_statements)
            .find_map(|statement| {
                let Statement::ExpressionStatement(body) = &statement.body else {
                    return None;
                };
                let Expression::AssignmentExpression(assignment) = &body.expression else {
                    return None;
                };
                match &assignment.left {
                    AssignmentTarget::AssignmentTargetIdentifier(id) if id.name == name => {
                        Some(self.expression(&assignment.right))
                    }
                    _ => None,
                }
            })
            .unwrap_or(Type::Unknown)
    }

    fn function(
        &self,
        params: &FormalParameters<'_>,
        return_type: Option<&TSTypeAnnotation<'_>>,
        returned: Option<&Expression<'_>>,
    ) -> Type {
        let params = params
            .items
            .iter()
            .map(|param| match &param.type_annotation {
                Some(annotation) => self.ts_type(&annotation.type_annotation),
                None => Type::Unknown,
            })
            .collect();
        let returns = match (return_type, returned) {
            (Some(annotation), _) => self.ts_type(&annotation.type_annotation),
            // `() => value`
            (None, Some(value)) => self.expression(value),
            _ => Type::Unknown,
        };
        Type::function(params, returns)
    }

    fn ts_type(&self, ty: &TSType<'_>) -> Type {
        match ty {
            TSType::TSAnyKeyword(_) | TSType::TSUnknownKeyword(_) => Type::Any,
            TSType::TSNullKeyword(_) | TSType::TSUndefinedKeyword(_) => Type::Nullish,
            TSType::TSParenthesizedType(inner) => self.ts_type(&inner.type_annotation),
            TSType::TSTypeOperatorType(inner) => self.ts_type(&inner.type_annotation),
            TSType::TSUnionType(union) => {
                Type::union(union.types.iter().map(|t| self.ts_type(t)).collect())
            }
            TSType::TSIntersectionType(intersection) => Type::Intersection(Rc::new(
                intersection.types.iter().map(|t| self.ts_type(t)).collect(),
            )),
            TSType::TSArrayType(array) => Type::Array(Rc::new(self.ts_type(&array.element_type))),
            TSType::TSFunctionType(function) => {
                self.function(&function.params, Some(&function.return_type), None)
            }
            TSType::TSTypeLiteral(literal) => self.signatures(&literal.members),
            TSType::TSTypeQuery(query) => query
                .expr_name
                .as_ts_type_name()
                .map_or(Type::Unknown, |name| self.type_name(name)),
            TSType::TSIndexedAccessType(access) => {
                let object = self.ts_type(&access.object_type);
                match &access.index_type {
                    TSType::TSLiteralType(literal) => match &literal.literal {
                        TSLiteral::StringLiteral(name) => {
                            self.property(&object, name.value.as_str().unwrap_or_default())
                        }
                        _ => Type::Unknown,
                    },
                    TSType::TSNumberKeyword(_) => object.element(),
                    _ => Type::Unknown,
                }
            }
            TSType::TSTypeReference(reference) => {
                let argument = || {
                    reference
                        .type_arguments
                        .as_ref()
                        .and_then(|arguments| arguments.params.first())
                        .map_or(Type::Unknown, |argument| self.ts_type(argument))
                };
                match &reference.type_name {
                    TSTypeName::IdentifierReference(id) if self.is_global(id) => {
                        match id.name.as_str() {
                            "Array" | "ReadonlyArray" => Type::Array(Rc::new(argument())),
                            "NonNullable" => argument().without_nullish(),
                            "Readonly" => argument(),
                            _ => Type::Unknown,
                        }
                    }
                    name => self.type_name(name),
                }
            }
            _ => Type::Unknown,
        }
    }

    fn is_global(&self, id: &IdentifierReference<'_>) -> bool {
        let scoping = self.semantic.scoping();
        id.reference_id
            .get()
            .is_none_or(|reference| scoping.get_reference(reference).symbol_id().is_none())
    }

    fn type_name(&self, name: &TSTypeName<'_>) -> Type {
        match name {
            TSTypeName::IdentifierReference(id) => self.identifier(id),
            TSTypeName::QualifiedName(qualified) => {
                self.property(&self.type_name(&qualified.left), &qualified.right.name)
            }
            TSTypeName::ThisExpression(_) => Type::Unknown,
        }
    }

    /// The type of an interface body or object type.
    fn signatures(&self, signatures: &[TSSignature<'_>]) -> Type {
        let mut members = Vec::new();
        let mut call = None;
        for signature in signatures {
            let (key, optional, member) = match signature {
                TSSignature::TSPropertySignature(property) => {
                    let member = property
                        .type_annotation
                        .as_ref()
                        .map_or(Type::Unknown, |annotation| {
                            self.ts_type(&annotation.type_annotation)
                        });
                    (&property.key, property.optional, member)
                }
                TSSignature::TSMethodSignature(method) => {
                    let member = self.function(&method.params, method.return_type.as_deref(), None);
                    (&method.key, method.optional, member)
                }
                TSSignature::TSCallSignatureDeclaration(signature) => {
                    call = Some(self.function(
                        &signature.params,
                        signature.return_type.as_deref(),
                        None,
                    ));
                    continue;
                }
                _ => continue,
            };
            let Some(name) = key.static_name() else {
                continue;
            };
            let member = if optional {
                Type::union(vec![member, Type::Nullish])
            } else {
                member
            };
            members.push((name.display().to_string(), member));
        }
        let object = Type::Object(Rc::new(members));
        match call {
            Some(call) => Type::Intersection(Rc::new(vec![object, call])),
            None => object,
        }
    }

    fn is_get_context(&self, callee: &Expression<'_>) -> bool {
        let Expression::Identifier(id) = callee else {
            return false;
        };
        let scoping = self.semantic.scoping();
        id.reference_id
            .get()
            .and_then(|reference| scoping.get_reference(reference).symbol_id())
            .is_some_and(|symbol| {
                let declaration = scoping.symbol_declaration(symbol);
                let nodes = self.semantic.nodes();
                matches!(
                    (nodes.kind(declaration), nodes.parent_kind(declaration)),
                    (AstKind::ImportSpecifier(specifier), AstKind::ImportDeclaration(import))
                        if specifier.imported.name() == "getContext"
                            && import.source.value == "svelte"
                )
            })
    }

    fn import(&self, specifier: NodeId) -> Type {
        let nodes = self.semantic.nodes();
        let AstKind::ImportDeclaration(import) = nodes.parent_kind(specifier) else {
            return Type::Unknown;
        };
        let source = module_path(&import.source);
        let importer = self.path.as_deref();
        match nodes.kind(specifier) {
            AstKind::ImportSpecifier(specifier) => {
                self.export(source, importer, &specifier.imported.name())
            }
            AstKind::ImportDefaultSpecifier(_) => self.export(source, importer, "default"),
            AstKind::ImportNamespaceSpecifier(_) => module_type(source, importer),
            _ => Type::Unknown,
        }
    }

    /// The type of the export `name` of the module `source`, imported by `importer`.
    fn export(&self, source: &str, importer: Option<&Path>, name: &str) -> Type {
        if let Some(known) = library_export(source, name) {
            return known;
        }
        if self.file_depth >= MAX_FILE_DEPTH {
            return Type::Unknown;
        }
        let Some((path, content)) = importer.and_then(|importer| read_module(source, importer))
        else {
            return Type::Unknown;
        };
        let key = (path.clone(), name.to_string());
        if let Some(known) = self.exports.borrow().get(&key) {
            return known.clone();
        }
        self.exports.borrow_mut().insert(key.clone(), Type::Unknown);

        let allocator = Allocator::default();
        let source_type = SourceType::from_path(&path).unwrap_or_else(|_| SourceType::ts());
        let parsed = Parser::new(&allocator, &content, source_type).parse();
        let semantic = crate::linter::semantic_builder()
            .build(&parsed.program)
            .semantic;
        let resolver = TypeResolver {
            semantic: &semantic,
            component: None,
            path: Some(path),
            file_depth: self.file_depth + 1,
            symbols: RefCell::default(),
            exports: Rc::clone(&self.exports),
        };
        let resolved = resolver.own_export(name);
        self.exports.borrow_mut().insert(key, resolved.clone());
        resolved
    }

    /// The type of something this file exports.
    fn own_export(&self, name: &str) -> Type {
        let importer = self.path.as_deref();
        for statement in &self.semantic.nodes().program().body {
            let found = match statement {
                Statement::ExportDeclaration(export) => {
                    self.exported_declaration(&export.declaration, name)
                }
                Statement::ExportNamedDeclaration(export) => {
                    exported_local(&export.specifiers, name)
                        .and_then(|local| self.root_symbol(local))
                }
                Statement::ExportFromDeclaration(export) => {
                    exported_local(&export.specifiers, name)
                        .map(|local| self.export(module_path(&export.source), importer, local))
                }
                Statement::ExportDefaultDeclaration(export) if name == "default" => export
                    .declaration
                    .as_expression()
                    .map(|value| self.expression(value)),
                Statement::ExportAllDeclaration(export) => match &export.exported {
                    Some(exported) if exported.name() == name => {
                        Some(module_type(module_path(&export.source), importer))
                    }
                    Some(_) => None,
                    None => Some(self.export(module_path(&export.source), importer, name))
                        .filter(|found| !matches!(found, Type::Unknown)),
                },
                _ => None,
            };
            if let Some(found) = found {
                return found;
            }
        }
        Type::Unknown
    }

    fn exported_declaration(&self, declaration: &Declaration<'_>, name: &str) -> Option<Type> {
        let declares = match declaration {
            Declaration::VariableDeclaration(declaration) => declaration
                .declarations
                .iter()
                .flat_map(|declarator| declarator.id.get_binding_identifiers())
                .any(|id| id.name == name),
            declaration => declaration.id().is_some_and(|id| id.name == name),
        };
        declares.then(|| self.root_symbol(name)).flatten()
    }

    fn root_symbol(&self, name: &str) -> Option<Type> {
        self.semantic
            .scoping()
            .get_root_binding(name.into())
            .map(|symbol| self.symbol(symbol))
    }
}

/// The local name of what `export { local as name }` exports.
fn exported_local<'a>(specifiers: &[ExportSpecifier<'a>], name: &str) -> Option<&'a str> {
    specifiers
        .iter()
        .find(|specifier| specifier.exported.name() == name)
        .map(|specifier| specifier.local.name().as_str())
}

/// The path of an import. Paths that aren't valid Unicode lead nowhere.
fn module_path<'a>(source: &StringLiteral<'a>) -> &'a str {
    source.value.as_str().unwrap_or_default()
}

fn module_type(source: &str, importer: Option<&Path>) -> Type {
    Type::Module(Rc::new(ModuleRef {
        source: source.to_string(),
        importer: importer.map(Path::to_path_buf),
    }))
}

/// Exports of well-known packages, which we don't read from `node_modules`.
fn library_export(source: &str, name: &str) -> Option<Type> {
    let function = |returns| Type::function(Vec::new(), returns);
    match (source, name) {
        ("svelte/store", "writable" | "readable" | "derived" | "readonly" | "toStore")
        | ("svelte/motion", "tweened" | "spring") => Some(function(Type::Store)),
        ("svelte/store", "Writable" | "Readable")
        | ("svelte/motion", "Tweened")
        | ("$app/stores", "page" | "navigating" | "updated")
        | (
            "svelte-i18n",
            "_" | "t" | "format" | "date" | "number" | "time" | "json" | "locale" | "locales"
            | "dictionary" | "isLoading",
        ) => Some(Type::Store),
        ("svelte/store", "Subscriber" | "Unsubscriber" | "Updater" | "StartStopNotifier")
        | ("svelte/action", "Action") => Some(function(Type::Unknown)),
        _ => None,
    }
}

/// Find and read a module imported with a relative or `$lib` path.
fn read_module(source: &str, importer: &Path) -> Option<(PathBuf, String)> {
    let base = if source.starts_with('.') {
        importer.parent()?.join(source)
    } else {
        let rest = source.strip_prefix("$lib")?;
        let lib = std::path::absolute(importer)
            .ok()?
            .ancestors()
            .map(|directory| directory.join("src/lib"))
            .find(|lib| lib.is_dir())?;
        lib.join(rest.trim_start_matches('/'))
    };
    let base = base.to_str()?;
    // TypeScript allows importing `./store.ts` as `./store.js`.
    let stem = base.strip_suffix(".js").unwrap_or(base);
    [
        format!("{stem}.ts"),
        format!("{stem}.d.ts"),
        base.to_string(),
        format!("{base}.js"),
        format!("{base}/index.ts"),
        format!("{base}/index.js"),
    ]
    .into_iter()
    .filter(|path| path.ends_with(".ts") || path.ends_with(".js"))
    .find_map(|path| {
        let content = std::fs::read_to_string(&path).ok()?;
        Some((PathBuf::from(path), content))
    })
}
