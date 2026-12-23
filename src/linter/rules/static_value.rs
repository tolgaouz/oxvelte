//! Compile-time evaluation of simple expressions, like `getStaticValue` from
//! `@eslint-community/eslint-utils`.

use super::declaration_kind;
use oxc::ast::ast::{BindingPattern, Expression, VariableDeclarationKind};
use oxc::ast::AstKind;
use oxc::semantic::Semantic;
use oxc::syntax::operator::BinaryOperator;

/// `const` chains longer than this are treated as unknown, which also stops cycles.
const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum StaticValue {
    String(String),
    Number(f64),
    Boolean(bool),
    Null,
}

impl StaticValue {
    /// The value as JavaScript string conversion would print it.
    pub(super) fn to_js_string(&self) -> String {
        match self {
            Self::String(value) => value.clone(),
            Self::Number(value) => value.to_string(),
            Self::Boolean(value) => value.to_string(),
            Self::Null => "null".to_string(),
        }
    }
}

/// Evaluate `expr`, following variables that are never reassigned.
///
/// `expr` may come from `semantic`'s script or from the template. Template
/// identifiers resolve against the script's top-level scope.
pub(super) fn static_value(
    expr: &Expression<'_>,
    semantic: Option<&Semantic<'_>>,
) -> Option<StaticValue> {
    evaluate(expr, semantic, 0)
}

fn evaluate(
    expr: &Expression<'_>,
    semantic: Option<&Semantic<'_>>,
    depth: usize,
) -> Option<StaticValue> {
    if depth > MAX_DEPTH {
        return None;
    }
    let depth = depth + 1;
    match expr {
        Expression::StringLiteral(lit) => {
            Some(StaticValue::String(lit.value.as_str()?.to_string()))
        }
        Expression::NumericLiteral(lit) => Some(StaticValue::Number(lit.value)),
        Expression::BooleanLiteral(lit) => Some(StaticValue::Boolean(lit.value)),
        Expression::NullLiteral(_) => Some(StaticValue::Null),
        Expression::TemplateLiteral(template) => {
            let mut text = String::new();
            for (i, quasi) in template.quasis.iter().enumerate() {
                text.push_str(quasi.value.cooked?.as_str()?);
                if let Some(expression) = template.expressions.get(i) {
                    text.push_str(&evaluate(expression, semantic, depth)?.to_js_string());
                }
            }
            Some(StaticValue::String(text))
        }
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            let left = evaluate(&binary.left, semantic, depth)?;
            let right = evaluate(&binary.right, semantic, depth)?;
            match (&left, &right) {
                (StaticValue::Number(a), StaticValue::Number(b)) => {
                    Some(StaticValue::Number(a + b))
                }
                (StaticValue::String(_), _) | (_, StaticValue::String(_)) => Some(
                    StaticValue::String(left.to_js_string() + &right.to_js_string()),
                ),
                _ => None,
            }
        }
        Expression::ParenthesizedExpression(inner) => evaluate(&inner.expression, semantic, depth),
        Expression::TSAsExpression(inner) => evaluate(&inner.expression, semantic, depth),
        Expression::TSSatisfiesExpression(inner) => evaluate(&inner.expression, semantic, depth),
        Expression::TSNonNullExpression(inner) => evaluate(&inner.expression, semantic, depth),
        Expression::TSTypeAssertion(inner) => evaluate(&inner.expression, semantic, depth),
        Expression::Identifier(id) => {
            let semantic = semantic?;
            let scoping = semantic.scoping();
            let symbol = match id.reference_id.get() {
                Some(reference) => scoping.get_reference(reference).symbol_id()?,
                None => scoping.find_binding(scoping.root_scope_id(), id.name.as_str().into())?,
            };
            let nodes = semantic.nodes();
            let declaration = scoping.symbol_declaration(symbol);
            let declarator = std::iter::once(declaration)
                .chain(nodes.ancestor_ids(declaration))
                .find_map(|node| match nodes.kind(node) {
                    AstKind::VariableDeclarator(declarator) => Some(declarator),
                    _ => None,
                })?;
            if !matches!(declarator.id, BindingPattern::BindingIdentifier(_))
                || (declaration_kind(semantic, declarator) != Some(VariableDeclarationKind::Const)
                    && scoping
                        .get_resolved_references(symbol)
                        .any(|reference| reference.is_write()))
            {
                return None;
            }
            evaluate(declarator.init.as_ref()?, Some(semantic), depth)
        }
        _ => None,
    }
}
