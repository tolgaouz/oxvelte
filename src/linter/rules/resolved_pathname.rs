//! Recognize values typed as `ResolvedPathname` from `$app/types`.
//!
//! Upstream asks the TypeScript checker. We only read annotations declared in the
//! same file, so a type that comes from another file is unknown.

use super::reference_tracker::property_name;
use crate::linter::component_program::ComponentProgram;
use oxc::ast::ast::{
    BindingPattern, Expression, ImportDeclarationSpecifier, TSImportTypeQualifier, TSSignature,
    TSType, TSTypeName, TSTypeReference,
};
use oxc::ast::AstKind;
use oxc::semantic::SymbolId;

/// Type aliases nested deeper than this are treated as unknown, which stops cycles.
const MAX_DEPTH: usize = 16;

#[derive(Clone, Copy)]
struct DeclaredType<'a> {
    ty: &'a TSType<'a>,
    /// Declared with `?`, which adds `undefined`.
    optional: bool,
}

/// The kinds of values a type allows.
#[derive(Default)]
struct Contents {
    resolved: bool,
    null: bool,
    undefined: bool,
    other: bool,
}

/// Whether `expression` is typed as a resolved pathname. With `allow_nullish`,
/// `null`, `undefined` and unions of them with a resolved pathname count too.
pub(super) fn is_resolved_pathname(
    program: &ComponentProgram<'_>,
    expression: &Expression<'_>,
    allow_nullish: bool,
) -> bool {
    program.is_typescript
        && expression_type(program, expression)
            .is_some_and(|declared| is_allowed(program, declared, allow_nullish))
}

/// Like [`is_resolved_pathname`], for the variable `symbol`.
pub(super) fn is_resolved_pathname_variable(
    program: &ComponentProgram<'_>,
    symbol: SymbolId,
    allow_nullish: bool,
) -> bool {
    program.is_typescript
        && variable_type(program, symbol)
            .is_some_and(|declared| is_allowed(program, declared, allow_nullish))
}

fn is_allowed(
    program: &ComponentProgram<'_>,
    declared: DeclaredType<'_>,
    allow_nullish: bool,
) -> bool {
    let mut contents = Contents {
        undefined: declared.optional,
        ..Contents::default()
    };
    collect_contents(program, declared.ty, &mut contents, 0);
    let nullish = contents.null || contents.undefined;
    match (contents.other, contents.resolved) {
        (true, _) => false,
        (false, true) => allow_nullish || !nullish,
        (false, false) => allow_nullish && nullish,
    }
}

fn collect_contents(
    program: &ComponentProgram<'_>,
    ty: &TSType<'_>,
    contents: &mut Contents,
    depth: usize,
) {
    if depth > MAX_DEPTH {
        contents.other = true;
        return;
    }
    match ty {
        TSType::TSNullKeyword(_) => contents.null = true,
        TSType::TSUndefinedKeyword(_) => contents.undefined = true,
        TSType::TSParenthesizedType(inner) => {
            collect_contents(program, &inner.type_annotation, contents, depth + 1);
        }
        TSType::TSUnionType(union) => {
            for member in &union.types {
                collect_contents(program, member, contents, depth + 1);
            }
        }
        TSType::TSImportType(import)
            if import.source.value == "$app/types"
                && matches!(
                    &import.qualifier,
                    Some(TSImportTypeQualifier::Identifier(name)) if name.name == "ResolvedPathname"
                ) =>
        {
            contents.resolved = true;
        }
        TSType::TSTypeReference(reference) => match alias_target(program, reference) {
            Some(target) => collect_contents(program, target, contents, depth + 1),
            None if is_imported_resolved_pathname(program, reference) => contents.resolved = true,
            None => contents.other = true,
        },
        _ => contents.other = true,
    }
}

fn expression_type<'a>(
    program: &ComponentProgram<'a>,
    expression: &Expression<'_>,
) -> Option<DeclaredType<'a>> {
    match expression {
        Expression::Identifier(identifier) => {
            variable_type(program, program.symbol_of(identifier)?)
        }
        Expression::StaticMemberExpression(member) if !member.optional => {
            let object = expression_type(program, &member.object)?;
            member_type(program, object, &member.property.name)
        }
        _ => None,
    }
}

fn variable_type<'a>(program: &ComponentProgram<'a>, symbol: SymbolId) -> Option<DeclaredType<'a>> {
    if let Some(each) = program.each_binding(symbol) {
        let item = element_type(expression_type(program, each.array)?)?;
        return binding_type(program, each.pattern, item, symbol);
    }
    let declaration = program.semantic.scoping().symbol_declaration(symbol);
    let (pattern, annotation, optional) = match program.semantic.nodes().kind(declaration) {
        AstKind::VariableDeclarator(declarator) => {
            (&declarator.id, declarator.type_annotation.as_ref()?, false)
        }
        AstKind::FormalParameter(parameter) => (
            &parameter.pattern,
            parameter.type_annotation.as_ref()?,
            parameter.optional,
        ),
        _ => return None,
    };
    let declared = DeclaredType {
        ty: &annotation.type_annotation,
        optional,
    };
    binding_type(program, pattern, declared, symbol)
}

/// The type `symbol` gets when a value of type `declared` is destructured by `pattern`.
fn binding_type<'a>(
    program: &ComponentProgram<'a>,
    pattern: &BindingPattern<'_>,
    declared: DeclaredType<'a>,
    symbol: SymbolId,
) -> Option<DeclaredType<'a>> {
    match pattern {
        BindingPattern::BindingIdentifier(identifier) => {
            (identifier.symbol_id() == symbol).then_some(declared)
        }
        BindingPattern::ObjectPattern(object) => object.properties.iter().find_map(|property| {
            let name = property_name(&property.key, None)?;
            let member = member_type(program, declared, &name)?;
            binding_type(program, &property.value, member, symbol)
        }),
        BindingPattern::ArrayPattern(array) => {
            let element = element_type(declared)?;
            array
                .elements
                .iter()
                .filter_map(|element| element.as_binding_pattern())
                .find_map(|pattern| binding_type(program, pattern, element, symbol))
        }
        // A default value replaces `undefined`.
        BindingPattern::AssignmentPattern(assignment) => {
            let declared = DeclaredType {
                optional: false,
                ..declared
            };
            binding_type(program, &assignment.left, declared, symbol)
        }
    }
}

fn member_type<'a>(
    program: &ComponentProgram<'a>,
    object: DeclaredType<'a>,
    name: &str,
) -> Option<DeclaredType<'a>> {
    let mut ty = object.ty;
    for _ in 0..MAX_DEPTH {
        let members = match ty {
            TSType::TSTypeLiteral(literal) => &literal.members,
            TSType::TSTypeReference(reference) => match alias_target(program, reference) {
                Some(target) => {
                    ty = target;
                    continue;
                }
                None => interface_members(program, reference)?,
            },
            _ => return None,
        };
        return members.iter().find_map(|member| match member {
            TSSignature::TSPropertySignature(property)
                if property.key.is_specific_static_name(name) =>
            {
                Some(DeclaredType {
                    ty: &property.type_annotation.as_ref()?.type_annotation,
                    optional: property.optional,
                })
            }
            _ => None,
        });
    }
    None
}

/// `T` for `T[]`, `Array<T>` and `ReadonlyArray<T>`.
fn element_type(array: DeclaredType<'_>) -> Option<DeclaredType<'_>> {
    let ty = match array.ty {
        TSType::TSArrayType(array) => &array.element_type,
        TSType::TSTypeReference(reference) => {
            let TSTypeName::IdentifierReference(name) = &reference.type_name else {
                return None;
            };
            if !matches!(name.name.as_str(), "Array" | "ReadonlyArray") {
                return None;
            }
            reference.type_arguments.as_ref()?.params.first()?
        }
        _ => return None,
    };
    Some(DeclaredType {
        ty,
        optional: false,
    })
}

fn referenced_declaration<'a>(
    program: &ComponentProgram<'a>,
    name: &TSTypeName<'_>,
) -> Option<(SymbolId, AstKind<'a>)> {
    let TSTypeName::IdentifierReference(identifier) = name else {
        return None;
    };
    let symbol = program.symbol_of(identifier)?;
    let declaration = program.semantic.scoping().symbol_declaration(symbol);
    Some((symbol, program.semantic.nodes().kind(declaration)))
}

/// The right side of a local `type Name = …`.
fn alias_target<'a>(
    program: &ComponentProgram<'a>,
    reference: &TSTypeReference<'_>,
) -> Option<&'a TSType<'a>> {
    match referenced_declaration(program, &reference.type_name)? {
        (_, AstKind::TSTypeAliasDeclaration(alias)) => Some(&alias.type_annotation),
        _ => None,
    }
}

fn interface_members<'a>(
    program: &ComponentProgram<'a>,
    reference: &TSTypeReference<'_>,
) -> Option<&'a oxc::allocator::Vec<'a, TSSignature<'a>>> {
    match referenced_declaration(program, &reference.type_name)? {
        (_, AstKind::TSInterfaceDeclaration(interface)) => Some(&interface.body.body),
        _ => None,
    }
}

fn is_imported_resolved_pathname(
    program: &ComponentProgram<'_>,
    reference: &TSTypeReference<'_>,
) -> bool {
    // `types.ResolvedPathname` needs a namespace import, `ResolvedPathname` a named one.
    let (name, is_member) = match &reference.type_name {
        TSTypeName::QualifiedName(qualified) if qualified.right.name == "ResolvedPathname" => {
            (&qualified.left, true)
        }
        name => (name, false),
    };
    let Some((symbol, _)) = referenced_declaration(program, name) else {
        return false;
    };
    let nodes = program.semantic.nodes();
    let declaration = program.semantic.scoping().symbol_declaration(symbol);
    let AstKind::ImportDeclaration(import) = nodes.parent_kind(declaration) else {
        return false;
    };
    import.source.value == "$app/types"
        && import
            .specifiers
            .iter()
            .flatten()
            .any(|specifier| match specifier {
                ImportDeclarationSpecifier::ImportSpecifier(specifier) => {
                    !is_member
                        && specifier.local.symbol_id() == symbol
                        && specifier.imported.name() == "ResolvedPathname"
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(specifier) => {
                    is_member && specifier.local.symbol_id() == symbol
                }
                ImportDeclarationSpecifier::ImportDefaultSpecifier(_) => false,
            })
}
