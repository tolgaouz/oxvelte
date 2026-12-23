//! Follow imported values through aliases, members and destructuring, like
//! `ReferenceTracker` from `@eslint-community/eslint-utils`.

use super::static_value::static_value;
use oxc::ast::ast::{
    AssignmentTarget, AssignmentTargetMaybeDefault, AssignmentTargetProperty, BindingPattern,
    Expression, IdentifierReference, ImportDeclarationSpecifier, PropertyKey, Statement,
};
use oxc::ast::AstKind;
use oxc::semantic::{NodeId, Semantic, SymbolId};
use oxc::span::{GetSpan, Span};

/// What to look for on a value.
#[derive(Clone, Copy)]
pub(super) enum Trace {
    /// Any use of the value.
    Read,
    /// Calls of the value.
    Call,
    /// `new` expressions of the value.
    Construct,
    /// Members of the value, by name.
    Members(fn(&str) -> Option<Trace>),
}

/// A match: an identifier, member expression, call or destructured property.
pub(super) struct Tracked {
    pub(super) node: NodeId,
    /// The original name, even when the value was renamed.
    pub(super) name: String,
}

/// Find uses of what `modules` export. `exports` says what to look for by export name.
pub(super) fn track_imports(
    semantic: &Semantic<'_>,
    modules: &[&str],
    exports: fn(&str) -> Option<Trace>,
) -> Vec<Tracked> {
    let mut tracker = Tracker::new(semantic);
    for statement in &semantic.nodes().program().body {
        let Statement::ImportDeclaration(import) = statement else {
            continue;
        };
        if !import
            .source
            .value
            .as_str()
            .is_some_and(|module| modules.contains(&module))
        {
            continue;
        }
        for specifier in import.specifiers.iter().flatten() {
            match specifier {
                ImportDeclarationSpecifier::ImportSpecifier(specifier) => {
                    let name = specifier.imported.name();
                    let Some(trace) = exports(&name) else {
                        continue;
                    };
                    let symbol = specifier.local.symbol_id();
                    if matches!(trace, Trace::Read) {
                        for reference in semantic.scoping().get_resolved_references(symbol) {
                            tracker.report(reference.node_id(), &name);
                        }
                    }
                    tracker.follow_symbol(symbol, &name, trace);
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(specifier) => {
                    tracker.follow_symbol(specifier.local.symbol_id(), "", Trace::Members(exports));
                }
                ImportDeclarationSpecifier::ImportDefaultSpecifier(_) => {}
            }
        }
    }
    tracker.found
}

/// Find uses of global variables, directly or as members of `window` and the like.
/// Globals the code assigns to are left out.
pub(super) fn track_globals(
    semantic: &Semantic<'_>,
    globals: fn(&str) -> Option<Trace>,
) -> Vec<Tracked> {
    let scoping = semantic.scoping();
    let mut tracker = Tracker::new(semantic);
    for (name, references) in scoping.root_unresolved_references() {
        let trace = match name.as_str() {
            "global" | "globalThis" | "self" | "window" => Trace::Members(globals),
            name => match globals(name) {
                Some(trace) => trace,
                None => continue,
            },
        };
        let references = references.iter().map(|id| scoping.get_reference(*id));
        if references.clone().any(|reference| reference.is_write()) {
            continue;
        }
        for reference in references {
            if matches!(trace, Trace::Read) {
                tracker.report(reference.node_id(), name);
            }
            tracker.follow_expression(reference.node_id(), name, trace);
        }
    }
    tracker.found
}

/// Find uses of the members of the expression `node`.
pub(super) fn track_members(
    semantic: &Semantic<'_>,
    node: NodeId,
    members: fn(&str) -> Option<Trace>,
) -> Vec<Tracked> {
    let mut tracker = Tracker::new(semantic);
    tracker.follow_expression(node, "", Trace::Members(members));
    tracker.found
}

struct Tracker<'s, 'a> {
    semantic: &'s Semantic<'a>,
    /// Variables being followed right now, to stop at cycles.
    active: Vec<SymbolId>,
    found: Vec<Tracked>,
}

impl<'s, 'a> Tracker<'s, 'a> {
    fn new(semantic: &'s Semantic<'a>) -> Self {
        Self {
            semantic,
            active: Vec::new(),
            found: Vec::new(),
        }
    }

    fn report(&mut self, node: NodeId, name: &str) {
        self.found.push(Tracked {
            node,
            name: name.to_string(),
        });
    }

    fn follow_symbol(&mut self, symbol: SymbolId, name: &str, trace: Trace) {
        if self.active.contains(&symbol) {
            return;
        }
        self.active.push(symbol);
        for reference in self.semantic.scoping().get_resolved_references(symbol) {
            if reference.is_read() {
                self.follow_expression(reference.node_id(), name, trace);
            }
        }
        self.active.pop();
    }

    fn follow_member(&mut self, node: NodeId, key: &str, trace: Trace) {
        let Some(trace) = member_trace(trace, key) else {
            return;
        };
        if matches!(trace, Trace::Read) {
            self.report(node, key);
        }
        self.follow_expression(node, key, trace);
    }

    fn follow_expression(&mut self, node: NodeId, name: &str, trace: Trace) {
        let nodes = self.semantic.nodes();
        let node = skip_pass_through(self.semantic, node);
        let span = nodes.kind(node).span();
        let parent = nodes.parent_id(node);
        match nodes.kind(parent) {
            AstKind::StaticMemberExpression(member) if member.object.span() == span => {
                self.follow_member(parent, member.property.name.as_str(), trace);
            }
            AstKind::ComputedMemberExpression(member) if member.object.span() == span => {
                if let Some(key) = static_value(&member.expression, None) {
                    self.follow_member(parent, &key.to_js_string(), trace);
                }
            }
            AstKind::CallExpression(call)
                if call.callee.span() == span && matches!(trace, Trace::Call) =>
            {
                self.report(parent, name);
            }
            AstKind::NewExpression(new)
                if new.callee.span() == span && matches!(trace, Trace::Construct) =>
            {
                self.report(parent, name);
            }
            AstKind::AssignmentExpression(assignment) if assignment.right.span() == span => {
                self.follow_target(&assignment.left, name, trace);
                self.follow_expression(parent, name, trace);
            }
            AstKind::AssignmentTargetWithDefault(target) if target.init.span() == span => {
                self.follow_target(&target.binding, name, trace);
            }
            AstKind::AssignmentPattern(pattern) if pattern.right.span() == span => {
                self.follow_pattern(&pattern.left, name, trace);
            }
            AstKind::FormalParameter(parameter) if is_at(&parameter.initializer, span) => {
                self.follow_pattern(&parameter.pattern, name, trace);
            }
            AstKind::VariableDeclarator(declarator)
                if declarator
                    .init
                    .as_ref()
                    .is_some_and(|init| init.span() == span) =>
            {
                self.follow_pattern(&declarator.id, name, trace);
            }
            _ => {}
        }
    }

    fn follow_pattern(&mut self, pattern: &BindingPattern<'_>, name: &str, trace: Trace) {
        match pattern {
            BindingPattern::BindingIdentifier(identifier) => {
                self.follow_symbol(identifier.symbol_id(), name, trace);
            }
            BindingPattern::ObjectPattern(object) => {
                for property in &object.properties {
                    let Some(key) = property_name(&property.key, None) else {
                        continue;
                    };
                    let Some(trace) = member_trace(trace, &key) else {
                        continue;
                    };
                    if matches!(trace, Trace::Read) {
                        self.report(property.node_id.get(), &key);
                    }
                    self.follow_pattern(&property.value, &key, trace);
                }
            }
            BindingPattern::AssignmentPattern(assignment) => {
                self.follow_pattern(&assignment.left, name, trace);
            }
            BindingPattern::ArrayPattern(_) => {}
        }
    }

    /// Like [`Self::follow_pattern`], for `({ key: target } = value)`.
    fn follow_target(&mut self, target: &AssignmentTarget<'_>, name: &str, trace: Trace) {
        match target {
            AssignmentTarget::AssignmentTargetIdentifier(identifier) => {
                self.follow_assigned(identifier, name, trace);
            }
            AssignmentTarget::ObjectAssignmentTarget(object) => {
                for property in &object.properties {
                    self.follow_target_property(property, trace);
                }
            }
            _ => {}
        }
    }

    fn follow_target_property(&mut self, property: &AssignmentTargetProperty<'_>, trace: Trace) {
        let (node, key) = match property {
            AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(property) => (
                property.node_id.get(),
                Some(property.binding.name.to_string()),
            ),
            AssignmentTargetProperty::AssignmentTargetPropertyProperty(property) => {
                (property.node_id.get(), property_name(&property.name, None))
            }
        };
        let Some(key) = key else {
            return;
        };
        let Some(trace) = member_trace(trace, &key) else {
            return;
        };
        if matches!(trace, Trace::Read) {
            self.report(node, &key);
        }
        match property {
            AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(property) => {
                self.follow_assigned(&property.binding, &key, trace);
            }
            AssignmentTargetProperty::AssignmentTargetPropertyProperty(property) => {
                let target = match &property.binding {
                    AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(target) => {
                        Some(&target.binding)
                    }
                    target => target.as_assignment_target(),
                };
                if let Some(target) = target {
                    self.follow_target(target, &key, trace);
                }
            }
        }
    }

    fn follow_assigned(&mut self, target: &IdentifierReference<'_>, name: &str, trace: Trace) {
        let reference = self.semantic.scoping().get_reference(target.reference_id());
        if let Some(symbol) = reference.symbol_id() {
            self.follow_symbol(symbol, name, trace);
        }
    }
}

fn is_at(expression: &Option<oxc::allocator::Box<'_, Expression<'_>>>, span: Span) -> bool {
    expression
        .as_ref()
        .is_some_and(|expression| expression.span() == span)
}

fn member_trace(trace: Trace, key: &str) -> Option<Trace> {
    match trace {
        Trace::Members(members) => members(key),
        Trace::Read | Trace::Call | Trace::Construct => None,
    }
}

/// Climb over parents that evaluate to `node` itself, like `(a, node)` or `node as T`.
fn skip_pass_through(semantic: &Semantic<'_>, mut node: NodeId) -> NodeId {
    let nodes = semantic.nodes();
    loop {
        let span = nodes.kind(node).span();
        let parent = nodes.parent_id(node);
        let passes_through = match nodes.kind(parent) {
            AstKind::ConditionalExpression(conditional) => conditional.test.span() != span,
            AstKind::SequenceExpression(sequence) => sequence
                .expressions
                .last()
                .is_some_and(|last| last.span() == span),
            AstKind::LogicalExpression(_)
            | AstKind::ChainExpression(_)
            | AstKind::TSAsExpression(_)
            | AstKind::TSSatisfiesExpression(_)
            | AstKind::TSTypeAssertion(_)
            | AstKind::TSNonNullExpression(_)
            | AstKind::TSInstantiationExpression(_) => true,
            _ => false,
        };
        if !passes_through {
            return node;
        }
        node = parent;
    }
}

/// The name of an object property. Computed keys resolve through `semantic`.
pub(super) fn property_name(
    key: &PropertyKey<'_>,
    semantic: Option<&Semantic<'_>>,
) -> Option<String> {
    if key.is_computed() {
        return Some(static_value(key.as_expression()?, semantic)?.to_js_string());
    }
    key.static_name().map(|name| name.display().to_string())
}
