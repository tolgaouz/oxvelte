//! `svelte/no-conflicting-module-names` — disallow a component and a same-named runes
//! module (`Foo.svelte` and `Foo.svelte.ts`) from coexisting.

use crate::linter::{LintContext, Rule};
use oxc::span::Span;
use std::path::Path;

/// Extensions TypeScript appends to an unknown `.svelte` specifier. `.d.ts` is left
/// out because `Foo.svelte.d.ts` is a hand-written declaration for the component.
const MODULE_EXTENSIONS: &[&str] = &[".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".mjs", ".cjs"];

pub struct NoConflictingModuleNames;

impl Rule for NoConflictingModuleNames {
    fn name(&self) -> &'static str {
        "svelte/no-conflicting-module-names"
    }

    fn applies_to_svelte_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(message) = ctx.file_path.as_deref().and_then(conflict_message) else {
            return;
        };
        ctx.diagnostic(message, Span::new(0, 0));
    }
}

fn conflict_message(file: &str) -> Option<String> {
    if !Path::new(file).is_file() {
        return None;
    }
    if file.ends_with(".svelte") {
        let component = Path::new(file).file_name()?.to_string_lossy();
        let module = MODULE_EXTENSIONS
            .iter()
            .map(|extension| format!("{file}{extension}"))
            .find(|module| Path::new(module).is_file())?;
        let module = real_file_name(&module)?;
        return Some(format!(
            "The module `{module}` has the same name as this component. TypeScript resolves the import `./{component}` to that module, not to this component. Rename `{module}`."
        ));
    }

    let component = MODULE_EXTENSIONS
        .iter()
        .find_map(|extension| file.strip_suffix(extension))
        .filter(|path| path.ends_with(".svelte") && Path::new(path).is_file())?;
    let component = real_file_name(component)?;
    Some(format!(
        "This module has the same name as the component `{component}`. TypeScript resolves the import `./{component}` to this module, not to the component. Rename this file."
    ))
}

/// The file's name as stored on disk. Case-insensitive file systems also match
/// siblings that are cased differently.
fn real_file_name(path: &str) -> Option<String> {
    let path = Path::new(path);
    let wanted = path.file_name()?.to_string_lossy().to_string();
    let parent = match path.parent()? {
        parent if parent.as_os_str().is_empty() => Path::new("."),
        parent => parent,
    };
    let names: Vec<String> = std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    if names.contains(&wanted) {
        return Some(wanted);
    }
    let lower = wanted.to_lowercase();
    names
        .into_iter()
        .find(|name| name.to_lowercase() == lower)
        .or(Some(wanted))
}

#[cfg(test)]
mod tests {
    use super::conflict_message;

    const FIXTURES: &str = "fixtures/linter/no-conflicting-module-names";

    #[test]
    fn reports_both_sides_of_every_conflict() {
        for extension in super::MODULE_EXTENSIONS {
            let dir = format!("{FIXTURES}/invalid/{}", &extension[1..]);
            let component = conflict_message(&format!("{dir}/Foo.svelte")).unwrap();
            assert!(component.starts_with(&format!("The module `Foo.svelte{extension}` has")));
            let module = conflict_message(&format!("{dir}/Foo.svelte{extension}")).unwrap();
            assert!(
                module.starts_with("This module has the same name as the component `Foo.svelte`")
            );
        }
    }

    #[test]
    fn accepts_declarations_and_unrelated_modules() {
        for file in [
            "declaration-sibling/Foo.svelte",
            "declaration-sibling/Foo.svelte.d.ts",
            "declaration-sibling-d-svelte/Bar.svelte",
            "declaration-sibling-d-svelte/Bar.d.svelte.ts",
            "different-module/Foo.svelte",
            "different-module/foo-state.svelte.ts",
            "no-sibling/Foo.svelte",
            "no-sibling/Missing.svelte",
        ] {
            assert_eq!(
                conflict_message(&format!("{FIXTURES}/valid/{file}")),
                None,
                "{file}"
            );
        }
    }
}
