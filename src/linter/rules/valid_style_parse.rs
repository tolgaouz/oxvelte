//! `svelte/valid-style-parse` — report style parsing errors in `<style>` blocks.

use super::postcss::{self, Syntax, SyntaxError};
use crate::ast::Style;
use crate::linter::{LintContext, Rule};
use std::path::Path;

pub struct ValidStyleParse;

impl Rule for ValidStyleParse {
    fn name(&self) -> &'static str {
        "svelte/valid-style-parse"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let Some(style) = &ctx.ast.css else { return };
        let Some(syntax) = style_syntax(style) else {
            let lang = style.lang.as_deref().unwrap_or_default();
            ctx.diagnostic(
                format!("Found unsupported style element language \"{lang}\""),
                style.span,
            );
            return;
        };
        if let Err(error) = postcss::parse(&style.content, syntax) {
            let message = postcss_message(&error, &style.content, ctx.file_path.as_deref());
            ctx.diagnostic(
                format!("Error parsing style element. Error message: \"{message}\""),
                style.span,
            );
        }
    }
}

/// The syntax svelte-eslint-parser uses for a style element, or `None` if it has no parser for it.
pub(super) fn style_syntax(style: &Style) -> Option<Syntax> {
    match style.lang.as_deref() {
        None | Some("css" | "postcss") => Some(Syntax::Css),
        Some("scss") => Some(Syntax::Scss),
        Some(_) => None,
    }
}

/// `file:line:column: reason`, with the position inside the style content like PostCSS has it.
fn postcss_message(error: &SyntaxError, css: &str, file_path: Option<&str>) -> String {
    let file = file_path.map_or("<css input>".to_string(), |path| {
        let relative = std::env::current_dir()
            .ok()
            .and_then(|cwd| Path::new(path).strip_prefix(cwd).ok());
        relative
            .map_or(path.into(), |relative| relative.to_string_lossy())
            .replace('\\', "/")
    });
    let before = &css[..error.offset];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let column = before[line_start..].encode_utf16().count() + 1;
    format!("{file}:{line}:{column}: {}", error.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linter::LintContext;
    use crate::parser;
    use oxc::allocator::Allocator;

    fn diagnostics_for(source: &str) -> Vec<String> {
        let allocator = Allocator::default();
        let parsed = parser::parse(source, &allocator);
        let mut ctx = LintContext::new(&parsed.ast, source);
        ValidStyleParse.run(&mut ctx);
        ctx.into_diagnostics()
            .into_iter()
            .map(|diagnostic| diagnostic.message)
            .collect()
    }

    #[test]
    fn accepts_common_scss_syntax_without_preprocessor() {
        let messages = diagnostics_for(
            r#"<style lang="scss">
                $brand: red;
                %button { color: $brand; }
                .button { @extend %button; }
            </style>"#,
        );

        assert!(messages.is_empty(), "{messages:?}");
    }

    #[test]
    fn reports_unknown_style_language_before_parsing() {
        let messages = diagnostics_for(r#"<style lang="wat">.x { color red; }</style>"#);
        assert_eq!(
            messages,
            vec!["Found unsupported style element language \"wat\"".to_string()]
        );
    }
}
