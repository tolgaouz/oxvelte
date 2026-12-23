//! `svelte/first-attribute-linebreak` — enforce the location of first attribute.
//! 🔧 Fixable

use crate::ast::{Attribute, TemplateNode};
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use crate::parser::template::parse_tag_attributes;
use oxc::span::Span;

pub struct FirstAttributeLinebreak;

fn attr_span(attr: &Attribute) -> Span {
    match attr {
        Attribute::NormalAttribute { span, .. }
        | Attribute::Spread { span }
        | Attribute::Directive { span, .. } => *span,
    }
}

impl Rule for FirstAttributeLinebreak {
    fn name(&self) -> &'static str {
        "svelte/first-attribute-linebreak"
    }
    fn is_fixable(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let opts = ctx
            .config
            .options
            .as_ref()
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first());
        let get_mode = |key, default| {
            opts.and_then(|v| v.get(key))
                .and_then(|v| v.as_str())
                .unwrap_or(default)
                .to_string()
        };
        let multiline_mode = get_mode("multiline", "below");
        let singleline_mode = get_mode("singleline", "beside");
        let src = ctx.source;
        let ast = ctx.ast;
        let line_starts = build_line_starts(src);

        let mut check_tag = |attributes: &[Attribute], name_end: u32| {
            let (Some(first), Some(last)) = (attributes.first(), attributes.last()) else {
                return;
            };
            let first_span = attr_span(first);
            let first_line = line_number_at(&line_starts, first_span.start as usize);
            let last_line = line_number_at(&line_starts, attr_span(last).end as usize);
            let mode = if first_line == last_line {
                &singleline_mode
            } else {
                &multiline_mode
            };
            let on_new_line = line_number_at(&line_starts, name_end as usize) != first_line;
            let (message, replacement) = match mode.as_str() {
                "below" if !on_new_line => ("Expected a linebreak before this attribute.", "\n"),
                "beside" if on_new_line => ("Expected no linebreak before this attribute.", " "),
                _ => return,
            };
            ctx.diagnostic_with_fix(
                message,
                first_span,
                Fix {
                    span: Span::new(name_end, first_span.start),
                    replacement: replacement.to_string(),
                },
            );
        };

        let scripts = [&ast.module, &ast.instance].into_iter().flatten();
        for attrs_span in scripts
            .map(|script| script.attrs_span)
            .chain(ast.css.iter().map(|style| style.attrs_span))
        {
            check_tag(&parse_tag_attributes(src, attrs_span), attrs_span.start);
        }
        walk_template_nodes(&ast.html, &mut |node| {
            if let TemplateNode::Element(el) = node {
                check_tag(&el.attributes, el.name_span.end);
            }
        });
    }
}

fn build_line_starts(source: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(
            source
                .bytes()
                .enumerate()
                .filter(|(_, byte)| *byte == b'\n')
                .map(|(idx, _)| idx + 1),
        )
        .collect()
}

fn line_number_at(line_starts: &[usize], offset: usize) -> usize {
    line_starts
        .partition_point(|&start| start <= offset)
        .saturating_sub(1)
}
