//! `svelte/sort-attributes` — enforce attribute sorting order.
//! 🔧 Fixable

use super::name_pattern::NamePattern;
use crate::ast::{Attribute, DirectiveKind, TemplateNode};
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use crate::parser::template::parse_tag_attributes;
use oxc::span::Span;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

pub struct SortAttributes;

impl Rule for SortAttributes {
    fn name(&self) -> &'static str {
        "svelte/sort-attributes"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run(&self, ctx: &mut LintContext) {
        let Some(order) = Order::cached(ctx.config.options.as_ref()) else {
            return;
        };
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            if let TemplateNode::Element(el) = node {
                check(ctx, &order, &el.attributes);
            }
        });

        let ast = ctx.ast;
        let scripts = [&ast.module, &ast.instance].into_iter().flatten();
        for attrs_span in scripts
            .map(|script| script.attrs_span)
            .chain(ast.css.iter().map(|style| style.attrs_span))
        {
            let attributes = parse_tag_attributes(ctx.source, attrs_span);
            check(ctx, &order, &attributes);
        }
    }
}

/// An attribute's span and sort key. Spread attributes have no key.
type KeyedAttribute = (Span, Option<String>);

fn keyed(attribute: &Attribute) -> KeyedAttribute {
    match attribute {
        // The name of a `{ shorthand }` includes the whitespace around it.
        Attribute::NormalAttribute { name, span, .. } => (*span, Some(name.trim().to_string())),
        Attribute::Directive {
            kind,
            name,
            modifiers,
            span,
            ..
        } => {
            let mut key = format!("{}:{name}", directive_prefix(kind));
            if !matches!(kind, DirectiveKind::StyleDirective) {
                key.extend(modifiers.iter().map(|modifier| format!("|{modifier}")));
            }
            (*span, Some(key))
        }
        Attribute::Spread { span } => (*span, None),
    }
}

fn check(ctx: &mut LintContext, order: &Order, attributes: &[Attribute]) {
    let attributes: Vec<KeyedAttribute> = attributes.iter().map(keyed).collect();
    // Key and rank of each attribute the order applies to.
    let ranked: Vec<Option<(&str, usize)>> = attributes
        .iter()
        .map(|(_, key)| {
            let key = key.as_deref()?;
            Some((key, order.rank(key)?))
        })
        .collect();
    let mut sorted: Vec<usize> = Vec::new();
    for (index, current) in ranked.iter().enumerate() {
        let Some(current) = current else {
            continue;
        };
        let is_misplaced = |previous: &usize| {
            ranked[*previous].is_some_and(|previous| order.compare(previous, *current).is_gt())
        };
        let Some(previous) = sorted.iter().copied().find(is_misplaced) else {
            sorted.push(index);
            continue;
        };
        // Moving an attribute across a spread could change which value wins.
        let after_spread = attributes[..index]
            .iter()
            .rposition(|(_, key)| key.is_none())
            .map_or(0, |spread| spread + 1);
        let previous = if previous >= after_spread {
            Some(previous)
        } else {
            (after_spread..index).find(is_misplaced)
        };
        if let Some(previous) = previous {
            report(ctx, &attributes, index, previous);
        }
    }
}

fn report(ctx: &mut LintContext, attributes: &[KeyedAttribute], index: usize, previous: usize) {
    let key = |i: usize| attributes[i].1.as_deref().unwrap_or_default();
    let message = format!(
        "Attribute '{}' should go before '{}'.",
        key(index),
        key(previous)
    );
    // Rotate the attribute to the front, keeping the whitespace between attributes in place.
    let span = attributes[index].0;
    let mut replacement = span.source_text(ctx.source).to_string();
    for pair in attributes[previous..=index].windows(2) {
        let (moved, next) = (pair[0].0, pair[1].0);
        replacement.push_str(Span::new(moved.end, next.start).source_text(ctx.source));
        replacement.push_str(moved.source_text(ctx.source));
    }
    let fix = Fix {
        span: Span::new(attributes[previous].0.start, span.end),
        replacement,
    };
    ctx.diagnostic_with_fix(message, span, fix);
}

fn directive_prefix(kind: &DirectiveKind) -> &'static str {
    match kind {
        DirectiveKind::EventHandler => "on",
        DirectiveKind::Binding => "bind",
        DirectiveKind::Class => "class",
        DirectiveKind::StyleDirective => "style",
        DirectiveKind::Use => "use",
        DirectiveKind::Transition => "transition",
        DirectiveKind::In => "in",
        DirectiveKind::Out => "out",
        DirectiveKind::Animate => "animate",
        DirectiveKind::Let => "let",
    }
}

fn default_order() -> Value {
    json!([
        "this",
        "bind:this",
        "id",
        "name",
        "slot",
        { "match": "/^--/u", "sort": "alphabetical" },
        ["style", "/^style:/u"],
        "class",
        { "match": "/^class:/u", "sort": "alphabetical" },
        {
            "match": ["!/:/u", "!/^(?:this|id|name|style|class)$/u", "!/^--/u"],
            "sort": "alphabetical"
        },
        ["/^bind:/u", "!bind:this", "/^on:/u"],
        { "match": "/^use:/u", "sort": "alphabetical" },
        { "match": "/^transition:/u", "sort": "alphabetical" },
        { "match": "/^in:/u", "sort": "alphabetical" },
        { "match": "/^out:/u", "sort": "alphabetical" },
        { "match": "/^animate:/u", "sort": "alphabetical" },
        { "match": "/^let:/u", "sort": "alphabetical" }
    ])
}

/// The `order` option and its compiled form.
type CachedOrder = (Option<Value>, Option<Rc<Order>>);

struct Order(Vec<Group>);

struct Group {
    patterns: Vec<Pattern>,
    is_alphabetical: bool,
}

struct Pattern {
    is_negative: bool,
    matcher: NamePattern,
}

impl Order {
    /// Compiling the patterns is much slower than linting a file, so keep the last order.
    fn cached(options: Option<&Value>) -> Option<Rc<Self>> {
        thread_local! {
            static LAST: RefCell<Option<CachedOrder>> =
                const { RefCell::new(None) };
        }
        let order = options.and_then(|v| v.pointer("/0/order"));
        LAST.with_borrow_mut(|last| match last {
            Some((key, compiled)) if key.as_ref() == order => compiled.clone(),
            _ => {
                let compiled = match order {
                    Some(order) => Self::parse(order),
                    None => Self::parse(&default_order()),
                }
                .map(Rc::new);
                *last = Some((order.cloned(), compiled.clone()));
                compiled
            }
        })
    }

    /// `None` if a pattern isn't supported, since a partial order would report wrongly.
    fn parse(order: &Value) -> Option<Self> {
        let groups = order.as_array()?.iter().map(Group::parse);
        groups.collect::<Option<_>>().map(Self)
    }

    /// Position of the first group `key` belongs to.
    fn rank(&self, key: &str) -> Option<usize> {
        self.0.iter().position(|group| group.matches(key))
    }

    fn compare(&self, (a, rank_a): (&str, usize), (b, rank_b): (&str, usize)) -> Ordering {
        rank_a.cmp(&rank_b).then_with(|| {
            if self.0[rank_a].is_alphabetical {
                a.cmp(b)
            } else {
                Ordering::Equal
            }
        })
    }
}

impl Group {
    fn parse(option: &Value) -> Option<Self> {
        let patterns = option.get("match").unwrap_or(option);
        let patterns = match patterns {
            Value::Array(patterns) => patterns.iter().map(Pattern::parse).collect(),
            pattern => Pattern::parse(pattern).map(|pattern| vec![pattern]),
        };
        Some(Self {
            patterns: patterns?,
            is_alphabetical: option.get("sort").and_then(Value::as_str) == Some("alphabetical"),
        })
    }

    /// Later patterns override earlier ones. A leading negative pattern starts from "matches".
    fn matches(&self, key: &str) -> bool {
        let mut result = self.patterns.first().is_some_and(|p| p.is_negative);
        for pattern in &self.patterns {
            if result == pattern.is_negative && pattern.matcher.matches(key) {
                result = !result;
            }
        }
        result
    }
}

impl Pattern {
    fn parse(pattern: &Value) -> Option<Self> {
        let pattern = pattern.as_str()?;
        let positive = pattern.strip_prefix('!');
        Some(Self {
            is_negative: positive.is_some(),
            matcher: NamePattern::parse(positive.unwrap_or(pattern))?,
        })
    }
}
