//! `svelte/no-immutable-reactive-statements` — disallow reactive statements that
//! don't reference reactive values.
//! ⭐ Recommended

use super::component_model::{store_name, ComponentModel, Slot};
use super::declaration_kind;
use crate::linter::{LintContext, Rule};
use oxc::ast::ast::{Expression, Statement, VariableDeclarationKind};
use oxc::ast::AstKind;
use oxc::semantic::{NodeId, SymbolId};
use oxc::span::{GetSpan, Span};
use oxc::syntax::operator::{AssignmentOperator, UnaryOperator};
use rustc_hash::{FxHashMap, FxHashSet};

pub struct NoImmutableReactiveStatements;

impl Rule for NoImmutableReactiveStatements {
    fn name(&self) -> &'static str {
        "svelte/no-immutable-reactive-statements"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        if ctx.is_runes {
            return;
        }
        let Some(component) = ctx.component_model() else {
            return;
        };
        let mut mutability = Mutability {
            component: &component,
            cache: FxHashMap::default(),
        };
        for statement in component.reactive_statements() {
            if mutability.reads_mutable(statement.span) {
                continue;
            }
            let span = match &statement.body {
                Statement::ExpressionStatement(body) => match &body.expression {
                    Expression::AssignmentExpression(assignment)
                        if assignment.operator == AssignmentOperator::Assign =>
                    {
                        assignment.right.span()
                    }
                    _ => body.span,
                },
                body => body.span(),
            };
            if let Some(span) = component.source_span(span) {
                ctx.diagnostic("This statement is not reactive because all variables referenced in the reactive statement are immutable.", span);
            }
        }
    }
}

struct Mutability<'c, 'a> {
    component: &'c ComponentModel<'a>,
    cache: FxHashMap<SymbolId, bool>,
}

impl Mutability<'_, '_> {
    /// Whether the code in `range` reads anything that can change, or that we
    /// don't know about.
    fn reads_mutable(&mut self, range: Span) -> bool {
        let scoping = self.component.semantic().scoping();
        self.component.semantic().nodes().iter().any(|node| {
            let AstKind::IdentifierReference(id) = node.kind() else {
                return false;
            };
            if !range.contains_inclusive(id.span) {
                return false;
            }
            if store_name(&id.name).is_some()
                || matches!(id.name.as_str(), "$$props" | "$$restProps" | "$$slots")
            {
                return true;
            }
            let reference = scoping.get_reference(id.reference_id());
            if reference.flags().is_write_only() {
                return false;
            }
            match reference.symbol_id() {
                Some(symbol) => self.component.is_top_level(symbol) && self.is_mutable(symbol),
                None => !is_known_global(&id.name),
            }
        })
    }

    fn is_mutable(&mut self, symbol: SymbolId) -> bool {
        if let Some(cached) = self.cache.get(&symbol) {
            return *cached;
        }
        let is_mutable = self.component.is_reactive_variable(symbol)
            || self
                .component
                .semantic()
                .scoping()
                .symbol_declarations(symbol)
                .any(|declaration| self.is_mutable_declaration(symbol, declaration));
        self.cache.insert(symbol, is_mutable);
        is_mutable
    }

    fn is_mutable_declaration(&self, symbol: SymbolId, declaration: NodeId) -> bool {
        // Imports, functions and classes are immutable.
        let AstKind::VariableDeclarator(declarator) = self.component.kind(declaration) else {
            return false;
        };
        if declaration_kind(self.component.semantic(), declarator)
            == Some(VariableDeclarationKind::Const)
        {
            if declarator
                .init
                .as_ref()
                .is_some_and(|init| init.is_literal() || init.is_function())
            {
                return false;
            }
        } else {
            let list = self.component.parent_id(declaration);
            if matches!(
                self.component.parent_kind(list),
                AstKind::ExportDeclaration(_)
            ) {
                // Props
                return true;
            }
        }
        self.has_write(symbol, &mut FxHashSet::default())
    }

    /// Whether the variable or one of its members is written somewhere.
    /// `visited` stops cycles through `{#each}` variables.
    fn has_write(&self, symbol: SymbolId, visited: &mut FxHashSet<SymbolId>) -> bool {
        visited.insert(symbol)
            && self.component.references(symbol).any(|reference| {
                // Writing `$store` changes the store's value, not the variable.
                reference.is_write() && reference.symbol_id().is_some()
                    || self.is_written(reference.node_id(), visited)
            })
    }

    fn is_written(&self, node: NodeId, visited: &mut FxHashSet<SymbolId>) -> bool {
        let span = self.component.kind(node).span();
        let parent = self.component.parent_id(node);
        match self.component.kind(parent) {
            AstKind::AssignmentExpression(assignment) => assignment.left.span() == span,
            AstKind::UpdateExpression(_) => true,
            AstKind::UnaryExpression(unary) => unary.operator == UnaryOperator::Delete,
            kind @ (AstKind::StaticMemberExpression(_) | AstKind::ComputedMemberExpression(_)) => {
                kind.as_member_expression_kind()
                    .is_some_and(|member| member.object().span() == span)
                    && self.is_written(parent, visited)
            }
            _ => match self.component.slot(node) {
                Some(Slot::Each(block)) => self
                    .component
                    .symbols_declared_in(block.context_span)
                    .any(|symbol| self.has_write(symbol, visited)),
                Some(_) => self.component.is_bind_target(node),
                None => false,
            },
        }
    }
}

/// Names of well-known browser / JS globals. ESLint's scope-manager
/// resolves these to implicit-global Variables (so vendor's
/// `reference.resolved == null` check is false for them); oxc doesn't
/// synthesize implicit globals, so we recognise them by name.
fn is_known_global(name: &str) -> bool {
    const GLOBALS: &[&str] = &[
        // Standard JS globals.
        "globalThis",
        "undefined",
        "Infinity",
        "NaN",
        "Object",
        "Array",
        "Map",
        "Set",
        "WeakMap",
        "WeakSet",
        "Promise",
        "Date",
        "Math",
        "JSON",
        "Number",
        "String",
        "Boolean",
        "Symbol",
        "RegExp",
        "Error",
        "TypeError",
        "RangeError",
        "SyntaxError",
        "ReferenceError",
        "EvalError",
        "URIError",
        "Function",
        "ArrayBuffer",
        "DataView",
        "Int8Array",
        "Uint8Array",
        "Uint8ClampedArray",
        "Int16Array",
        "Uint16Array",
        "Int32Array",
        "Uint32Array",
        "Float32Array",
        "Float64Array",
        "BigInt",
        "BigInt64Array",
        "BigUint64Array",
        "Reflect",
        "Proxy",
        "parseInt",
        "parseFloat",
        "isNaN",
        "isFinite",
        "encodeURI",
        "decodeURI",
        "encodeURIComponent",
        "decodeURIComponent",
        // Browser / runtime globals.
        "console",
        "window",
        "document",
        "self",
        "navigator",
        "history",
        "location",
        "screen",
        "localStorage",
        "sessionStorage",
        "indexedDB",
        "fetch",
        "alert",
        "confirm",
        "prompt",
        "setTimeout",
        "setInterval",
        "clearTimeout",
        "clearInterval",
        "queueMicrotask",
        "requestAnimationFrame",
        "cancelAnimationFrame",
        "URL",
        "URLSearchParams",
        "FormData",
        "Blob",
        "File",
        "FileReader",
        "Headers",
        "Request",
        "Response",
        "Event",
        "CustomEvent",
        "AbortController",
        "AbortSignal",
        "structuredClone",
        "atob",
        "btoa",
        "crypto",
        "performance",
        "TextEncoder",
        "TextDecoder",
        "process",
        "module",
        "require",
        "Buffer",
    ];
    GLOBALS.contains(&name)
}
