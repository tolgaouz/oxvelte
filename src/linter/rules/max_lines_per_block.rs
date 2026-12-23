//! `svelte/max-lines-per-block` — enforce a maximum number of lines in component blocks.

use super::postcss::{self, Syntax, TokenKind};
use crate::ast::{ElementKind, SvelteSpecial, TemplateNode};
use crate::linter::{walk_template_nodes, LintContext, Rule};
use crate::parser::expression::parse_template_expression;
use oxc::allocator::Allocator;
use oxc::span::Span;
use rustc_hash::FxHashSet;
use serde_json::Value;

pub struct MaxLinesPerBlock;

impl Rule for MaxLinesPerBlock {
    fn name(&self) -> &'static str {
        "svelte/max-lines-per-block"
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let options = ctx
            .config
            .options
            .as_ref()
            .and_then(|options| options.get(0));
        let option = |key: &str| options.and_then(|options| options.get(key));
        let max = |key: &str| option(key).and_then(Value::as_u64).map(|max| max as usize);
        let flag = |key: &str| option(key).and_then(Value::as_bool).unwrap_or(false);
        let (script_max, style_max, template_max) = (max("script"), max("style"), max("template"));
        let skip_blank_lines = flag("skipBlankLines");
        let skip_comments = flag("skipComments");

        let ast = ctx.ast;
        let lines = Lines::new(ctx.source);
        let is_blank = |line: usize| skip_blank_lines && lines.text(line).trim().is_empty();
        let comments = if skip_comments {
            collect_comments(ctx)
        } else {
            Vec::new()
        };
        let comment_lines = lines.filled_by(&comments);

        let mut excluded = FxHashSet::default();
        for script in [&ast.instance, &ast.module].into_iter().flatten() {
            let (first, last) = lines.range(script.span);
            excluded.extend(first..=last);
            let count = (first + 1..last)
                .filter(|line| !is_blank(*line) && !comment_lines.contains(line))
                .count();
            report(ctx, "<script>", count, script_max, script.span);
        }
        if let Some(style) = &ast.css {
            let (first, last) = lines.range(style.span);
            excluded.extend(first..=last);
            let comment_lines = if skip_comments {
                css_comment_lines(&lines, first + 1, last)
            } else {
                FxHashSet::default()
            };
            let count = (first + 1..last)
                .filter(|line| !is_blank(*line) && !comment_lines.contains(line))
                .count();
            report(ctx, "<style>", count, style_max, style.span);
        }

        let mut first_node: Option<Span> = None;
        for node in &ast.html.nodes {
            let span = node_span(node);
            if is_svelte_options(node) {
                let (first, last) = lines.range(span);
                excluded.extend(first..=last);
            } else {
                first_node.get_or_insert(span);
            }
        }
        if let Some(span) = first_node {
            let count = (0..lines.starts.len())
                .filter(|line| {
                    !excluded.contains(line) && !is_blank(*line) && !comment_lines.contains(line)
                })
                .count();
            report(ctx, "template", count, template_max, span);
        }
    }
}

fn report(ctx: &mut LintContext<'_>, block: &str, count: usize, max: Option<usize>, span: Span) {
    if let Some(max) = max.filter(|&max| count > max) {
        ctx.diagnostic(
            format!("{block} block has too many lines ({count}). Maximum allowed is {max}."),
            span,
        );
    }
}

fn is_svelte_options(node: &TemplateNode<'_>) -> bool {
    matches!(node, TemplateNode::Element(element)
        if element.kind() == ElementKind::SvelteSpecial(SvelteSpecial::Options))
}

fn node_span(node: &TemplateNode<'_>) -> Span {
    match node {
        TemplateNode::Text(node) => node.span,
        TemplateNode::Element(node) => node.span,
        TemplateNode::MustacheTag(node) => node.span,
        TemplateNode::RawMustacheTag(node) => node.span,
        TemplateNode::DebugTag(node) => node.span,
        TemplateNode::ConstTag(node) => node.span,
        TemplateNode::DeclarationTag(node) => node.span,
        TemplateNode::RenderTag(node) => node.span,
        TemplateNode::Comment(node) => node.span,
        TemplateNode::IfBlock(node) => node.span,
        TemplateNode::EachBlock(node) => node.span,
        TemplateNode::AwaitBlock(node) => node.span,
        TemplateNode::KeyBlock(node) => node.span,
        TemplateNode::SnippetBlock(node) => node.span,
    }
}

/// Source lines, numbered from 0.
struct Lines<'s> {
    source: &'s str,
    starts: Vec<usize>,
}

impl<'s> Lines<'s> {
    fn new(source: &'s str) -> Self {
        let starts = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        Self { source, starts }
    }

    fn text(&self, line: usize) -> &'s str {
        let end = self
            .starts
            .get(line + 1)
            .map_or(self.source.len(), |end| end - 1);
        &self.source[self.starts[line]..end]
    }

    fn number(&self, offset: usize) -> usize {
        self.starts.partition_point(|&start| start <= offset) - 1
    }

    fn range(&self, span: Span) -> (usize, usize) {
        (
            self.number(span.start as usize),
            self.number(span.end as usize),
        )
    }

    /// Lines that hold nothing but one of `comments`.
    fn filled_by(&self, comments: &[Span]) -> FxHashSet<usize> {
        let mut filled = FxHashSet::default();
        for comment in comments {
            let (first, last) = self.range(*comment);
            let before = &self.source[self.starts[first]..comment.start as usize];
            let after =
                &self.source[comment.end as usize..self.starts[last] + self.text(last).len()];
            filled.extend((first..=last).filter(|&line| {
                (line > first || before.trim().is_empty())
                    && (line < last || after.trim().is_empty())
            }));
        }
        filled
    }
}

/// HTML comments and the JavaScript comments of scripts and template expressions.
fn collect_comments(ctx: &LintContext<'_>) -> Vec<Span> {
    let scripts = [
        (ctx.instance_semantic, ctx.instance_content_offset),
        (ctx.module_semantic, ctx.module_content_offset),
    ];
    let mut comments: Vec<Span> = scripts
        .into_iter()
        .filter_map(|(semantic, offset)| Some((semantic?, offset)))
        .flat_map(|(semantic, offset)| {
            let comments = semantic.comments().iter();
            comments.map(move |comment| comment.span.move_right(offset))
        })
        .collect();
    walk_template_nodes(&ctx.ast.html, &mut |node| {
        let expression_span = match node {
            TemplateNode::Comment(comment) => {
                comments.push(comment.span);
                return;
            }
            TemplateNode::Element(element) => {
                for meta in &element.attribute_meta {
                    let parts = meta.parts.iter().filter_map(|part| part.expression_span);
                    for span in meta.expression_span.into_iter().chain(parts) {
                        collect_expression_comments(ctx.source, span, &mut comments);
                    }
                }
                return;
            }
            TemplateNode::MustacheTag(tag) => tag.expression_span,
            TemplateNode::RawMustacheTag(tag) => tag.expression_span,
            TemplateNode::RenderTag(tag) => tag.expression_span,
            TemplateNode::IfBlock(block) => block.test_span,
            TemplateNode::EachBlock(block) => block.expression_span,
            TemplateNode::AwaitBlock(block) => block.expression_span,
            TemplateNode::KeyBlock(block) => block.expression_span,
            _ => return,
        };
        collect_expression_comments(ctx.source, expression_span, &mut comments);
    });
    comments
}

fn collect_expression_comments(source: &str, span: Span, comments: &mut Vec<Span>) {
    let text = span.source_text(source);
    let allocator = Allocator::default();
    let parsed = parse_template_expression(text, &allocator);
    let offset = "void (".len() as u32;
    comments.extend(
        parsed
            .program
            .comments
            .iter()
            .map(|comment| comment.span.move_left(offset).move_right(span.start)),
    );
}

/// Lines from `first` up to `end` where a CSS comment is and no other token starts.
fn css_comment_lines(lines: &Lines<'_>, first: usize, end: usize) -> FxHashSet<usize> {
    let mut comment_lines = FxHashSet::default();
    if first >= end {
        return comment_lines;
    }
    let start = lines.starts[first];
    // Upstream tokenizes SCSS as CSS here too, and ignores comments it can't tokenize.
    let tokens = postcss::tokenize(&lines.source[start..lines.starts[end]], Syntax::Css);
    let mut code_lines = FxHashSet::default();
    for token in tokens.unwrap_or_default() {
        let line = lines.number(start + token.start);
        match token.kind {
            TokenKind::Space => {}
            TokenKind::Comment => {
                comment_lines.extend(line..=lines.number(start + token.end - 1));
            }
            _ => {
                code_lines.insert(line);
            }
        }
    }
    comment_lines.retain(|line| !code_lines.contains(line));
    comment_lines
}
