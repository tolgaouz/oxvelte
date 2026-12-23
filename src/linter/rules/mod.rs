//! Lint rule implementations.
//!
//! Each rule is in its own submodule. This module provides:
//! - `all_rules()` — every implemented rule
//! - `recommended_rules()` — only rules marked ⭐

mod block_lang;
mod button_has_type;
mod html_self_closing;
mod infinite_reactive_loop;
mod max_lines_per_block;
mod no_add_event_listener;
mod no_at_const_tags;
mod no_at_debug_tags;
mod no_at_html_tags;
mod no_bind_value_on_checkable_inputs;
mod no_conflicting_module_names;
mod no_dom_manipulating;
mod no_dupe_else_if_blocks;
mod no_dupe_on_directives;
mod no_dupe_style_properties;
mod no_dupe_use_directives;
mod no_export_load_in_svelte_module_in_kit_pages;
mod no_extra_reactive_curlies;
mod no_ignored_unsubscribe;
mod no_immutable_reactive_statements;
mod no_inline_styles;
mod no_inner_declarations;
mod no_inspect;
mod no_nested_style_tag;
mod no_not_function_handler;
mod no_object_in_text_mustaches;
mod no_raw_special_elements;
mod no_reactive_functions;
mod no_reactive_literals;
mod no_reactive_reassign;
mod no_restricted_html_elements;
mod no_shorthand_style_property_overrides;
mod no_spaces_around_equal_signs_in_attribute;
mod no_store_async;
mod no_svelte_internal;
mod no_target_blank;
mod no_trailing_spaces;
mod no_unknown_style_directive_property;
mod no_unnecessary_state_wrap;
mod no_unused_props;
mod no_unused_svelte_ignore;
mod no_useless_children_snippet;
mod no_useless_mustaches;
mod prefer_attribute_interpolation;
mod prefer_class_directive;
mod prefer_derived_over_derived_by;
mod prefer_style_directive;
mod prefer_writable_derived;
mod require_each_key;
mod require_event_dispatcher_types;
mod require_optimized_style_attribute;
mod require_stores_init;
mod shorthand_attribute;
mod shorthand_directive;
mod spaced_html_comment;
mod attribute_parts;
pub(super) mod component_model;
mod css_selector;
mod dupe_directives;
mod style_declarations;
mod sveltekit;
mod name_pattern;
mod postcss;
mod reference_tracker;
mod resolved_pathname;
mod static_value;
mod store_types;
mod type_resolver;
mod style_attribute;
mod valid_each_key;

mod no_dynamic_slot_name;
mod no_goto_without_base;
mod no_navigation_without_base;

// New rules
mod comment_directive;
mod consistent_selector_style;
mod derived_has_same_inputs_outputs;
mod experimental_require_slot_types;
mod experimental_require_strict_events;
mod first_attribute_linebreak;
mod html_closing_bracket_new_line;
mod html_closing_bracket_spacing;
mod html_quotes;
mod max_attributes_per_line;
mod mustache_spacing;
mod no_navigation_without_resolve;
mod no_top_level_browser_globals;
mod no_unused_class_name;
mod prefer_const;
mod prefer_destructured_store_props;
mod prefer_svelte_reactivity;
mod require_event_prefix;
mod require_store_callbacks_use_set_param;
mod require_store_reactive_access;
mod sort_attributes;
mod system;
mod valid_compile;
mod valid_prop_names_in_kit_pages;
mod valid_style_parse;

use super::Rule;

/// Return all implemented lint rules.
pub fn all_rules() -> Vec<Box<dyn Rule>> {
    vec![
        Box::new(no_at_html_tags::NoAtHtmlTags),
        Box::new(no_at_debug_tags::NoAtDebugTags),
        Box::new(no_dupe_else_if_blocks::NoDupeElseIfBlocks),
        Box::new(no_dupe_style_properties::NoDupeStyleProperties),
        Box::new(no_dupe_use_directives::NoDupeUseDirectives),
        Box::new(no_dupe_on_directives::NoDupeOnDirectives),
        Box::new(require_each_key::RequireEachKey),
        Box::new(no_object_in_text_mustaches::NoObjectInTextMustaches),
        Box::new(no_useless_mustaches::NoUselessMustaches),
        Box::new(no_target_blank::NoTargetBlank),
        Box::new(button_has_type::ButtonHasType),
        Box::new(no_raw_special_elements::NoRawSpecialElements),
        Box::new(no_inspect::NoInspect),
        Box::new(no_svelte_internal::NoSvelteInternal),
        Box::new(no_inline_styles::NoInlineStyles),
        Box::new(valid_each_key::ValidEachKey),
        Box::new(no_not_function_handler::NoNotFunctionHandler),
        Box::new(no_ignored_unsubscribe::NoIgnoredUnsubscribe),
        Box::new(no_inner_declarations::NoInnerDeclarations),
        Box::new(spaced_html_comment::SpacedHtmlComment),
        Box::new(no_trailing_spaces::NoTrailingSpaces),
        Box::new(require_event_dispatcher_types::RequireEventDispatcherTypes),
        Box::new(no_unused_svelte_ignore::NoUnusedSvelteIgnore),
        Box::new(html_self_closing::HtmlSelfClosing),
        Box::new(no_unknown_style_directive_property::NoUnknownStyleDirectiveProperty),
        Box::new(no_shorthand_style_property_overrides::NoShorthandStylePropertyOverrides),
        Box::new(shorthand_attribute::ShorthandAttribute),
        Box::new(shorthand_directive::ShorthandDirective),
        Box::new(no_reactive_literals::NoReactiveLiterals),
        Box::new(no_reactive_functions::NoReactiveFunctions),
        Box::new(no_useless_children_snippet::NoUselessChildrenSnippet),
        Box::new(no_immutable_reactive_statements::NoImmutableReactiveStatements),
        Box::new(no_dom_manipulating::NoDomManipulating),
        Box::new(no_reactive_reassign::NoReactiveReassign),
        Box::new(no_store_async::NoStoreAsync),
        Box::new(prefer_class_directive::PreferClassDirective),
        Box::new(
            no_export_load_in_svelte_module_in_kit_pages::NoExportLoadInSvelteModuleInKitPages,
        ),
        Box::new(infinite_reactive_loop::InfiniteReactiveLoop),
        Box::new(no_unnecessary_state_wrap::NoUnnecessaryStateWrap),
        Box::new(no_unused_props::NoUnusedProps),
        Box::new(prefer_writable_derived::PreferWritableDerived),
        Box::new(require_stores_init::RequireStoresInit),
        Box::new(no_add_event_listener::NoAddEventListener),
        Box::new(block_lang::BlockLang),
        Box::new(max_lines_per_block::MaxLinesPerBlock),
        Box::new(require_optimized_style_attribute::RequireOptimizedStyleAttribute),
        Box::new(prefer_style_directive::PreferStyleDirective),
        Box::new(no_spaces_around_equal_signs_in_attribute::NoSpacesAroundEqualSignsInAttribute),
        Box::new(no_restricted_html_elements::NoRestrictedHtmlElements),
        Box::new(no_extra_reactive_curlies::NoExtraReactiveCurlies),
        // New rules
        Box::new(no_top_level_browser_globals::NoTopLevelBrowserGlobals),
        Box::new(prefer_svelte_reactivity::PreferSvelteReactivity),
        Box::new(require_store_callbacks_use_set_param::RequireStoreCallbacksUseSetParam),
        Box::new(require_store_reactive_access::RequireStoreReactiveAccess),
        Box::new(valid_compile::ValidCompile),
        Box::new(valid_style_parse::ValidStyleParse),
        Box::new(no_unused_class_name::NoUnusedClassName),
        Box::new(prefer_const::PreferConst),
        Box::new(prefer_destructured_store_props::PreferDestructuredStoreProps),
        Box::new(consistent_selector_style::ConsistentSelectorStyle),
        Box::new(derived_has_same_inputs_outputs::DerivedHasSameInputsOutputs),
        Box::new(first_attribute_linebreak::FirstAttributeLinebreak),
        Box::new(html_closing_bracket_new_line::HtmlClosingBracketNewLine),
        Box::new(html_closing_bracket_spacing::HtmlClosingBracketSpacing),
        Box::new(html_quotes::HtmlQuotes),
        Box::new(max_attributes_per_line::MaxAttributesPerLine),
        Box::new(mustache_spacing::MustacheSpacing),
        Box::new(sort_attributes::SortAttributes),
        Box::new(require_event_prefix::RequireEventPrefix),
        Box::new(valid_prop_names_in_kit_pages::ValidPropNamesInKitPages),
        Box::new(no_navigation_without_resolve::NoNavigationWithoutResolve),
        Box::new(experimental_require_slot_types::ExperimentalRequireSlotTypes),
        Box::new(experimental_require_strict_events::ExperimentalRequireStrictEvents),
        Box::new(comment_directive::CommentDirective),
        Box::new(system::System),
        Box::new(no_dynamic_slot_name::NoDynamicSlotName),
        Box::new(no_goto_without_base::NoGotoWithoutBase),
        Box::new(no_navigation_without_base::NoNavigationWithoutBase),
        Box::new(no_nested_style_tag::NoNestedStyleTag),
        Box::new(prefer_derived_over_derived_by::PreferDerivedOverDerivedBy),
        Box::new(no_at_const_tags::NoAtConstTags),
        Box::new(no_bind_value_on_checkable_inputs::NoBindValueOnCheckableInputs),
        Box::new(no_conflicting_module_names::NoConflictingModuleNames),
        Box::new(prefer_attribute_interpolation::PreferAttributeInterpolation),
    ]
}

/// Rules eslint-plugin-svelte has deprecated. `--all-rules` leaves them out, but a
/// config can still turn them on.
pub fn is_deprecated(rule_name: &str) -> bool {
    matches!(
        rule_name,
        "svelte/no-dynamic-slot-name"
            | "svelte/no-goto-without-base"
            | "svelte/no-navigation-without-base"
    )
}

/// Return only recommended (⭐) rules.
pub fn recommended_rules() -> Vec<Box<dyn Rule>> {
    all_rules()
        .into_iter()
        .filter(|r| r.is_recommended())
        .collect()
}

/// Whether a variable is declared with `const`, `let`, `var` or `using`.
fn declaration_kind(
    semantic: &oxc::semantic::Semantic<'_>,
    declarator: &oxc::ast::ast::VariableDeclarator<'_>,
) -> Option<oxc::ast::ast::VariableDeclarationKind> {
    match semantic.nodes().parent_kind(declarator.node_id.get()) {
        oxc::ast::AstKind::VariableDeclaration(declaration) => Some(declaration.kind),
        _ => None,
    }
}
