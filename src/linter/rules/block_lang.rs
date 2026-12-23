//! `svelte/block-lang` — enforce or disallow specific `lang` attributes on script/style blocks.
//!
//! Upstream only offers suggestions for this rule, no autofix.

use crate::linter::{LintContext, Rule};
use oxc::span::Span;
use serde_json::Value;

pub struct BlockLang;

/// An allowed `lang` value. `None` means the attribute is omitted.
type Lang = Option<String>;

impl Rule for BlockLang {
    fn name(&self) -> &'static str {
        "svelte/block-lang"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let options = ctx
            .config
            .options
            .as_ref()
            .and_then(|options| options.get(0));
        let option = |key: &str| options.and_then(|options| options.get(key));
        let is_enabled = |key: &str| option(key).and_then(Value::as_bool).unwrap_or(false);
        let script_langs = allowed_langs(option("script"));
        let style_langs = allowed_langs(option("style"));
        let enforce_script = is_enabled("enforceScriptPresent");
        let enforce_style = is_enabled("enforceStylePresent");

        let ast = ctx.ast;
        let mut scripts: Vec<(Span, Option<&str>)> = [&ast.instance, &ast.module]
            .into_iter()
            .flatten()
            .map(|script| (script.span, script.lang.as_deref()))
            .collect();
        scripts.sort_by_key(|(span, _)| span.start);
        let styles: Vec<(Span, Option<&str>)> = ast
            .css
            .iter()
            .map(|style| (style.span, style.lang.as_deref()))
            .collect();

        check_blocks(ctx, "script", &scripts, &script_langs, enforce_script);
        check_blocks(ctx, "style", &styles, &style_langs, enforce_style);
    }
}

fn check_blocks(
    ctx: &mut LintContext<'_>,
    tag: &str,
    blocks: &[(Span, Option<&str>)],
    allowed: &[Lang],
    enforce_present: bool,
) {
    let expected = describe_langs(allowed);
    if blocks.is_empty() && enforce_present {
        ctx.diagnostic(
            format!(
                "The <{tag}> block should be present and its lang attribute should be {expected}."
            ),
            second_character(ctx.source),
        );
    }
    for (span, lang) in blocks {
        if !allowed.contains(&lang.map(str::to_lowercase)) {
            ctx.diagnostic(
                format!("The lang attribute of the <{tag}> block should be {expected}."),
                *span,
            );
        }
    }
}

fn allowed_langs(option: Option<&Value>) -> Vec<Lang> {
    let lang = |value: &Value| value.as_str().map(str::to_string);
    match option {
        Some(Value::Array(langs)) => langs.iter().map(lang).collect(),
        Some(value) => vec![lang(value)],
        None => vec![None],
    }
}

fn describe_langs(allowed: &[Lang]) -> String {
    let named: Vec<String> = allowed
        .iter()
        .flatten()
        .map(|lang| format!("\"{lang}\""))
        .collect();
    let langs = match named.as_slice() {
        [] => return "omitted".to_string(),
        [lang] => lang.clone(),
        langs => format!("one of {}", langs.join(", ")),
    };
    if allowed.contains(&None) {
        format!("either omitted or {langs}")
    } else {
        langs
    }
}

/// Where ESLint puts reports about the whole file that use `{ line: 1, column: 1 }`.
/// Its columns start at 0, so that is the second character.
pub(super) fn second_character(source: &str) -> Span {
    let first = source.chars().next().filter(|&c| c != '\n');
    Span::empty(first.map_or(0, |c| c.len_utf8() as u32))
}
