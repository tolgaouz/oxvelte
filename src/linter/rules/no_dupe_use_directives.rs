//! `svelte/no-dupe-use-directives` — disallow duplicate `use:` directives.
//! ⭐ Recommended

use super::dupe_directives::report_duplicates;
use crate::ast::DirectiveKind;
use crate::linter::{LintContext, Rule};

pub struct NoDupeUseDirectives;

impl Rule for NoDupeUseDirectives {
    fn name(&self) -> &'static str {
        "svelte/no-dupe-use-directives"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
        report_duplicates(ctx, |kind, name, modifiers| {
            matches!(kind, DirectiveKind::Use).then(|| {
                let modifiers: String = modifiers.iter().map(|m| format!("|{m}")).collect();
                format!("use:{name}{modifiers}")
            })
        });
    }
}
