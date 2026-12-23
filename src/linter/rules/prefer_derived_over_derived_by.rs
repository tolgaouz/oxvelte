//! `svelte/prefer-derived-over-derived-by` — disallow `$derived.by()` when `$derived()` is enough.
//! 🔧 Fixable

use crate::ast::TemplateNode;
use crate::linter::{walk_template_nodes, Fix, LintContext, Rule};
use oxc::allocator::Allocator;
use oxc::ast::ast::{
    ArrowFunctionExpression, CallExpression, Comment, Expression, Function, FunctionBody,
    IdentifierReference, NewTarget, Program, Statement, TSType, TSTypeAnnotation, ThisExpression,
};
use oxc::ast_visit::{walk, Visit};
use oxc::parser::Parser;
use oxc::span::{GetSpan, SourceType, Span};
use oxc::syntax::scope::ScopeFlags;

pub struct PreferDerivedOverDerivedBy;

const MESSAGE: &str =
    "Unnecessary use of `$derived.by()`. Use `$derived()` directly for simple expressions.";

impl Rule for PreferDerivedOverDerivedBy {
    fn name(&self) -> &'static str {
        "svelte/prefer-derived-over-derived-by"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn applies_to_svelte_scripts(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        if ctx.runes_explicit_false
            || (!ctx.svelte_version.is_unknown() && !ctx.svelte_version.includes_major(5))
        {
            return;
        }

        let mut findings = Vec::new();
        for (semantic, offset) in [
            (ctx.module_semantic, ctx.module_content_offset),
            (ctx.instance_semantic, ctx.instance_content_offset),
        ] {
            if let Some(semantic) = semantic {
                let program = semantic.nodes().program();
                collect(program, semantic.source_text(), offset, &mut findings);
            }
        }
        walk_template_nodes(&ctx.ast.html, &mut |node| {
            let TemplateNode::DeclarationTag(tag) = node else {
                return;
            };
            let allocator = Allocator::default();
            let parsed = Parser::new(&allocator, &tag.declaration, SourceType::ts()).parse();
            collect(
                &parsed.program,
                &tag.declaration,
                tag.declaration_span.start,
                &mut findings,
            );
        });

        for (span, fix) in findings {
            match fix {
                Some(fix) => ctx.diagnostic_with_fix(MESSAGE, span, fix),
                None => ctx.diagnostic(MESSAGE, span),
            }
        }
    }
}

type Finding = (Span, Option<Fix>);

fn collect(program: &Program<'_>, source: &str, offset: u32, findings: &mut Vec<Finding>) {
    let mut collector = Collector {
        source,
        comments: &program.comments,
        findings: Vec::new(),
    };
    collector.visit_program(program);
    findings.extend(collector.findings.into_iter().map(|(span, fix)| {
        let fix = fix.map(|fix| Fix {
            span: fix.span.move_right(offset),
            replacement: fix.replacement,
        });
        (span.move_right(offset), fix)
    }));
}

struct Collector<'s, 'c> {
    source: &'s str,
    comments: &'c [Comment],
    findings: Vec<Finding>,
}

impl<'a> Visit<'a> for Collector<'_, '_> {
    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if let Some(callback) = Callback::from_call(call) {
            let fix = self.fix(call, &callback);
            self.findings.push((call.span, fix));
        }
        walk::walk_call_expression(self, call);
    }
}

/// The function passed to `$derived.by()`, when all it does is return an expression.
struct Callback<'b, 'a> {
    kind: CallbackKind<'b, 'a>,
    returned: &'b Expression<'a>,
    /// `Some` for a block body, with the span of its `return` statement.
    return_statement: Option<Span>,
}

enum CallbackKind<'b, 'a> {
    Arrow(&'b ArrowFunctionExpression<'a>),
    Function(&'b Function<'a>),
}

impl<'b, 'a> Callback<'b, 'a> {
    fn from_call(call: &'b CallExpression<'a>) -> Option<Self> {
        let Expression::StaticMemberExpression(callee) = &call.callee else {
            return None;
        };
        if callee.property.name != "by"
            || !matches!(&callee.object, Expression::Identifier(id) if id.name == "$derived")
        {
            return None;
        }
        let [argument] = call.arguments.as_slice() else {
            return None;
        };
        let argument = argument.as_expression()?.without_parentheses();
        match argument {
            Expression::ArrowFunctionExpression(arrow) => {
                if arrow.r#async || !arrow.params.is_empty() {
                    return None;
                }
                let kind = CallbackKind::Arrow(arrow);
                match arrow.get_expression() {
                    Some(returned) => Some(Self {
                        kind,
                        returned,
                        return_statement: None,
                    }),
                    None => Self::from_block(kind, arrow.get_function_body()?),
                }
            }
            Expression::FunctionExpression(function) => {
                if function.r#async || function.generator || !function.params.is_empty() {
                    return None;
                }
                Self::from_block(CallbackKind::Function(function), function.body.as_ref()?)
            }
            _ => None,
        }
    }

    fn from_block(kind: CallbackKind<'b, 'a>, body: &'b FunctionBody<'a>) -> Option<Self> {
        if !body.directives.is_empty() {
            return None;
        }
        let [Statement::ReturnStatement(statement)] = body.statements.as_slice() else {
            return None;
        };
        Some(Self {
            kind,
            returned: statement.argument.as_ref()?,
            return_statement: Some(statement.span),
        })
    }

    fn span(&self) -> Span {
        match self.kind {
            CallbackKind::Arrow(arrow) => arrow.span,
            CallbackKind::Function(function) => function.span,
        }
    }

    fn return_type(&self) -> Option<&'b TSTypeAnnotation<'a>> {
        match self.kind {
            CallbackKind::Arrow(arrow) => arrow.return_type.as_deref(),
            CallbackKind::Function(function) => function.return_type.as_deref(),
        }
    }

    fn has_type_parameters(&self) -> bool {
        match self.kind {
            CallbackKind::Arrow(arrow) => arrow.type_parameters.is_some(),
            CallbackKind::Function(function) => function.type_parameters.is_some(),
        }
    }

    /// `$derived()` has no function around the expression, so `this`, `arguments`,
    /// `new.target` and the function's own name would change meaning.
    fn uses_own_bindings(&self) -> bool {
        let CallbackKind::Function(function) = self.kind else {
            return false;
        };
        let mut visitor = OwnBindings {
            function_name: function.id.as_ref().map(|id| id.name.to_string()),
            nested_functions: 0,
            found: false,
        };
        visitor.visit_expression(self.returned);
        visitor.found
    }
}

impl Collector<'_, '_> {
    fn fix(&self, call: &CallExpression<'_>, callback: &Callback<'_, '_>) -> Option<Fix> {
        let source = self.source;
        let return_type = callback.return_type().map(|t| t.type_annotation.span());
        let type_arguments = call.type_arguments.as_ref().map(|t| t.span);
        let is_type_predicate = callback
            .return_type()
            .is_some_and(|t| matches!(t.type_annotation, TSType::TSTypePredicate(_)));
        // `$derived()` has room for a single type and none for type parameters.
        let types_conflict = matches!(
            (type_arguments, return_type),
            (Some(arguments), Some(returned))
                if arguments.source_text(source) != format!("<{}>", returned.source_text(source))
        );
        if callback.has_type_parameters()
            || is_type_predicate
            || types_conflict
            || callback.uses_own_bindings()
        {
            return None;
        }

        let function = callback.span();
        let (kept_start, kept_end) = match callback.return_statement {
            Some(statement) => (
                self.skip_whitespace(statement.start + "return".len() as u32),
                callback.returned.span().end,
            ),
            None => (
                self.skip_whitespace(self.arrow_end(callback)?),
                function.end,
            ),
        };

        let Expression::StaticMemberExpression(callee) = &call.callee else {
            return None;
        };
        let object_end = callee.object.span().end;
        let kept_type = return_type.filter(|_| type_arguments.is_none());
        let removed = [
            Span::new(object_end, callee.span.end),
            Span::new(function.start, kept_start),
            Span::new(kept_end, function.end),
        ];
        let loses_comment = self.comments.iter().any(|comment| {
            !kept_type.is_some_and(|kept| kept.contains_inclusive(comment.span))
                && removed
                    .iter()
                    .any(|range| range.contains_inclusive(comment.span))
        });
        if loses_comment {
            return None;
        }

        // `$derived(a, b)` would turn a sequence into two arguments.
        let (open, close) = match callback.returned {
            Expression::SequenceExpression(_) if callback.return_statement.is_some() => ("(", ")"),
            _ => ("", ""),
        };
        let type_text = kept_type
            .map(|kept| format!("<{}>", kept.source_text(source)))
            .unwrap_or_default();
        Some(Fix {
            span: Span::new(object_end, function.end),
            replacement: format!(
                "{type_text}{}{open}{}{close}",
                Span::new(callee.span.end, function.start).source_text(source),
                Span::new(kept_start, kept_end).source_text(source),
            ),
        })
    }

    fn skip_whitespace(&self, from: u32) -> u32 {
        let rest = &self.source[from as usize..];
        from + (rest.len() - rest.trim_start().len()) as u32
    }

    /// End of the arrow function's `=>`.
    fn arrow_end(&self, callback: &Callback<'_, '_>) -> Option<u32> {
        let CallbackKind::Arrow(arrow) = callback.kind else {
            return None;
        };
        let mut pos = arrow
            .return_type
            .as_ref()
            .map_or(arrow.params.span.end, |t| t.span.end);
        loop {
            pos = self.skip_whitespace(pos);
            match self.comments.iter().find(|c| c.span.start == pos) {
                Some(comment) => pos = comment.span.end,
                None => break,
            }
        }
        self.source[pos as usize..]
            .starts_with("=>")
            .then_some(pos + 2)
    }
}

struct OwnBindings {
    function_name: Option<String>,
    /// Nested functions have their own `this`, `arguments` and `new.target`.
    nested_functions: usize,
    found: bool,
}

impl<'a> Visit<'a> for OwnBindings {
    fn visit_function(&mut self, function: &Function<'a>, flags: ScopeFlags) {
        self.nested_functions += 1;
        walk::walk_function(self, function, flags);
        self.nested_functions -= 1;
    }

    fn visit_this_expression(&mut self, _: &ThisExpression) {
        self.found |= self.nested_functions == 0;
    }

    fn visit_new_target(&mut self, _: &NewTarget) {
        self.found |= self.nested_functions == 0;
    }

    fn visit_identifier_reference(&mut self, id: &IdentifierReference<'a>) {
        self.found |= self.nested_functions == 0 && id.name == "arguments";
        self.found |= self.function_name.as_deref() == Some(id.name.as_str());
    }
}
