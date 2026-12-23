//! Resolves TypeScript types from their declarations, without a type checker.
//!
//! Covers types declared in the component's scripts and in files they import
//! through a relative path. Anything else (packages, path aliases, `typeof`,
//! conditional types, …) is [`Shape::Unknown`], and rules must not report
//! because of an unknown type.

use crate::linter::LintContext;
use oxc::allocator::Allocator;
use oxc::ast::ast::{
    BindingPattern, Class, ClassElement, Declaration, ExportSpecifier, Expression,
    FormalParameters, ImportDeclarationSpecifier, MethodDefinitionKind, Program, Statement,
    StringLiteral, TSAccessibility, TSInterfaceDeclaration, TSLiteral, TSMethodSignatureKind,
    TSSignature, TSType, TSTypeAliasDeclaration, TSTypeAnnotation, TSTypeName,
    TSTypeOperatorOperator, TSTypeParameterDeclaration, TSTypeParameterInstantiation,
};
use oxc::ast::StaticPropertyName;
use oxc::codegen::{Codegen, Context, Gen};
use oxc::parser::Parser;
use oxc::span::{SourceType, Span};
use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Reference chains longer than this are unknown, which also stops cycles.
const MAX_DEPTH: usize = 32;

/// A type that has not been looked at yet. Resolve it with [`TypeResolver::resolve`].
#[derive(Clone)]
pub(super) enum Ty<'a> {
    Node(&'a TSType<'a>, Rc<Scope<'a>>),
    /// `Base<string>` in `extends Base<string>`, which is not a type node.
    Heritage {
        name: &'a str,
        args: Option<&'a TSTypeParameterInstantiation<'a>>,
        scope: Rc<Scope<'a>>,
    },
    Union(Rc<[Ty<'a>]>),
    Intersection(Rc<[Ty<'a>]>),
    Undefined,
    Opaque,
    Unknown,
}

/// Where the names of a type resolve.
pub(super) struct Scope<'a> {
    module: Rc<Module<'a>>,
    offset: ScriptOffset,
    params: Vec<(&'a str, Ty<'a>)>,
}

/// Where a script starts in the component. `None` for imported files.
type ScriptOffset = Option<u32>;

/// A type with aliases and references followed, one level deep.
pub(super) struct Resolved<'a> {
    pub(super) shape: Shape<'a>,
    /// Close to what the checker's `typeToString` prints.
    pub(super) display: String,
}

pub(super) enum Shape<'a> {
    Unknown,
    Any,
    Never,
    /// `void`, `undefined` or `null`.
    NoValue,
    /// A string or number literal type, as a property name.
    Literal(String),
    Function(Signature<'a>),
    Constructor,
    Array(Ty<'a>),
    /// Known, but without members declared by the user: `string`, `Date`, …
    Opaque,
    /// The built-in `Promise<T>` or `PromiseLike<T>`.
    Promise(Ty<'a>),
    Object(ObjectType<'a>),
    Union(Rc<[Ty<'a>]>),
    Intersection(Rc<[Ty<'a>]>),
    /// `Partial`, `Required`, `Readonly`, `Pick` and `Omit`.
    Mapped {
        source: Ty<'a>,
        optional: Option<bool>,
        keys: KeyFilter,
    },
    Record {
        names: Vec<String>,
        has_index: bool,
        value: Ty<'a>,
    },
}

pub(super) enum KeyFilter {
    All,
    Only(Vec<String>),
    Except(Vec<String>),
}

pub(super) struct ObjectType<'a> {
    /// Declared name, `None` for a type literal.
    pub(super) name: Option<&'a str>,
    /// Types this one extends.
    pub(super) bases: Vec<Ty<'a>>,
    pub(super) is_generic: bool,
    /// More than one when interface declarations merge.
    parts: Vec<(Members<'a>, Rc<Scope<'a>>)>,
}

#[derive(Clone, Copy)]
enum Members<'a> {
    Signatures(&'a [TSSignature<'a>]),
    Class(&'a Class<'a>),
}

/// A call signature.
#[derive(Clone)]
pub(super) struct Signature<'a> {
    params: &'a FormalParameters<'a>,
    pub(super) return_type: Option<&'a TSType<'a>>,
    scope: Rc<Scope<'a>>,
}

impl<'a> Signature<'a> {
    pub(super) fn return_ty(&self) -> Ty<'a> {
        self.return_type
            .map_or(Ty::Unknown, |node| Ty::Node(node, self.scope.clone()))
    }

    fn first_param_ty(&self) -> Option<Ty<'a>> {
        let annotation = self.params.items.first()?.type_annotation.as_deref();
        Some(annotated(annotation, &self.scope))
    }
}

#[derive(Clone)]
pub(super) struct Property<'a> {
    pub(super) name: String,
    /// Every declaration is in the component's own scripts.
    pub(super) is_internal: bool,
    /// A private or protected class member.
    pub(super) is_inaccessible: bool,
    /// Where the component declares it.
    pub(super) span: Option<Span>,
    /// Set for `name(): T` and `name: () => T` members, one per overload.
    pub(super) signatures: Vec<Signature<'a>>,
    ty: Ty<'a>,
    is_optional: bool,
    /// Address of the first declaration, to tell whether two properties are the same one.
    declaration: Option<usize>,
}

impl<'a> Property<'a> {
    pub(super) fn ty(&self) -> Ty<'a> {
        if self.is_optional {
            Ty::Union(Rc::new([self.ty.clone(), Ty::Undefined]))
        } else {
            self.ty.clone()
        }
    }
}

pub(super) struct TypeResolver<'a> {
    /// Holds the imported files that get parsed on the way.
    allocator: &'a Allocator,
    component: Rc<Module<'a>>,
    imported: RefCell<FxHashMap<PathBuf, Option<Rc<Module<'a>>>>>,
}

#[derive(Default)]
struct Module<'a> {
    path: Option<PathBuf>,
    declarations: FxHashMap<&'a str, Vec<(TypeDeclaration<'a>, ScriptOffset)>>,
    /// `export { local as name }` and `export { local as name } from 'source'`.
    exports: FxHashMap<&'a str, (&'a str, Option<&'a str>)>,
    /// Sources of `export * from 'source'`.
    star_exports: Vec<&'a str>,
}

#[derive(Clone, Copy)]
enum TypeDeclaration<'a> {
    Alias(&'a TSTypeAliasDeclaration<'a>),
    Interface(&'a TSInterfaceDeclaration<'a>),
    Class(&'a Class<'a>),
    Enum,
    /// `None` for default and namespace imports, which are not followed.
    Import {
        source: &'a str,
        name: Option<&'a str>,
    },
}

enum Lookup<'a> {
    Found(Rc<Module<'a>>, Vec<(TypeDeclaration<'a>, ScriptOffset)>),
    /// Declared, but out of reach.
    Unresolved,
    /// Imported from a relative path that isn't a TypeScript file, like `./Card.svelte`.
    /// The checker gives those `any`.
    NotTypeScript,
    NotDeclared,
}

impl<'a> Module<'a> {
    fn add_program(&mut self, program: &'a Program<'a>, offset: ScriptOffset) {
        for statement in &program.body {
            match statement {
                Statement::ImportDeclaration(import) => {
                    for specifier in import.specifiers.iter().flatten() {
                        let name = match specifier {
                            ImportDeclarationSpecifier::ImportSpecifier(named) => {
                                Some(module_export_name(&named.imported))
                            }
                            _ => None,
                        };
                        let import = TypeDeclaration::Import {
                            source: module_path(&import.source),
                            name,
                        };
                        self.declare(specifier.local().name.as_str(), import, offset);
                    }
                }
                Statement::ExportDeclaration(export) => {
                    self.add_declaration(&export.declaration, offset);
                }
                Statement::ExportNamedDeclaration(export) => {
                    self.add_exports(&export.specifiers, None);
                }
                Statement::ExportFromDeclaration(export) => {
                    self.add_exports(&export.specifiers, Some(module_path(&export.source)));
                }
                Statement::ExportAllDeclaration(export) if export.exported.is_none() => {
                    self.star_exports.push(module_path(&export.source));
                }
                _ => {
                    if let Some(declaration) = statement.as_declaration() {
                        self.add_declaration(declaration, offset);
                    }
                }
            }
        }
    }

    fn add_exports(&mut self, specifiers: &'a [ExportSpecifier<'a>], source: Option<&'a str>) {
        for specifier in specifiers {
            self.exports.insert(
                module_export_name(&specifier.exported),
                (module_export_name(&specifier.local), source),
            );
        }
    }

    fn add_declaration(&mut self, declaration: &'a Declaration<'a>, offset: ScriptOffset) {
        let (id, declaration) = match declaration {
            Declaration::TSTypeAliasDeclaration(alias) => {
                (&alias.id, TypeDeclaration::Alias(alias))
            }
            Declaration::TSInterfaceDeclaration(interface) => {
                (&interface.id, TypeDeclaration::Interface(interface))
            }
            Declaration::TSEnumDeclaration(decl) => (&decl.id, TypeDeclaration::Enum),
            Declaration::ClassDeclaration(class) => {
                let Some(id) = &class.id else { return };
                (id, TypeDeclaration::Class(class))
            }
            _ => return,
        };
        self.declare(id.name.as_str(), declaration, offset);
    }

    fn declare(&mut self, name: &'a str, decl: TypeDeclaration<'a>, offset: ScriptOffset) {
        self.declarations
            .entry(name)
            .or_default()
            .push((decl, offset));
    }
}

impl<'a> TypeResolver<'a> {
    pub(super) fn new(ctx: &LintContext<'a>) -> Option<Self> {
        let mut component = Module {
            path: ctx.file_path.as_ref().map(PathBuf::from),
            ..Module::default()
        };
        for (semantic, offset) in [
            (ctx.module_semantic, ctx.module_content_offset),
            (ctx.instance_semantic, ctx.instance_content_offset),
        ] {
            if let Some(semantic) = semantic {
                component.add_program(semantic.nodes().program(), Some(offset));
            }
        }
        Some(Self {
            allocator: ctx.allocator?,
            component: Rc::new(component),
            imported: RefCell::default(),
        })
    }

    /// The type written in an annotation of the instance script.
    pub(super) fn annotation(
        &self,
        annotation: &'a TSTypeAnnotation<'a>,
        ctx: &LintContext<'a>,
    ) -> Ty<'a> {
        let scope = Scope {
            module: self.component.clone(),
            offset: Some(ctx.instance_content_offset),
            params: Vec::new(),
        };
        Ty::Node(&annotation.type_annotation, Rc::new(scope))
    }

    pub(super) fn resolve(&self, ty: &Ty<'a>) -> Resolved<'a> {
        self.resolve_at(ty, 0)
    }

    fn resolve_at(&self, ty: &Ty<'a>, depth: usize) -> Resolved<'a> {
        let shape = match ty {
            _ if depth > MAX_DEPTH => Shape::Unknown,
            Ty::Node(node, scope) => return self.resolve_node(node, scope, depth + 1),
            Ty::Heritage { name, args, scope } => {
                return self.resolve_reference(name, *args, scope, depth + 1)
            }
            Ty::Union(parts) => return self.combined(parts, " | ", Shape::Union, depth + 1),
            Ty::Intersection(parts) => {
                return self.combined(parts, " & ", Shape::Intersection, depth + 1)
            }
            Ty::Undefined => Shape::NoValue,
            Ty::Opaque => Shape::Opaque,
            Ty::Unknown => Shape::Unknown,
        };
        Resolved {
            shape,
            display: String::new(),
        }
    }

    fn combined(
        &self,
        parts: &Rc<[Ty<'a>]>,
        separator: &str,
        shape: fn(Rc<[Ty<'a>]>) -> Shape<'a>,
        depth: usize,
    ) -> Resolved<'a> {
        let displays: Vec<String> = parts
            .iter()
            .map(|part| self.resolve_at(part, depth).display)
            .collect();
        Resolved {
            shape: shape(parts.clone()),
            display: displays.join(separator),
        }
    }

    fn resolve_node(
        &self,
        node: &'a TSType<'a>,
        scope: &Rc<Scope<'a>>,
        depth: usize,
    ) -> Resolved<'a> {
        let parts = |types: &'a [TSType<'a>]| -> Rc<[Ty<'a>]> {
            types
                .iter()
                .map(|part| Ty::Node(part, scope.clone()))
                .collect()
        };
        let shape = match node {
            TSType::TSParenthesizedType(inner) => {
                return self.resolve_node(&inner.type_annotation, scope, depth)
            }
            TSType::TSTypeReference(reference) => match &reference.type_name {
                TSTypeName::IdentifierReference(id) => {
                    let args = reference.type_arguments.as_deref();
                    return self.resolve_reference(id.name.as_str(), args, scope, depth);
                }
                _ => Shape::Unknown,
            },
            TSType::TSIndexedAccessType(access) => {
                let object = Ty::Node(&access.object_type, scope.clone());
                let index = Ty::Node(&access.index_type, scope.clone());
                return self.resolve_at(&self.indexed_access(&object, &index, depth), depth);
            }
            TSType::TSTypeLiteral(literal) => Shape::Object(ObjectType {
                name: None,
                bases: Vec::new(),
                is_generic: false,
                parts: vec![(Members::Signatures(&literal.members), scope.clone())],
            }),
            TSType::TSUnionType(union) => Shape::Union(parts(&union.types)),
            TSType::TSIntersectionType(intersection) => {
                Shape::Intersection(parts(&intersection.types))
            }
            TSType::TSFunctionType(function) => Shape::Function(Signature {
                params: &function.params,
                return_type: Some(&function.return_type.type_annotation),
                scope: scope.with_own_params(function.type_parameters.as_deref()),
            }),
            TSType::TSConstructorType(_) => Shape::Constructor,
            TSType::TSArrayType(array) => {
                Shape::Array(Ty::Node(&array.element_type, scope.clone()))
            }
            TSType::TSLiteralType(literal) => match &literal.literal {
                TSLiteral::StringLiteral(value) => {
                    Shape::Literal(value.value.display().to_string())
                }
                TSLiteral::NumericLiteral(value) => Shape::Literal(value.value.to_string()),
                _ => Shape::Opaque,
            },
            TSType::TSTypePredicate(predicate) if predicate.asserts => Shape::NoValue,
            TSType::TSVoidKeyword(_) | TSType::TSUndefinedKeyword(_) | TSType::TSNullKeyword(_) => {
                Shape::NoValue
            }
            TSType::TSAnyKeyword(_) => Shape::Any,
            TSType::TSNeverKeyword(_) => Shape::Never,
            TSType::TSTypeOperatorType(operator)
                if operator.operator == TSTypeOperatorOperator::Readonly =>
            {
                return self.resolve_node(&operator.type_annotation, scope, depth)
            }
            TSType::TSBigIntKeyword(_)
            | TSType::TSBooleanKeyword(_)
            | TSType::TSNumberKeyword(_)
            | TSType::TSObjectKeyword(_)
            | TSType::TSStringKeyword(_)
            | TSType::TSSymbolKeyword(_)
            | TSType::TSUnknownKeyword(_)
            | TSType::TSTupleType(_)
            | TSType::TSTemplateLiteralType(_)
            | TSType::TSTypeOperatorType(_)
            | TSType::TSTypePredicate(_) => Shape::Opaque,
            _ => Shape::Unknown,
        };
        Resolved {
            shape,
            display: print(node),
        }
    }

    fn resolve_reference(
        &self,
        name: &'a str,
        args: Option<&'a TSTypeParameterInstantiation<'a>>,
        scope: &Rc<Scope<'a>>,
        depth: usize,
    ) -> Resolved<'a> {
        if let Some((_, bound)) = scope.params.iter().rev().find(|(param, _)| *param == name) {
            return self.resolve_at(bound, depth);
        }
        let display = match args {
            Some(args) => format!("{name}{}", print(args)),
            None => name.to_string(),
        };
        let (module, declarations) = match self.lookup(&scope.module, name, depth) {
            Lookup::Found(module, declarations) => (module, declarations),
            Lookup::Unresolved => {
                return Resolved {
                    shape: Shape::Unknown,
                    display,
                }
            }
            Lookup::NotTypeScript => {
                return Resolved {
                    shape: Shape::Any,
                    display,
                }
            }
            Lookup::NotDeclared => {
                let args: Vec<Ty<'a>> = args
                    .iter()
                    .flat_map(|args| &args.params)
                    .map(|arg| Ty::Node(arg, scope.clone()))
                    .collect();
                return Resolved {
                    shape: self.builtin(name, &args, depth),
                    display,
                };
            }
        };

        let bind = |params: Option<&'a TSTypeParameterDeclaration<'a>>, script| {
            bind_type_params(params, args, scope, &module, script)
        };
        let shape = match declarations[0] {
            (TypeDeclaration::Alias(alias), script) => {
                let target = &alias.type_annotation;
                let scope = bind(alias.type_parameters.as_deref(), script);
                let resolved = self.resolve_node(target, &scope, depth);
                // `type A = B` is just another way to write `B`.
                let is_same_type = matches!(
                    target.without_parenthesized(),
                    TSType::TSTypeReference(_) | TSType::TSIndexedAccessType(_)
                );
                if is_same_type {
                    return resolved;
                }
                resolved.shape
            }
            (TypeDeclaration::Interface(_), _) => {
                let mut object = ObjectType {
                    name: Some(name),
                    bases: Vec::new(),
                    is_generic: false,
                    parts: Vec::new(),
                };
                for (declaration, script) in declarations {
                    let TypeDeclaration::Interface(interface) = declaration else {
                        continue;
                    };
                    let scope = bind(interface.type_parameters.as_deref(), script);
                    object.is_generic |= interface.type_parameters.is_some();
                    object.bases.extend(interface.extends.iter().map(|base| {
                        let name = match &base.type_name {
                            TSTypeName::IdentifierReference(id) => Some(id.name.as_str()),
                            _ => None,
                        };
                        heritage(name, base.type_arguments.as_deref(), &scope)
                    }));
                    let members = Members::Signatures(&interface.body.body);
                    object.parts.push((members, scope));
                }
                Shape::Object(object)
            }
            (TypeDeclaration::Class(class), script) => {
                let scope = bind(class.type_parameters.as_deref(), script);
                Shape::Object(ObjectType {
                    name: Some(name),
                    bases: class
                        .heritage
                        .iter()
                        .map(|base| {
                            let name = match &base.expression {
                                Expression::Identifier(id) => Some(id.name.as_str()),
                                _ => None,
                            };
                            heritage(name, base.type_arguments.as_deref(), &scope)
                        })
                        .collect(),
                    is_generic: class.type_parameters.is_some(),
                    parts: vec![(Members::Class(class), scope)],
                })
            }
            (TypeDeclaration::Enum, _) => Shape::Opaque,
            (TypeDeclaration::Import { .. }, _) => Shape::Unknown,
        };
        Resolved { shape, display }
    }

    /// Types from TypeScript's own library.
    fn builtin(&self, name: &str, args: &[Ty<'a>], depth: usize) -> Shape<'a> {
        let first = args.first().cloned().unwrap_or(Ty::Unknown);
        let mapped = |optional| Shape::Mapped {
            source: first.clone(),
            optional,
            keys: KeyFilter::All,
        };
        match name {
            "Promise" | "PromiseLike" => Shape::Promise(first),
            "Array" | "ReadonlyArray" => Shape::Array(first),
            "Date" | "Function" | "Map" | "ReadonlyMap" | "ReadonlySet" | "RegExp" | "Set"
            | "WeakMap" | "WeakSet" => Shape::Opaque,
            "NonNullable" => {
                let Shape::Union(parts) = self.resolve_at(&first, depth).shape else {
                    return self.resolve_at(&first, depth).shape;
                };
                let kept: Vec<Ty<'a>> = parts
                    .iter()
                    .filter(|part| !matches!(self.resolve_at(part, depth).shape, Shape::NoValue))
                    .cloned()
                    .collect();
                match &kept[..] {
                    [single] => self.resolve_at(single, depth).shape,
                    _ => Shape::Union(kept.into()),
                }
            }
            "Partial" => mapped(Some(true)),
            "Required" => mapped(Some(false)),
            "Readonly" => mapped(None),
            "Pick" | "Omit" => {
                let Some(keys) = args.get(1).and_then(|keys| self.literal_keys(keys, depth)) else {
                    return Shape::Unknown;
                };
                Shape::Mapped {
                    source: first,
                    optional: None,
                    keys: if name == "Pick" {
                        KeyFilter::Only(keys)
                    } else {
                        KeyFilter::Except(keys)
                    },
                }
            }
            "Record" => {
                let value = args.get(1).cloned().unwrap_or(Ty::Unknown);
                let is_index = matches!(
                    first,
                    Ty::Node(TSType::TSStringKeyword(_) | TSType::TSNumberKeyword(_), _)
                );
                let names = if is_index {
                    Some(Vec::new())
                } else {
                    self.literal_keys(&first, depth)
                };
                names.map_or(Shape::Unknown, |names| Shape::Record {
                    names,
                    has_index: is_index,
                    value,
                })
            }
            _ => Shape::Unknown,
        }
    }

    /// The property names in a type like `'a' | 'b'`.
    fn literal_keys(&self, ty: &Ty<'a>, depth: usize) -> Option<Vec<String>> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.resolve_at(ty, depth).shape {
            Shape::Literal(name) => Some(vec![name]),
            Shape::Union(parts) => {
                let keys: Option<Vec<_>> = parts
                    .iter()
                    .map(|part| self.literal_keys(part, depth + 1))
                    .collect();
                Some(keys?.concat())
            }
            _ => None,
        }
    }

    fn indexed_access(&self, object: &Ty<'a>, index: &Ty<'a>, depth: usize) -> Ty<'a> {
        let object = self.resolve_at(object, depth).shape;
        if let (Shape::Array(element), Ty::Node(TSType::TSNumberKeyword(_), _)) = (&object, index) {
            return element.clone();
        }
        let Some(keys) = self.literal_keys(index, depth) else {
            return Ty::Unknown;
        };
        let properties = self.properties_at(&object, depth);
        let types: Option<Vec<Ty<'a>>> = keys
            .iter()
            .map(|key| Some(properties.iter().find(|p| p.name == *key)?.ty()))
            .collect();
        match types.as_deref() {
            Some([single]) => single.clone(),
            Some(types) => Ty::Union(types.into()),
            None => Ty::Unknown,
        }
    }

    /// The properties a value of this type is known to have, inherited ones included.
    pub(super) fn properties(&self, shape: &Shape<'a>) -> Vec<Property<'a>> {
        self.properties_at(shape, 0)
    }

    fn properties_at(&self, shape: &Shape<'a>, depth: usize) -> Vec<Property<'a>> {
        if depth > MAX_DEPTH {
            return Vec::new();
        }
        let depth = depth + 1;
        let properties_of = |shape: &Shape<'a>| self.properties_at(shape, depth);
        match shape {
            Shape::Object(object) => {
                let mut properties = object.own_properties();
                for base in &object.bases {
                    for inherited in properties_of(&self.resolve_at(base, depth).shape) {
                        if !properties.iter().any(|own| own.name == inherited.name) {
                            properties.push(inherited);
                        }
                    }
                }
                properties
            }
            Shape::Union(parts) => {
                let mut members = parts
                    .iter()
                    .map(|part| self.resolve_at(part, depth).shape)
                    .filter(|shape| !matches!(shape, Shape::Never))
                    .map(|shape| properties_of(&shape));
                let mut common = members.next().unwrap_or_default();
                for member in members {
                    common = common
                        .into_iter()
                        .filter_map(|property| {
                            let other = member.iter().find(|p| p.name == property.name)?;
                            Some(property.merge(other, Ty::Union))
                        })
                        .collect();
                }
                common
            }
            Shape::Intersection(parts) => {
                let mut properties: Vec<Property<'a>> = Vec::new();
                for part in parts.iter() {
                    let part = self.resolve_at(part, depth).shape;
                    if matches!(part, Shape::Any | Shape::Never | Shape::NoValue) {
                        return Vec::new();
                    }
                    for property in properties_of(&part) {
                        match properties.iter_mut().find(|p| p.name == property.name) {
                            Some(existing) => {
                                *existing = existing.clone().merge(&property, Ty::Intersection);
                            }
                            None => properties.push(property),
                        }
                    }
                }
                properties
            }
            Shape::Mapped {
                source,
                optional,
                keys,
            } => {
                let mut properties = properties_of(&self.resolve_at(source, depth).shape);
                properties.retain(|property| match keys {
                    KeyFilter::All => true,
                    KeyFilter::Only(names) => names.contains(&property.name),
                    KeyFilter::Except(names) => !names.contains(&property.name),
                });
                for property in &mut properties {
                    property.is_optional = optional.unwrap_or(property.is_optional);
                    // The checker doesn't treat mapped members as methods or function members.
                    property.signatures.clear();
                }
                properties
            }
            Shape::Record { names, value, .. } => names
                .iter()
                .map(|name| Property {
                    name: name.clone(),
                    is_internal: false,
                    is_inaccessible: false,
                    span: None,
                    signatures: Vec::new(),
                    ty: value.clone(),
                    is_optional: false,
                    declaration: None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Whether the type is a class instance or can be called with `new`.
    pub(super) fn is_class(&self, shape: &Shape<'a>) -> bool {
        match shape {
            Shape::Object(object) => {
                object.is_class()
                    || object
                        .own_properties()
                        .iter()
                        .any(|p| p.name == "prototype")
                    || self.has_construct_signature(shape, 0)
            }
            _ => self.has_construct_signature(shape, 0),
        }
    }

    fn has_construct_signature(&self, shape: &Shape<'a>, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        let any = |types: &[Ty<'a>]| {
            types.iter().any(|ty| {
                self.has_construct_signature(&self.resolve_at(ty, depth).shape, depth + 1)
            })
        };
        match shape {
            Shape::Constructor => true,
            Shape::Object(object) => {
                object.signatures().any(|(signature, _)| {
                    matches!(signature, TSSignature::TSConstructSignatureDeclaration(_))
                }) || any(&object.bases)
            }
            Shape::Intersection(parts) => any(parts),
            _ => false,
        }
    }

    /// Whether the type has a string or number index signature whose value is not `any`.
    pub(super) fn has_typed_index_signature(&self, shape: &Shape<'a>) -> bool {
        self.has_typed_index_signature_at(shape, 0)
    }

    fn has_typed_index_signature_at(&self, shape: &Shape<'a>, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        let check = |ty: &Ty<'a>| {
            self.has_typed_index_signature_at(&self.resolve_at(ty, depth).shape, depth + 1)
        };
        match shape {
            Shape::Object(object) => {
                object.signatures().any(|(signature, scope)| {
                    let TSSignature::TSIndexSignature(index) = signature else {
                        return false;
                    };
                    Some(&index.parameter).is_some_and(|key| {
                        matches!(
                            key.type_annotation.type_annotation,
                            TSType::TSStringKeyword(_) | TSType::TSNumberKeyword(_)
                        )
                    }) && self
                        .is_known_not_any(&annotated(Some(&index.type_annotation), scope), depth)
                }) || object.bases.iter().any(check)
            }
            Shape::Union(parts) => parts.iter().all(check),
            Shape::Intersection(parts) => parts.iter().any(check),
            Shape::Mapped {
                source,
                keys: KeyFilter::All,
                ..
            } => check(source),
            Shape::Record {
                has_index: true,
                value,
                ..
            } => self.is_known_not_any(value, depth),
            _ => false,
        }
    }

    fn is_known_not_any(&self, ty: &Ty<'a>, depth: usize) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        match self.resolve_at(ty, depth).shape {
            Shape::Unknown | Shape::Any => false,
            Shape::Union(parts) | Shape::Intersection(parts) => parts
                .iter()
                .all(|part| self.is_known_not_any(part, depth + 1)),
            _ => true,
        }
    }

    /// The `T` of a `Promise<T>` or of any other object with a promise-like `then`.
    pub(super) fn awaited(&self, shape: &Shape<'a>) -> Option<Ty<'a>> {
        self.awaited_at(shape, 0)
    }

    fn awaited_at(&self, shape: &Shape<'a>, depth: usize) -> Option<Ty<'a>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let first_awaited = |types: &[Ty<'a>]| {
            types
                .iter()
                .find_map(|ty| self.awaited_at(&self.resolve_at(ty, depth).shape, depth + 1))
        };
        match shape {
            Shape::Promise(value) => Some(value.clone()),
            Shape::Object(object) => {
                let own = object.own_properties();
                let Some(then) = own.iter().find(|property| property.name == "then") else {
                    return first_awaited(&object.bases);
                };
                let on_fulfilled = then.signatures.first()?.first_param_ty()?;
                self.callback(&on_fulfilled, depth)?.first_param_ty()
            }
            Shape::Intersection(parts) => first_awaited(parts),
            _ => None,
        }
    }

    /// The function in types like `((value: T) => void) | null | undefined`.
    fn callback(&self, ty: &Ty<'a>, depth: usize) -> Option<Signature<'a>> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.resolve_at(ty, depth).shape {
            Shape::Function(signature) => Some(signature),
            Shape::Union(parts) => parts.iter().find_map(|part| self.callback(part, depth + 1)),
            _ => None,
        }
    }

    fn lookup(&self, module: &Rc<Module<'a>>, name: &str, depth: usize) -> Lookup<'a> {
        let Some(declarations) = module.declarations.get(name) else {
            return Lookup::NotDeclared;
        };
        match declarations[0].0 {
            TypeDeclaration::Import { source, name } => {
                let Some(target) = self.import(module, source) else {
                    return if is_relative(source) {
                        Lookup::NotTypeScript
                    } else {
                        Lookup::Unresolved
                    };
                };
                name.and_then(|name| self.lookup_export(&target, name, depth + 1))
                    .unwrap_or(Lookup::Unresolved)
            }
            _ => Lookup::Found(module.clone(), declarations.clone()),
        }
    }

    fn lookup_export(
        &self,
        module: &Rc<Module<'a>>,
        name: &str,
        depth: usize,
    ) -> Option<Lookup<'a>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let found = match module.exports.get(name) {
            Some((local, Some(source))) => {
                return self.lookup_export(&self.import(module, source)?, local, depth + 1)
            }
            Some((local, None)) => self.lookup(module, local, depth),
            None => self.lookup(module, name, depth),
        };
        if let Lookup::Found(..) = found {
            return Some(found);
        }
        module
            .star_exports
            .iter()
            .find_map(|source| self.lookup_export(&self.import(module, source)?, name, depth + 1))
    }

    fn import(&self, from: &Module<'a>, source: &str) -> Option<Rc<Module<'a>>> {
        let path = resolve_import(from.path.as_deref()?, source)?;
        if let Some(module) = self.imported.borrow().get(&path) {
            return module.clone();
        }
        let module = self.load(&path);
        self.imported.borrow_mut().insert(path, module.clone());
        module
    }

    fn load(&self, path: &Path) -> Option<Rc<Module<'a>>> {
        let source = self
            .allocator
            .alloc_str(&std::fs::read_to_string(path).ok()?);
        let source_type = SourceType::from_path(path).ok()?;
        let parsed = Parser::new(self.allocator, source, source_type).parse();
        if parsed.diagnostics.has_errors() {
            return None;
        }
        let mut module = Module {
            path: Some(path.to_path_buf()),
            ..Module::default()
        };
        module.add_program(self.allocator.alloc(parsed.program), None);
        Some(Rc::new(module))
    }
}

impl<'a> ObjectType<'a> {
    fn is_class(&self) -> bool {
        matches!(self.parts[..], [(Members::Class(_), _)])
    }

    fn signatures(&self) -> impl Iterator<Item = (&'a TSSignature<'a>, &Rc<Scope<'a>>)> {
        self.parts.iter().flat_map(|(members, scope)| {
            let signatures = match *members {
                Members::Signatures(signatures) => signatures,
                Members::Class(_) => &[],
            };
            signatures.iter().map(move |signature| (signature, scope))
        })
    }

    fn own_properties(&self) -> Vec<Property<'a>> {
        let mut properties: Vec<Property<'a>> = Vec::new();
        for (signature, scope) in self.signatures() {
            let Some(property) = signature_property(signature, scope) else {
                continue;
            };
            match properties.iter_mut().find(|p| p.name == property.name) {
                Some(overloaded) => overloaded.signatures.extend(property.signatures),
                None => properties.push(property),
            }
        }
        for (members, scope) in &self.parts {
            if let Members::Class(class) = members {
                add_class_properties(class, scope, &mut properties);
            }
        }
        properties
    }
}

impl<'a> Property<'a> {
    fn declared(
        name: String,
        ty: Ty<'a>,
        span: Span,
        declaration: usize,
        scope: &Scope<'a>,
    ) -> Self {
        let offset = scope.offset;
        Self {
            name,
            is_internal: offset.is_some(),
            is_inaccessible: false,
            span: offset.map(|offset| Span::new(offset + span.start, offset + span.end)),
            signatures: Vec::new(),
            ty,
            is_optional: false,
            declaration: Some(declaration),
        }
    }

    /// Combine with the property of the same name in another union or intersection member.
    fn merge(self, other: &Self, combine: fn(Rc<[Ty<'a>]>) -> Ty<'a>) -> Self {
        let is_same = self.declaration.is_some() && self.declaration == other.declaration;
        if is_same && self.is_optional == other.is_optional && !self.ty.depends_on_type_params() {
            return self;
        }
        Self {
            is_internal: self.is_internal && other.is_internal,
            is_inaccessible: self.is_inaccessible || other.is_inaccessible,
            // With several declarations the checker can't tell which one is the value.
            signatures: if is_same {
                self.signatures.clone()
            } else {
                Vec::new()
            },
            ty: combine(Rc::new([self.ty(), other.ty()])),
            is_optional: false,
            ..self
        }
    }
}

impl Ty<'_> {
    fn depends_on_type_params(&self) -> bool {
        match self {
            Ty::Node(_, scope) | Ty::Heritage { scope, .. } => !scope.params.is_empty(),
            Ty::Union(_) | Ty::Intersection(_) => true,
            Ty::Undefined | Ty::Opaque | Ty::Unknown => false,
        }
    }
}

impl<'a> Scope<'a> {
    /// Scope inside a function type, whose own type parameters have no known value.
    fn with_own_params(
        self: &Rc<Self>,
        params: Option<&'a TSTypeParameterDeclaration<'a>>,
    ) -> Rc<Self> {
        let Some(own) = params else {
            return self.clone();
        };
        let own = own
            .params
            .iter()
            .map(|p| (p.name.name.as_str(), Ty::Unknown));
        Rc::new(Self {
            module: self.module.clone(),
            offset: self.offset,
            params: self.params.iter().cloned().chain(own).collect(),
        })
    }
}

/// Write a type on one line, like the checker's `typeToString`.
fn print(node: &impl Gen) -> String {
    let mut codegen = Codegen::new();
    node.r#gen(&mut codegen, Context::empty());
    let printed = codegen.into_source_text();
    printed.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn bind_type_params<'a>(
    params: Option<&'a TSTypeParameterDeclaration<'a>>,
    args: Option<&'a TSTypeParameterInstantiation<'a>>,
    arg_scope: &Rc<Scope<'a>>,
    module: &Rc<Module<'a>>,
    offset: ScriptOffset,
) -> Rc<Scope<'a>> {
    let new_scope = |params| {
        Rc::new(Scope {
            module: module.clone(),
            offset,
            params,
        })
    };
    let mut bound: Vec<(&'a str, Ty<'a>)> = Vec::new();
    for (i, param) in params.iter().flat_map(|p| &p.params).enumerate() {
        let ty = match (args.and_then(|args| args.params.get(i)), &param.default) {
            (Some(arg), _) => Ty::Node(arg, arg_scope.clone()),
            (None, Some(default)) => Ty::Node(default, new_scope(bound.clone())),
            (None, None) => Ty::Unknown,
        };
        bound.push((param.name.name.as_str(), ty));
    }
    new_scope(bound)
}

fn annotated<'a>(annotation: Option<&'a TSTypeAnnotation<'a>>, scope: &Rc<Scope<'a>>) -> Ty<'a> {
    annotation.map_or(Ty::Unknown, |annotation| {
        Ty::Node(&annotation.type_annotation, scope.clone())
    })
}

fn heritage<'a>(
    name: Option<&'a str>,
    args: Option<&'a TSTypeParameterInstantiation<'a>>,
    scope: &Rc<Scope<'a>>,
) -> Ty<'a> {
    match name {
        Some(name) => Ty::Heritage {
            name,
            args,
            scope: scope.clone(),
        },
        None => Ty::Unknown,
    }
}

fn signature_property<'a>(
    signature: &'a TSSignature<'a>,
    scope: &Rc<Scope<'a>>,
) -> Option<Property<'a>> {
    match signature {
        TSSignature::TSPropertySignature(property) => {
            let annotation = property.type_annotation.as_deref();
            let signatures = match annotation.map(|a| &a.type_annotation) {
                Some(TSType::TSFunctionType(function)) => vec![Signature {
                    params: &function.params,
                    return_type: Some(&function.return_type.type_annotation),
                    scope: scope.with_own_params(function.type_parameters.as_deref()),
                }],
                _ => Vec::new(),
            };
            Some(Property {
                is_optional: property.optional,
                signatures,
                ..Property::declared(
                    property.key.static_name()?.display().to_string(),
                    annotated(annotation, scope),
                    property.span,
                    address(property),
                    scope,
                )
            })
        }
        TSSignature::TSMethodSignature(method) => {
            let return_type = method.return_type.as_deref();
            let is_method = method.kind == TSMethodSignatureKind::Method;
            Some(Property {
                is_optional: method.optional,
                signatures: is_method
                    .then(|| Signature {
                        params: &method.params,
                        return_type: return_type.map(|a| &a.type_annotation),
                        scope: scope.with_own_params(method.type_parameters.as_deref()),
                    })
                    .into_iter()
                    .collect(),
                ..Property::declared(
                    method.key.static_name()?.display().to_string(),
                    if is_method {
                        Ty::Opaque
                    } else {
                        annotated(return_type, scope)
                    },
                    method.span,
                    address(method),
                    scope,
                )
            })
        }
        _ => None,
    }
}

fn add_class_properties<'a>(
    class: &'a Class<'a>,
    scope: &Rc<Scope<'a>>,
    properties: &mut Vec<Property<'a>>,
) {
    // `#name` members have no static name. Nothing outside the class can use them.
    let mut add = |name: Option<StaticPropertyName<'a>>, ty, span, declaration, accessibility| {
        let Some(name) = name.map(|name| name.display().to_string()) else {
            return;
        };
        if properties.iter().any(|property| property.name == name) {
            return;
        }
        let is_inaccessible = matches!(
            accessibility,
            Some(TSAccessibility::Private | TSAccessibility::Protected)
        );
        properties.push(Property {
            is_inaccessible,
            ..Property::declared(name, ty, span, declaration, scope)
        });
    };
    for element in &class.body.body {
        match element {
            ClassElement::PropertyDefinition(property) if !property.r#static => add(
                property.key.static_name(),
                annotated(property.type_annotation.as_deref(), scope),
                property.span,
                address(property),
                property.accessibility,
            ),
            ClassElement::AccessorProperty(property) if !property.r#static => add(
                property.key.static_name(),
                annotated(property.type_annotation.as_deref(), scope),
                property.span,
                address(property),
                property.accessibility,
            ),
            ClassElement::MethodDefinition(method)
                if method.kind == MethodDefinitionKind::Constructor =>
            {
                for param in &method.value.params.items {
                    let is_property =
                        param.accessibility.is_some() || param.readonly || param.r#override;
                    if let (true, BindingPattern::BindingIdentifier(id)) =
                        (is_property, &param.pattern)
                    {
                        add(
                            Some(id.name.as_str().into()),
                            annotated(param.type_annotation.as_deref(), scope),
                            param.span,
                            address(param),
                            param.accessibility,
                        );
                    }
                }
            }
            ClassElement::MethodDefinition(method) if !method.r#static => add(
                method.key.static_name(),
                if method.kind == MethodDefinitionKind::Get {
                    annotated(method.value.return_type.as_deref(), scope)
                } else {
                    Ty::Unknown
                },
                method.span,
                address(method),
                method.accessibility,
            ),
            _ => {}
        }
    }
}

fn address<T>(node: &T) -> usize {
    std::ptr::from_ref(node) as usize
}

fn is_relative(source: &str) -> bool {
    source.starts_with("./") || source.starts_with("../")
}

/// The file a relative import points to, following TypeScript's extension rules.
fn resolve_import(from: &Path, source: &str) -> Option<PathBuf> {
    if !is_relative(source) {
        return None;
    }
    let target = from.parent()?.join(source).to_string_lossy().into_owned();
    let stem = target.strip_suffix(".js").unwrap_or(&target);
    if target.ends_with(".ts") {
        return Some(PathBuf::from(target)).filter(|path| path.is_file());
    }
    [".ts", ".d.ts", "/index.ts", "/index.d.ts"]
        .iter()
        .map(|suffix| PathBuf::from(format!("{stem}{suffix}")))
        .find(|path| path.is_file())
}

/// The path of an import. Paths that aren't valid Unicode lead nowhere.
fn module_path<'a>(source: &StringLiteral<'a>) -> &'a str {
    source.value.as_str().unwrap_or_default()
}

fn module_export_name<'a>(name: &'a oxc::ast::ast::ModuleExportName<'a>) -> &'a str {
    use oxc::ast::ast::ModuleExportName;
    match name {
        ModuleExportName::IdentifierName(id) => id.name.as_str(),
        ModuleExportName::IdentifierReference(id) => id.name.as_str(),
        ModuleExportName::StringLiteral(literal) => literal.value.as_str().unwrap_or_default(),
    }
}
