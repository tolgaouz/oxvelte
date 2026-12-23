//! `svelte/prefer-const` — require `const` for variables that are never reassigned.
//! 🔧 Fixable
//!
//! A port of ESLint core's `prefer-const`. On top of it, a declaration initialized
//! by one of the `excludedRunes` (`$props` and `$derived` by default) is skipped as
//! a whole, and writes in the template count as reassignments.

use crate::linter::component_program::ComponentProgram;
use crate::linter::{Fix, LintContext, Rule};
use oxc::ast::ast::{
    AssignmentExpression, AssignmentTarget, AssignmentTargetMaybeDefault, AssignmentTargetProperty,
    BindingPattern, Expression, IdentifierReference, ModuleExportName, VariableDeclaration,
    VariableDeclarationKind,
};
use oxc::ast::AstKind;
use oxc::semantic::{NodeId, Semantic, SymbolId};
use oxc::span::{GetSpan, Span};
use std::collections::{HashMap, HashSet};

pub struct PreferConst;

struct Options {
    excluded_runes: Vec<String>,
    /// `destructuring: "all"`: only report a pattern when every binding qualifies.
    destructuring_all: bool,
    ignore_read_before_assign: bool,
}

struct Finding {
    message: String,
    span: Span,
    fix: Option<Fix>,
}

impl Rule for PreferConst {
    fn name(&self) -> &'static str {
        "svelte/prefer-const"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        // Without the template there is no way to know what it assigns.
        let Some(program) = ctx
            .component_program()
            .filter(|program| program.has_template)
        else {
            return;
        };
        let options = Options::from_config(ctx.config.options.as_ref());
        let instance = ctx.ast.instance.as_ref().map(|script| script.content_span);
        let findings = Analysis {
            program: &program,
            semantic: &program.semantic,
            options: &options,
            instance,
            exported: collect_exported_symbols(&program.semantic),
        }
        .collect();
        for Finding { message, span, fix } in findings {
            match fix {
                Some(fix) => ctx.diagnostic_with_fix(message, span, fix),
                None => ctx.diagnostic(message, span),
            }
        }
    }
}

impl Options {
    fn from_config(options: Option<&serde_json::Value>) -> Self {
        let option = |key: &str| options?.as_array()?.first()?.get(key);
        Self {
            excluded_runes: option("excludedRunes")
                .and_then(|runes| runes.as_array())
                .map(|runes| {
                    runes
                        .iter()
                        .filter_map(|rune| rune.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_else(|| vec!["$props".into(), "$derived".into()]),
            destructuring_all: option("destructuring").and_then(|v| v.as_str()) == Some("all"),
            ignore_read_before_assign: option("ignoreReadBeforeAssign")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        }
    }

    fn is_excluded(&self, init: &Expression<'_>) -> bool {
        let Expression::CallExpression(call) = init else {
            return false;
        };
        let name = match &call.callee {
            Expression::Identifier(id) => &id.name,
            Expression::StaticMemberExpression(member) => match &member.object {
                Expression::Identifier(id) => &id.name,
                _ => return false,
            },
            _ => return false,
        };
        self.excluded_runes.iter().any(|rune| rune == name.as_str())
    }
}

struct Analysis<'s, 'a> {
    program: &'s ComponentProgram<'a>,
    semantic: &'s Semantic<'a>,
    options: &'s Options,
    /// Where the instance script is in the source.
    instance: Option<Span>,
    exported: HashSet<SymbolId>,
}

/// One `VariableDeclarator` or `AssignmentExpression`, with all variables it writes.
struct Group {
    host: Span,
    declaration: NodeId,
    is_declarator: bool,
    /// The identifiers to report, `None` for variables that can't be `const`.
    identifiers: Vec<Option<(String, Span)>>,
}

/// A variable declared by `let`.
struct Variable {
    symbol: SymbolId,
    name: String,
    span: Span,
    /// The declarator, when it assigns a value.
    initialized_by: Option<Span>,
}

impl Analysis<'_, '_> {
    fn collect(&self) -> Vec<Finding> {
        let nodes = self.semantic.nodes();
        let mut groups: Vec<Group> = Vec::new();
        for node in nodes.iter() {
            let AstKind::VariableDeclaration(declaration) = node.kind() else {
                continue;
            };
            if declaration.kind != VariableDeclarationKind::Let
                || self.is_skipped(declaration, nodes.parent_kind(node.id()))
            {
                continue;
            }
            let is_loop_head = is_for_in_or_of(nodes.parent_kind(node.id()));
            for declarator in &declaration.declarations {
                let initialized = is_loop_head || declarator.init.is_some();
                let mut variables = Vec::new();
                collect_bindings(
                    &declarator.id,
                    initialized.then_some(declarator.span),
                    &mut variables,
                );
                for variable in &variables {
                    self.add_to_groups(variable, node.id(), &mut groups);
                }
            }
        }

        let mut findings = Vec::new();
        let mut reported_per_declaration: HashMap<NodeId, usize> = HashMap::new();
        for group in &groups {
            self.report(group, &mut reported_per_declaration, &mut findings);
        }
        findings
    }

    fn is_skipped(&self, declaration: &VariableDeclaration<'_>, parent: AstKind<'_>) -> bool {
        match parent {
            AstKind::ForStatement(_) => return true,
            // `export let` in the instance script declares a prop, which the parent writes to.
            AstKind::ExportDeclaration(export) if self.is_in_instance(export.span) => {
                return true;
            }
            _ => {}
        }
        declaration
            .declarations
            .iter()
            .filter_map(|declarator| declarator.init.as_ref())
            .any(|init| self.options.is_excluded(init))
    }

    fn is_in_instance(&self, span: Span) -> bool {
        self.program
            .source_span(span)
            .zip(self.instance)
            .is_some_and(|(span, instance)| instance.contains_inclusive(span))
    }

    fn add_to_groups(&self, variable: &Variable, declaration: NodeId, groups: &mut Vec<Group>) {
        let identifier = self
            .identifier_to_report(variable)
            .map(|span| (variable.name.clone(), span));
        let assignments = self
            .semantic
            .scoping()
            .get_resolved_references(variable.symbol)
            .filter(|reference| reference.is_write())
            .filter_map(|reference| self.assignment_of(reference.node_id()))
            .map(|assignment| (assignment.span, false));
        let hosts = variable
            .initialized_by
            .map(|declarator| (declarator, true))
            .into_iter()
            .chain(assignments);
        for (host, is_declarator) in hosts {
            match groups.iter_mut().find(|group| group.host == host) {
                Some(group) => group.identifiers.push(identifier.clone()),
                None => groups.push(Group {
                    host,
                    declaration,
                    is_declarator,
                    identifiers: vec![identifier.clone()],
                }),
            }
        }
    }

    /// The identifier to report when `variable` should be `const`: its only
    /// assignment, or its declaration if it is read before that assignment.
    fn identifier_to_report(&self, variable: &Variable) -> Option<Span> {
        let scoping = self.semantic.scoping();
        let nodes = self.semantic.nodes();
        let scope = scoping.symbol_scope_id(variable.symbol);
        if self.exported.contains(&variable.symbol) {
            return None;
        }

        let mut references: Vec<_> = scoping
            .get_resolved_references(variable.symbol)
            .filter(|reference| !reference.is_type())
            .map(|reference| {
                let node = reference.node_id();
                (nodes.kind(node).span(), node, reference.is_write())
            })
            .collect();
        references.sort_by_key(|(span, ..)| span.start);

        let mut writes = references.iter().filter(|(.., is_write)| *is_write);
        if variable.initialized_by.is_some() {
            return writes.next().is_none().then_some(variable.span);
        }
        let &(writer_span, writer, _) = writes.next()?;
        if writes.next().is_some() {
            return None;
        }

        let assignment = self.assignment_of(writer)?;
        let writable = nodes.get_node(writer).scope_id() == scope
            && self.can_become_declaration(assignment)
            && !self.assigns_other_targets(assignment, variable);
        if !writable {
            return None;
        }
        let is_read_before = references
            .iter()
            .any(|(span, _, is_write)| !is_write && span.start < writer_span.start);
        match (is_read_before, self.options.ignore_read_before_assign) {
            (true, true) => None,
            (true, false) => Some(variable.span),
            (false, _) => Some(writer_span),
        }
    }

    /// The assignment that writes to `reference`, directly or through a pattern.
    fn assignment_of(&self, reference: NodeId) -> Option<&AssignmentExpression<'_>> {
        let nodes = self.semantic.nodes();
        nodes
            .ancestor_kinds(reference)
            .find(|kind| {
                !matches!(
                    kind,
                    AstKind::ObjectAssignmentTarget(_)
                        | AstKind::ArrayAssignmentTarget(_)
                        | AstKind::AssignmentTargetWithDefault(_)
                        | AstKind::AssignmentTargetPropertyIdentifier(_)
                        | AstKind::AssignmentTargetPropertyProperty(_)
                        | AstKind::AssignmentTargetRest(_)
                )
            })
            .and_then(|kind| match kind {
                AstKind::AssignmentExpression(assignment) => Some(assignment),
                _ => None,
            })
    }

    /// `x = 1;` can become `const x = 1;`, but `if (a) x = 1;` or `f(x = 1)` can't.
    fn can_become_declaration(&self, assignment: &AssignmentExpression<'_>) -> bool {
        let nodes = self.semantic.nodes();
        let mut ancestors = nodes.ancestor_kinds(assignment.node_id.get());
        match ancestors.next() {
            // A template expression like `{x = 1}` isn't a statement.
            Some(AstKind::ExpressionStatement(statement))
                if !self.program.is_generated(statement.span.start) => {}
            _ => return false,
        }
        match ancestors.next() {
            Some(
                AstKind::FunctionBody(_)
                | AstKind::Program(_)
                | AstKind::BlockStatement(_)
                | AstKind::StaticBlock(_)
                | AstKind::SwitchCase(_),
            ) => true,
            _ => false,
        }
    }

    /// Whether a destructuring assignment also writes to a member expression, a
    /// parameter or a variable of another scope. Those can't be redeclared.
    fn assigns_other_targets(
        &self,
        assignment: &AssignmentExpression<'_>,
        variable: &Variable,
    ) -> bool {
        let scoping = self.semantic.scoping();
        let scope = scoping.symbol_scope_id(variable.symbol);
        let is_outer = |id: &IdentifierReference<'_>| {
            scoping
                .get_reference(id.reference_id())
                .symbol_id()
                .is_some_and(|symbol| {
                    scoping.symbol_scope_id(symbol) != scope || self.is_parameter(symbol)
                })
        };
        let assigns_outer = match &assignment.left {
            AssignmentTarget::ObjectAssignmentTarget(object) => {
                object.properties.iter().any(|property| match property {
                    AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(property) => {
                        property.init.is_none() && is_outer(&property.binding)
                    }
                    AssignmentTargetProperty::AssignmentTargetPropertyProperty(property) => {
                        matches!(
                            &property.binding,
                            AssignmentTargetMaybeDefault::AssignmentTargetIdentifier(id)
                                if is_outer(id)
                        )
                    }
                })
            }
            AssignmentTarget::ArrayAssignmentTarget(array) => array
                .elements
                .iter()
                .filter_map(|e| e.as_assignment_target_maybe_default())
                .any(|element| {
                    matches!(
                        element,
                        AssignmentTargetMaybeDefault::AssignmentTargetIdentifier(id)
                            if is_outer(id)
                    )
                }),
            _ => return false,
        };
        assigns_outer || has_member_target(&assignment.left)
    }

    fn is_parameter(&self, symbol: SymbolId) -> bool {
        let nodes = self.semantic.nodes();
        let declaration = self.semantic.scoping().symbol_declaration(symbol);
        std::iter::once(nodes.kind(declaration))
            .chain(nodes.ancestor_kinds(declaration))
            .take_while(|kind| {
                !matches!(
                    kind,
                    AstKind::Function(_)
                        | AstKind::ArrowFunctionExpression(_)
                        | AstKind::VariableDeclarator(_)
                )
            })
            .any(|kind| matches!(kind, AstKind::FormalParameter(_)))
    }

    fn report(
        &self,
        group: &Group,
        reported_per_declaration: &mut HashMap<NodeId, usize>,
        findings: &mut Vec<Finding>,
    ) {
        let reported = group.identifiers.iter().flatten().count();
        let all_reported = reported == group.identifiers.len();
        if self.options.destructuring_all && !all_reported {
            return;
        }
        let nodes = self.semantic.nodes();
        let AstKind::VariableDeclaration(declaration) = nodes.kind(group.declaration) else {
            return;
        };

        // `let` can only be replaced once every variable it declares qualifies.
        let mut can_fix = group.is_declarator
            && all_reported
            && (is_for_in_or_of(nodes.parent_kind(group.declaration))
                || declaration.declarations.iter().all(|d| d.init.is_some()));
        if declaration.declarations.len() > 1 {
            let total = reported_per_declaration
                .entry(group.declaration)
                .or_default();
            *total += reported;
            let declared: usize = declaration
                .declarations
                .iter()
                .map(|declarator| {
                    let mut variables = Vec::new();
                    collect_bindings(&declarator.id, None, &mut variables);
                    variables.len()
                })
                .sum();
            can_fix &= *total == declared;
        }

        for (name, span) in group.identifiers.iter().flatten() {
            let (Some(span), Some(declaration)) = (
                self.program.source_span(*span),
                self.program.source_span(declaration.span),
            ) else {
                continue;
            };
            let start = declaration.start;
            findings.push(Finding {
                message: format!("'{name}' is never reassigned. Use 'const' instead."),
                span,
                fix: can_fix.then(|| Fix {
                    span: Span::new(start, start + "let".len() as u32),
                    replacement: "const".into(),
                }),
            });
        }
    }
}

fn is_for_in_or_of(kind: AstKind<'_>) -> bool {
    matches!(
        kind,
        AstKind::ForInStatement(_) | AstKind::ForOfStatement(_)
    )
}

fn has_member_target(target: &AssignmentTarget<'_>) -> bool {
    let is_member = |target: &AssignmentTargetMaybeDefault<'_>| match target {
        AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(with_default) => {
            has_member_target(&with_default.binding)
        }
        target => target.as_assignment_target().is_some_and(has_member_target),
    };
    match target {
        AssignmentTarget::ObjectAssignmentTarget(object) => {
            object.properties.iter().any(|property| {
                matches!(
                    property,
                    AssignmentTargetProperty::AssignmentTargetPropertyProperty(property)
                        if is_member(&property.binding)
                )
            }) || object
                .rest
                .as_ref()
                .is_some_and(|rest| has_member_target(&rest.target))
        }
        AssignmentTarget::ArrayAssignmentTarget(array) => {
            array
                .elements
                .iter()
                .filter_map(|e| e.as_assignment_target_maybe_default())
                .any(is_member)
                || array
                    .rest
                    .as_ref()
                    .is_some_and(|rest| has_member_target(&rest.target))
        }
        target => target.is_member_expression(),
    }
}

fn collect_bindings(
    pattern: &BindingPattern<'_>,
    initialized_by: Option<Span>,
    variables: &mut Vec<Variable>,
) {
    match pattern {
        BindingPattern::BindingIdentifier(id) => {
            if let Some(symbol) = id.symbol_id.get() {
                variables.push(Variable {
                    symbol,
                    name: id.name.to_string(),
                    span: id.span,
                    initialized_by,
                });
            }
        }
        BindingPattern::ObjectPattern(object) => {
            for property in &object.properties {
                collect_bindings(&property.value, initialized_by, variables);
            }
            if let Some(rest) = &object.rest {
                collect_bindings(&rest.argument, initialized_by, variables);
            }
        }
        BindingPattern::ArrayPattern(array) => {
            for element in array.elements.iter().filter_map(|e| e.as_binding_pattern()) {
                collect_bindings(element, initialized_by, variables);
            }
            if let Some(rest) = &array.rest {
                collect_bindings(&rest.argument, initialized_by, variables);
            }
        }
        BindingPattern::AssignmentPattern(assignment) => {
            collect_bindings(&assignment.left, initialized_by, variables);
        }
    }
}

/// Symbols in `export { a, b }`.
fn collect_exported_symbols(semantic: &Semantic<'_>) -> HashSet<SymbolId> {
    let mut exported = HashSet::new();
    for node in semantic.nodes().iter() {
        let AstKind::ExportNamedDeclaration(export) = node.kind() else {
            continue;
        };
        for specifier in &export.specifiers {
            if let ModuleExportName::IdentifierReference(local) = &specifier.local {
                exported.extend(
                    semantic
                        .scoping()
                        .get_reference(local.reference_id())
                        .symbol_id(),
                );
            }
        }
    }
    exported
}
