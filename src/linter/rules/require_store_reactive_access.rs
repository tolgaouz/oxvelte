//! `svelte/require-store-reactive-access` — disallow using a store itself as an operand.
//! ⭐ Recommended 🔧 Fixable

use super::component_model::{store_name, ComponentModel, Origin, Slot};
use super::declaration_kind;
use super::store_types::{Type, TypeResolver};
use crate::ast::{Attribute, AttributeValue, DirectiveKind, Element, ElementKind, SvelteSpecial};
use crate::linter::{Fix, LintContext, Rule};
use oxc::ast::ast::{
    AssignmentExpression, AssignmentTarget, BindingPattern, CallExpression, ChainElement,
    Expression, IdentifierReference, LogicalExpression, PropertyKey, SimpleAssignmentTarget,
    VariableDeclarationKind,
};
use oxc::ast::AstKind;
use oxc::semantic::{NodeId, SymbolId};
use oxc::span::{GetSpan, Span};
use oxc::syntax::operator::{AssignmentOperator, LogicalOperator, UnaryOperator};
use rustc_hash::{FxHashMap, FxHashSet};

const MESSAGE: &str = "Use the $ prefix or the get function to access reactive values instead of accessing the raw store.";

pub struct RequireStoreReactiveAccess;

impl Rule for RequireStoreReactiveAccess {
    fn name(&self) -> &'static str {
        "svelte/require-store-reactive-access"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        if ctx.is_svelte_module {
            return;
        }
        let is_typescript = [&ctx.ast.instance, &ctx.ast.module]
            .into_iter()
            .flatten()
            .any(|script| matches!(script.lang.as_deref(), Some("ts" | "typescript")));
        let Some(component) = ctx.component_model() else {
            return;
        };
        let creator_calls = component.store_calls();
        let stores = if is_typescript {
            Stores::Typed(TypeResolver::new(&component, ctx.file_path.as_deref()))
        } else {
            Stores::Variables(store_variables(&component, &creator_calls))
        };
        let mut checker = Checker {
            component: &component,
            stores,
            creator_calls: creator_calls
                .iter()
                .map(|(call, _)| call.node_id.get())
                .collect(),
            event_attributes: ctx.svelte_version.is_unknown()
                || ctx.svelte_version.includes_major(5),
            reports: Vec::new(),
        };
        for (slot, expression) in component.template_expressions() {
            checker.template_expression(slot, expression);
        }
        for node in component.semantic().nodes().iter() {
            checker.node(node.kind());
        }
        for (span, fix) in checker.reports {
            match fix {
                Some(fix) => ctx.diagnostic_with_fix(MESSAGE, span, fix),
                None => ctx.diagnostic(MESSAGE, span),
            }
        }
    }
}

/// How stores are recognized.
enum Stores<'c, 'a> {
    /// In TypeScript, by type.
    Typed(TypeResolver<'c, 'a>),
    /// In JavaScript, variables initialized with `writable()` and the like.
    /// The value tells whether the variable is a `const`.
    Variables(FxHashMap<SymbolId, bool>),
}

fn store_variables(
    component: &ComponentModel<'_>,
    creator_calls: &[(&CallExpression<'_>, String)],
) -> FxHashMap<SymbolId, bool> {
    creator_calls
        .iter()
        .filter_map(|(call, _)| {
            let AstKind::VariableDeclarator(declarator) = component.parent_kind(call.node_id.get())
            else {
                return None;
            };
            let BindingPattern::BindingIdentifier(id) = &declarator.id else {
                return None;
            };
            let is_const = declaration_kind(component.semantic(), declarator)
                == Some(VariableDeclarationKind::Const);
            Some((id.symbol_id(), is_const))
        })
        .collect()
}

/// Something that may be a store: an expression or an assignment target.
#[derive(Clone, Copy)]
enum Operand<'e, 'a> {
    Expression(&'e Expression<'a>),
    Target(&'e SimpleAssignmentTarget<'a>),
}

impl<'e, 'a> Operand<'e, 'a> {
    fn identifier(self) -> Option<&'e IdentifierReference<'a>> {
        match self {
            Self::Expression(Expression::Identifier(id)) => Some(id),
            Self::Target(SimpleAssignmentTarget::AssignmentTargetIdentifier(id)) => Some(id),
            _ => None,
        }
    }

    fn span(self) -> Span {
        match self {
            Self::Expression(expression) => expression.span(),
            Self::Target(target) => target.span(),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Options {
    /// Needs to be a store for certain: a check like `if (store)` is fine for a
    /// variable that may hold something else.
    consistent: bool,
    disable_fix: bool,
    /// Some stores are also functions, e.g. melt-ui builders are stores and
    /// actions. Using them as functions is fine.
    allow_callable: bool,
}

const CONSISTENT: Options = Options {
    consistent: true,
    disable_fix: false,
    allow_callable: false,
};

struct Checker<'c, 'a> {
    component: &'c ComponentModel<'a>,
    stores: Stores<'c, 'a>,
    creator_calls: FxHashSet<NodeId>,
    /// Svelte 5 treats `on*` attributes as event handlers.
    event_attributes: bool,
    reports: Vec<(Span, Option<Fix>)>,
}

impl<'a> Checker<'_, 'a> {
    fn operand_type(&self, types: &TypeResolver<'_, 'a>, operand: Operand<'_, 'a>) -> Type {
        match operand {
            Operand::Expression(expression) => types.expression(expression),
            Operand::Target(target) => {
                match (operand.identifier(), target.as_member_expression()) {
                    (Some(id), _) => types.identifier(id),
                    (_, Some(member)) => types.member(member),
                    _ => Type::Unknown,
                }
            }
        }
    }

    fn is_store(&self, operand: Operand<'_, 'a>, consistent: bool) -> bool {
        match &self.stores {
            Stores::Typed(types) => self.operand_type(types, operand).is_store(consistent),
            Stores::Variables(variables) => operand
                .identifier()
                .filter(|id| store_name(&id.name).is_none())
                .and_then(|id| self.component.resolve(id))
                .and_then(|symbol| variables.get(&symbol))
                .is_some_and(|is_const| !consistent || *is_const),
        }
    }

    fn is_callable(&self, operand: Operand<'_, 'a>) -> bool {
        match &self.stores {
            Stores::Typed(types) => self.operand_type(types, operand).is_callable(),
            Stores::Variables(_) => false,
        }
    }

    fn check(&mut self, expression: &Expression<'a>, options: Options) {
        self.verify(Operand::Expression(expression), options);
    }

    fn verify(&mut self, operand: Operand<'_, 'a>, options: Options) {
        if !self.is_store(operand, options.consistent)
            || options.allow_callable && self.is_callable(operand)
        {
            return;
        }
        let Some(span) = self.component.source_span(operand.span()) else {
            return;
        };
        let fix = operand
            .identifier()
            .filter(|id| !options.disable_fix && self.can_use_store_prefix(id))
            .map(|_| Fix {
                span: Span::empty(span.start),
                replacement: "$".to_string(),
            });
        self.reports.push((span, fix));
    }

    /// Svelte only allows `$store` for stores declared at the top level of the
    /// component, and not inside the module script.
    fn can_use_store_prefix(&self, id: &IdentifierReference<'_>) -> bool {
        self.component
            .resolve(id)
            .is_some_and(|symbol| self.component.is_top_level(symbol))
            && self.component.origin(id.span) != Some(Origin::ModuleScript)
    }

    fn template_expression(&mut self, slot: Slot<'a>, expression: &Expression<'a>) {
        match slot {
            Slot::Text | Slot::Each(_) => self.check(expression, Options::default()),
            Slot::Await => self.check(expression, CONSISTENT),
            Slot::DirectiveName => {
                // `use:object.name` is not checked.
                if matches!(expression, Expression::Identifier(_)) {
                    self.check(
                        expression,
                        Options {
                            allow_callable: true,
                            ..Options::default()
                        },
                    );
                }
            }
            Slot::Attribute { element, index } => self.attribute(element, index, expression),
            Slot::Other => {}
        }
    }

    fn attribute(&mut self, element: &'a Element<'a>, index: usize, expression: &Expression<'a>) {
        let meta = &element.attribute_meta[index];
        match &element.attributes[index] {
            Attribute::Spread { .. } => self.check(expression, Options::default()),
            Attribute::NormalAttribute { name, value, .. } => {
                let is_this = name == "this"
                    && matches!(
                        element.kind(),
                        ElementKind::SvelteSpecial(
                            SvelteSpecial::Component | SvelteSpecial::Element
                        )
                    );
                let is_template = matches!(value, AttributeValue::Concat(_));
                let is_plain_prop =
                    !is_this && !is_template && !name.starts_with("--") && accepts_store(element);
                if name == "@attach" || is_plain_prop {
                    return;
                }
                self.check(
                    expression,
                    Options {
                        // `{store}` can't become `{$store}`: that renames the attribute.
                        disable_fix: meta.expression_span == Some(meta.name_span),
                        allow_callable: self.event_attributes
                            && !is_template
                            && name.starts_with("on"),
                        ..Options::default()
                    },
                );
            }
            Attribute::Directive {
                kind, name, value, ..
            } => {
                let is_shorthand = matches!(value, AttributeValue::True);
                let options = Options {
                    disable_fix: is_shorthand,
                    ..Options::default()
                };
                match kind {
                    DirectiveKind::Binding => {
                        if name != "this" && accepts_store(element) {
                            return;
                        }
                        // `bind:value={get, set}`
                        if let Expression::SequenceExpression(functions) = expression {
                            for function in &functions.expressions {
                                self.check(function, options);
                            }
                        } else {
                            self.check(expression, options);
                        }
                    }
                    DirectiveKind::Class => self.check(
                        expression,
                        Options {
                            consistent: true,
                            ..options
                        },
                    ),
                    DirectiveKind::StyleDirective => self.check(expression, options),
                    DirectiveKind::EventHandler => self.check(
                        expression,
                        Options {
                            allow_callable: true,
                            ..options
                        },
                    ),
                    _ => {}
                }
            }
        }
    }

    fn node(&mut self, kind: AstKind<'a>) {
        let any = Options::default();
        match kind {
            AstKind::IfStatement(statement) => self.check(&statement.test, CONSISTENT),
            AstKind::WhileStatement(statement) => self.check(&statement.test, CONSISTENT),
            AstKind::DoWhileStatement(statement) => self.check(&statement.test, CONSISTENT),
            AstKind::ConditionalExpression(conditional) => {
                self.check(&conditional.test, CONSISTENT);
            }
            AstKind::ForStatement(statement) => {
                if let Some(test) = &statement.test {
                    self.check(test, CONSISTENT);
                }
            }
            AstKind::ForInStatement(statement) => self.check(&statement.right, any),
            AstKind::ForOfStatement(statement) => self.check(&statement.right, any),
            AstKind::SwitchStatement(statement) => self.check(&statement.discriminant, any),
            AstKind::CallExpression(call) => self.check(
                &call.callee,
                Options {
                    allow_callable: true,
                    ..any
                },
            ),
            AstKind::NewExpression(new) => self.check(&new.callee, any),
            AstKind::TaggedTemplateExpression(template) => self.check(
                &template.tag,
                Options {
                    allow_callable: true,
                    ..any
                },
            ),
            AstKind::UnaryExpression(unary) => self.check(
                &unary.argument,
                Options {
                    consistent: matches!(
                        unary.operator,
                        UnaryOperator::LogicalNot | UnaryOperator::Typeof
                    ),
                    ..any
                },
            ),
            AstKind::UpdateExpression(update) => {
                self.verify(Operand::Target(&update.argument), any);
            }
            AstKind::SpreadElement(spread) => self.check(&spread.argument, any),
            AstKind::AssignmentExpression(assignment) => self.assignment(assignment),
            AstKind::BinaryExpression(binary) => {
                let options = Options {
                    consistent: binary.operator.is_equality(),
                    ..any
                };
                self.check(&binary.left, options);
                self.check(&binary.right, options);
            }
            AstKind::PrivateInExpression(expression) => self.check(&expression.right, any),
            AstKind::LogicalExpression(logical) => self.logical(logical),
            AstKind::TemplateLiteral(template) => {
                for expression in &template.expressions {
                    self.check(expression, any);
                }
            }
            AstKind::ObjectProperty(property) if property.key.is_computed() => {
                self.computed_key(&property.key);
            }
            AstKind::ObjectMethodProperty(method) if method.key.is_computed() => {
                self.computed_key(&method.key);
            }
            AstKind::BindingProperty(property) if property.key.is_computed() => {
                self.computed_key(&property.key);
            }
            AstKind::AssignmentTargetPropertyProperty(property) if property.name.is_computed() => {
                self.computed_key(&property.name);
            }
            AstKind::PropertyDefinition(property) if property.key.is_computed() => {
                self.computed_key(&property.key);
            }
            AstKind::MethodDefinition(method) if method.key.is_computed() => {
                self.computed_key(&method.key);
            }
            AstKind::ImportExpression(import) => self.check(&import.source, any),
            AstKind::AwaitExpression(expression) => self.check(&expression.argument, CONSISTENT),
            _ => {}
        }
    }

    fn computed_key(&mut self, key: &PropertyKey<'a>) {
        if let Some(key) = key.as_expression() {
            self.check(key, Options::default());
        }
    }

    fn assignment(&mut self, assignment: &AssignmentExpression<'a>) {
        let left = assignment.left.as_simple_assignment_target();
        if assignment.operator == AssignmentOperator::Assign {
            return;
        }
        if !assignment.operator.is_logical() {
            if let Some(left) = left {
                self.verify(Operand::Target(left), Options::default());
            }
            self.check(&assignment.right, Options::default());
            return;
        }
        let Some(left) = left else {
            return;
        };
        let is_typed = matches!(self.stores, Stores::Typed(_));
        if assignment.operator == AssignmentOperator::LogicalNullish
            && matches!(&assignment.left, AssignmentTarget::AssignmentTargetIdentifier(id)
                if self.may_be_missing_variable(id))
            && self.is_existence_check(Operand::Target(left), &assignment.right)
        {
            return;
        }
        // Not fixed, since `$store ||= value` sets the store's value instead.
        self.verify(
            Operand::Target(left),
            Options {
                disable_fix: true,
                // Without types "consistent" means `const`, which can't be assigned.
                consistent: is_typed,
                ..Options::default()
            },
        );
        // Assigning a store to a store is fine.
        if !self.is_store(Operand::Target(left), false) {
            self.check(&assignment.right, Options::default());
        }
    }

    fn logical(&mut self, logical: &LogicalExpression<'a>) {
        if logical.operator == LogicalOperator::Coalesce
            && self.may_be_missing(&logical.left)
            && self.is_existence_check(Operand::Expression(&logical.left), &logical.right)
        {
            return;
        }
        self.check(&logical.left, CONSISTENT);
    }

    /// Whether `left ?? right` checks that the store itself exists, e.g.
    /// `getContext('key') ?? readable(0)`. Only for a `left` that may be missing.
    fn is_existence_check(&self, left: Operand<'_, 'a>, right: &Expression<'a>) -> bool {
        matches!(self.stores, Stores::Typed(_))
            && self.is_store(left, false)
            && self.is_store(Operand::Expression(right), false)
    }

    /// Whether the value comes from a call that may not return a store, such as
    /// `getContext()`. `writable()`, `readable()` and `derived()` always do.
    fn may_be_missing(&self, expression: &Expression<'_>) -> bool {
        match last_nullish_operand(expression) {
            Expression::Identifier(id) => self.may_be_missing_variable(id),
            expression => self.is_other_call(expression),
        }
    }

    fn may_be_missing_variable(&self, id: &IdentifierReference<'_>) -> bool {
        let Some(symbol) = self.component.resolve(id) else {
            return false;
        };
        let scoping = self.component.semantic().scoping();
        let initializer = match self.component.kind(scoping.symbol_declaration(symbol)) {
            AstKind::VariableDeclarator(declarator) if declarator.id.is_binding_identifier() => {
                declarator.init.as_ref()
            }
            AstKind::FormalParameter(param) if param.pattern.is_binding_identifier() => {
                param.initializer.as_deref()
            }
            _ => None,
        };
        initializer.is_some_and(|initializer| self.is_other_call(initializer))
    }

    fn is_other_call(&self, expression: &Expression<'_>) -> bool {
        let mut expression = last_nullish_operand(expression);
        if let Expression::AwaitExpression(inner) = expression {
            expression = inner.argument.get_inner_expression();
        }
        let call = match expression {
            Expression::CallExpression(call) => call,
            Expression::ChainExpression(chain) => match &chain.expression {
                ChainElement::CallExpression(call) => call,
                _ => return false,
            },
            _ => return false,
        };
        !self.creator_calls.contains(&call.node_id.get())
    }
}

/// The last operand of a `??` chain, without type expressions like `as` and `!`.
fn last_nullish_operand<'e, 'a>(expression: &'e Expression<'a>) -> &'e Expression<'a> {
    let mut expression = expression.get_inner_expression();
    while let Expression::LogicalExpression(logical) = expression {
        if logical.operator != LogicalOperator::Coalesce {
            break;
        }
        expression = logical.right.get_inner_expression();
    }
    expression
}

/// Component props take store instances. HTML attributes don't.
fn accepts_store(element: &Element<'_>) -> bool {
    !matches!(
        element.kind(),
        ElementKind::Html | ElementKind::SvelteSpecial(SvelteSpecial::Element)
    )
}
