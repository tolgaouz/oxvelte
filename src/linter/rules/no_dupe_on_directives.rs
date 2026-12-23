//! `svelte/no-dupe-on-directives` — disallow duplicate `on:` directives.
//! ⭐ Recommended

use super::dupe_directives::report_duplicates;
use crate::ast::DirectiveKind;
use crate::linter::{LintContext, Rule};

pub struct NoDupeOnDirectives;

impl Rule for NoDupeOnDirectives {
    fn name(&self) -> &'static str {
        "svelte/no-dupe-on-directives"
    }

    fn is_recommended(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
        report_duplicates(ctx, |kind, name, _| {
            matches!(kind, DirectiveKind::EventHandler).then(|| format!("on:{name}"))
        });
    }
}
