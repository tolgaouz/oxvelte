//! `svelte/html-closing-bracket-new-line` — require or disallow a newline before
//! the closing bracket of elements.
//! 🔧 Fixable

use crate::ast::{Attribute, Element, TemplateNode};
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use oxc::span::Span;
use serde_json::Value;

pub struct HtmlClosingBracketNewLine;

impl Rule for HtmlClosingBracketNewLine {
    fn name(&self) -> &'static str {
        "svelte/html-closing-bracket-new-line"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let options = Options::new(ctx.config.options.as_ref().and_then(|v| v.get(0)));
        let ast = ctx.ast;

        let scripts = [&ast.instance, &ast.module].into_iter().flatten();
        let blocks = scripts
            .map(|script| (script.span, script.attrs_span, script.content_span))
            .chain(
                ast.css
                    .iter()
                    .map(|style| (style.span, style.attrs_span, style.content_span)),
            );
        for (span, attributes, content) in blocks {
            for tag in block_tags(ctx.source, span, attributes, content) {
                check_tag(ctx, &options, &tag);
            }
        }

        walk_template_nodes(&ast.html, &mut |node| {
            let TemplateNode::Element(element) = node else {
                return;
            };
            check_tag(ctx, &options, &start_tag(element));
            if let Some(span) = element.end_tag_span {
                check_tag(ctx, &options, &end_tag(span, element.name.len()));
            }
        });
    }
}

struct Options {
    singleline: bool,
    multiline: bool,
    self_closing_singleline: bool,
    self_closing_multiline: bool,
}

impl Options {
    fn new(options: Option<&Value>) -> Self {
        let is_always = |options: Option<&Value>, key: &str| {
            let value = options?.get(key)?.as_str()?;
            Some(value == "always")
        };
        let self_closing = options.and_then(|options| options.get("selfClosingTag"));
        let singleline = is_always(options, "singleline").unwrap_or(false);
        let multiline = is_always(options, "multiline").unwrap_or(true);
        Self {
            singleline,
            multiline,
            self_closing_singleline: is_always(self_closing, "singleline").unwrap_or(singleline),
            self_closing_multiline: is_always(self_closing, "multiline").unwrap_or(multiline),
        }
    }

    fn expects_line_break(&self, kind: TagKind, is_multiline: bool) -> bool {
        match (kind, is_multiline) {
            (TagKind::SelfClosing, false) => self.self_closing_singleline,
            (TagKind::SelfClosing, true) => self.self_closing_multiline,
            (_, false) => self.singleline,
            (_, true) => self.multiline,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagKind {
    Start,
    SelfClosing,
    End,
}

struct Tag {
    kind: TagKind,
    start: u32,
    /// From the end of the last name or attribute to the `>` or `/>`.
    gap: Span,
}

fn start_tag(element: &Element<'_>) -> Tag {
    let last_end = match element.attributes.last() {
        Some(
            Attribute::NormalAttribute { span, .. }
            | Attribute::Spread { span }
            | Attribute::Directive { span, .. },
        ) => span.end,
        None => element.name_span.end,
    };
    let (kind, bracket) = if element.self_closing {
        (TagKind::SelfClosing, element.start_tag_end - 1)
    } else {
        (TagKind::Start, element.start_tag_end)
    };
    Tag {
        kind,
        start: element.span.start,
        gap: Span::new(last_end, bracket.max(last_end)),
    }
}

fn end_tag(span: Span, name_len: usize) -> Tag {
    let name_end = span.start + "</".len() as u32 + name_len as u32;
    Tag {
        kind: TagKind::End,
        start: span.start,
        gap: Span::new(name_end, (span.end - 1).max(name_end)),
    }
}

/// The start and end tag of a top-level `<script>` or `<style>`.
fn block_tags(source: &str, span: Span, attributes: Span, content: Span) -> [Tag; 2] {
    let last_end = attributes.start + attributes.source_text(source).trim_end().len() as u32;
    let start = Tag {
        kind: TagKind::Start,
        start: span.start,
        gap: Span::new(last_end, attributes.end),
    };
    let name_len = attributes.start - span.start - 1;
    let end = end_tag(Span::new(content.end, span.end), name_len as usize);
    [start, end]
}

fn check_tag(ctx: &mut LintContext<'_>, options: &Options, tag: &Tag) {
    let source = ctx.source;
    let line_breaks = |span: Span| span.source_text(source).matches('\n').count();
    let is_multiline = line_breaks(Span::new(tag.start, tag.gap.start)) > 0;
    let expected = usize::from(options.expects_line_break(tag.kind, is_multiline));
    let actual = line_breaks(tag.gap);
    // A line break inside an end tag makes no sense, so only remove them there.
    if actual == expected || (tag.kind == TagKind::End && expected > 0) {
        return;
    }
    ctx.diagnostic_with_fix(
        format!(
            "Expected {} before closing bracket, but {} found.",
            describe(expected),
            describe(actual)
        ),
        tag.gap,
        Fix {
            span: tag.gap,
            replacement: "\n".repeat(expected),
        },
    );
}

fn describe(line_breaks: usize) -> String {
    match line_breaks {
        0 => "no line breaks".to_string(),
        1 => "1 line break".to_string(),
        n => format!("{n} line breaks"),
    }
}
