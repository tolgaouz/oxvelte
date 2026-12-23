//! SvelteKit facts shared by the routing rules: which Kit version a file belongs
//! to, whether it is a route component, and calls into `$app/navigation`.

use super::reference_tracker::{track_imports, Trace};
use crate::linter::component_program::ComponentProgram;
use crate::linter::LintContext;
use oxc::allocator::Allocator;
use oxc::ast::ast::{
    CallExpression, ExportDefaultDeclarationKind, Expression, ObjectExpression, ObjectPropertyKind,
    Statement,
};
use oxc::ast::AstKind;
use oxc::parser::Parser;
use oxc::semantic::Semantic;
use oxc::span::{SourceType, Span};
use oxc::syntax::operator::BinaryOperator;
use rustc_hash::FxHashSet;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

const DEFAULT_ROUTES: &str = "src/routes";
const ROUTE_COMPONENTS: &[&str] = &["+page.svelte", "+layout.svelte", "+error.svelte"];

enum Kit {
    /// No `package.json` around, so we can't tell.
    Unknown,
    /// The project doesn't use SvelteKit.
    Absent,
    /// `None` when the version is not a plain number, like `workspace:*`.
    Version(Option<u32>),
}

/// Whether the file belongs to a project on one of these SvelteKit majors.
/// Files outside any project count, there is nothing to rule them out.
pub(super) fn uses_kit(ctx: &LintContext<'_>, majors: RangeInclusive<u32>) -> bool {
    match ctx.file_path.as_deref().map_or(Kit::Unknown, find_kit) {
        Kit::Unknown | Kit::Version(None) => true,
        Kit::Absent => false,
        Kit::Version(Some(major)) => majors.contains(&major),
    }
}

/// The file name when the file is a SvelteKit route component.
pub(super) fn route_component(ctx: &LintContext<'_>) -> Option<&'static str> {
    let path = ctx.file_path.as_deref()?;
    let name = path.rsplit(['/', '\\']).next()?;
    let name = *ROUTE_COMPONENTS
        .iter()
        .find(|component| **component == name)?;
    if matches!(find_kit(path), Kit::Absent) {
        return None;
    }
    // The routes folder is relative to the project root.
    let path = std::path::absolute(path).ok()?;
    let in_routes = ancestors_with(&path, "package.json")
        .next()
        .is_none_or(|root| path.starts_with(root.join(routes_folder(ctx, &path))));
    in_routes.then_some(name)
}

fn find_kit(path: &str) -> Kit {
    let Ok(path) = std::path::absolute(path) else {
        return Kit::Unknown;
    };
    if let Some(root) = ancestors_with(&path, "node_modules/@sveltejs/kit/package.json").next() {
        let manifest = read_json(&root.join("node_modules/@sveltejs/kit/package.json"));
        let version = manifest.as_ref().and_then(|json| json["version"].as_str());
        return Kit::Version(version.and_then(major_version));
    }
    let mut kit = Kit::Unknown;
    for root in ancestors_with(&path, "package.json") {
        let Some(manifest) = read_json(&root.join("package.json")) else {
            continue;
        };
        let range = ["dependencies", "devDependencies"]
            .iter()
            .find_map(|section| manifest[section]["@sveltejs/kit"].as_str());
        if let Some(range) = range {
            return Kit::Version(major_version(range));
        }
        kit = Kit::Absent;
    }
    kit
}

fn ancestors_with<'p>(path: &'p Path, file: &'p str) -> impl Iterator<Item = &'p Path> {
    path.ancestors()
        .skip(1)
        .filter(move |folder| folder.join(file).is_file())
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn major_version(range: &str) -> Option<u32> {
    let version = range.trim_start_matches(['^', '~']);
    version.split_once('.')?.0.parse().ok()
}

fn routes_folder(ctx: &LintContext<'_>, path: &Path) -> PathBuf {
    let from_settings = ctx.config.settings.as_ref().and_then(|settings| {
        settings
            .pointer("/svelte/kit/files/routes")?
            .as_str()
            .map(str::to_string)
    });
    let routes = from_settings
        .or_else(|| {
            let root = ancestors_with(path, "svelte.config.js").next()?;
            routes_in_svelte_config(&std::fs::read_to_string(root.join("svelte.config.js")).ok()?)
        })
        .unwrap_or_else(|| DEFAULT_ROUTES.to_string());
    PathBuf::from(routes.trim_start_matches('/'))
}

/// Read `kit.files.routes` from the default export of `svelte.config.js`.
fn routes_in_svelte_config(source: &str) -> Option<String> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
    let semantic = crate::linter::semantic_builder()
        .build(&parsed.program)
        .semantic;
    let config = parsed.program.body.iter().find_map(|statement| {
        let Statement::ExportDefaultDeclaration(export) = statement else {
            return None;
        };
        match &export.declaration {
            ExportDefaultDeclarationKind::FunctionDeclaration(_)
            | ExportDefaultDeclarationKind::ClassDeclaration(_)
            | ExportDefaultDeclarationKind::TSInterfaceDeclaration(_) => None,
            expression => expression.as_expression(),
        }
    })?;
    let kit = property(resolve_object(config, &semantic)?, "kit")?;
    let files = property(resolve_object(kit, &semantic)?, "files")?;
    let routes = property(resolve_object(files, &semantic)?, "routes")?;
    match super::static_value::static_value(routes, Some(&semantic))? {
        super::static_value::StaticValue::String(routes) => Some(routes),
        _ => None,
    }
}

fn resolve_object<'a>(
    expression: &'a Expression<'a>,
    semantic: &Semantic<'a>,
) -> Option<&'a ObjectExpression<'a>> {
    match expression.get_inner_expression() {
        Expression::ObjectExpression(object) => Some(object),
        Expression::Identifier(identifier) => {
            let scoping = semantic.scoping();
            let symbol = scoping
                .get_reference(identifier.reference_id())
                .symbol_id()?;
            match semantic.nodes().kind(scoping.symbol_declaration(symbol)) {
                AstKind::VariableDeclarator(declarator) => {
                    match declarator.init.as_ref()?.get_inner_expression() {
                        Expression::ObjectExpression(object) => Some(object),
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn property<'a>(object: &'a ObjectExpression<'a>, name: &str) -> Option<&'a Expression<'a>> {
    object
        .properties
        .iter()
        .find_map(|property| match property {
            ObjectPropertyKind::ObjectProperty(property)
                if property.key.is_specific_static_name(name) =>
            {
                Some(&property.value)
            }
            _ => None,
        })
}

/// A call to a function from `$app/navigation`.
pub(super) struct NavigationCall<'a> {
    /// `goto`, `pushState` or `replaceState`.
    pub(super) name: String,
    pub(super) call: &'a CallExpression<'a>,
}

pub(super) fn navigation_calls<'a>(program: &ComponentProgram<'a>) -> Vec<NavigationCall<'a>> {
    let calls = track_imports(&program.semantic, &["$app/navigation"], |name| {
        matches!(name, "goto" | "pushState" | "replaceState").then_some(Trace::Call)
    });
    calls
        .into_iter()
        .filter_map(
            |tracked| match program.semantic.nodes().kind(tracked.node) {
                AstKind::CallExpression(call) => Some(NavigationCall {
                    name: tracked.name,
                    call,
                }),
                _ => None,
            },
        )
        .collect()
}

/// Program spans of the identifiers that refer to exports of `$app/paths`. For
/// `paths.base`, that is the span of `base`.
pub(super) fn path_references(
    program: &ComponentProgram<'_>,
    exports: fn(&str) -> Option<Trace>,
) -> FxHashSet<Span> {
    track_imports(&program.semantic, &["$app/paths"], exports)
        .into_iter()
        .filter_map(
            |tracked| match program.semantic.nodes().kind(tracked.node) {
                AstKind::IdentifierReference(identifier) => Some(identifier.span),
                AstKind::StaticMemberExpression(member) => Some(member.property.span),
                _ => None,
            },
        )
        .collect()
}

/// Read a boolean from the first options object of the current rule.
pub(super) fn option_flag(ctx: &LintContext<'_>, name: &str) -> bool {
    ctx.config
        .options
        .as_ref()
        .and_then(|options| options.get(0)?.get(name)?.as_bool())
        .unwrap_or(false)
}

/// `/^[+a-z]*:/i`
pub(super) fn is_absolute_url(url: &str) -> bool {
    url.trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '+')
        .starts_with(':')
}

/// Whether a literal, template or `+` chain contains a piece that is an absolute URL.
pub(super) fn contains_absolute_url(expression: &Expression<'_>) -> bool {
    match expression {
        Expression::StringLiteral(literal) => literal.value.as_str().is_some_and(is_absolute_url),
        Expression::TemplateLiteral(template) => {
            template.expressions.iter().any(contains_absolute_url)
                || template
                    .quasis
                    .iter()
                    .any(|quasi| is_absolute_url(&quasi.value.raw))
        }
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            contains_absolute_url(&binary.left) || contains_absolute_url(&binary.right)
        }
        _ => false,
    }
}

/// `''` or an empty template literal.
pub(super) fn is_empty_string(expression: &Expression<'_>) -> bool {
    match expression {
        Expression::StringLiteral(literal) => literal.value.is_empty(),
        Expression::TemplateLiteral(template) => {
            template.expressions.is_empty()
                && template
                    .quasis
                    .iter()
                    .all(|quasi| quasi.value.raw.is_empty())
        }
        _ => false,
    }
}
