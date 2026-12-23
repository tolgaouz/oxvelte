//! Svelte linter. Runs lint rules on a parsed `SvelteAst`.

pub(crate) mod component_program;
pub mod rules;

use crate::ast::*;
use component_program::ComponentProgram;
use oxc::allocator::Allocator;
use oxc::span::Span;
use rules::component_model::ComponentModel;
use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};

/// oxc only keeps the node list, which rules walk, when asked to.
pub(crate) fn semantic_builder<'a>() -> oxc::semantic::SemanticBuilder<'a> {
    oxc::semantic::SemanticBuilder::new().with_build_nodes(true)
}

/// A lint diagnostic.
#[derive(Debug, Clone)]
pub struct LintDiagnostic {
    pub rule_name: &'static str,
    pub message: String,
    pub span: Span,
    pub fix: Option<Fix>,
}

/// An auto-fix: replace a span of source text.
#[derive(Debug, Clone)]
pub struct Fix {
    pub span: Span,
    pub replacement: String,
}

/// Apply the fixes attached to `diagnostics` in one pass.
///
/// Like ESLint, fixes run in source order and a fix that touches or overlaps an
/// already applied one is skipped. Lint the result again to pick those up.
pub fn apply_fixes(source: &str, diagnostics: &[LintDiagnostic]) -> String {
    let mut fixes: Vec<&Fix> = diagnostics.iter().filter_map(|d| d.fix.as_ref()).collect();
    fixes.sort_by_key(|fix| (fix.span.start, fix.span.end));

    let mut output = String::with_capacity(source.len());
    let mut last_end: Option<usize> = None;
    for fix in fixes {
        let (start, end) = (fix.span.start as usize, fix.span.end as usize);
        if last_end.is_some_and(|last| start <= last) {
            continue;
        }
        output.push_str(&source[last_end.unwrap_or(0)..start]);
        output.push_str(&fix.replacement);
        last_end = Some(end);
    }
    output.push_str(&source[last_end.unwrap_or(0)..]);
    output
}

/// Rule configuration loaded from config files.
#[derive(Debug, Clone, Default)]
pub struct RuleConfig {
    /// Raw JSON options from the config file
    pub options: Option<serde_json::Value>,
    /// Parsed settings
    pub settings: Option<serde_json::Value>,
}

/// Svelte package version information resolved for the file being linted.
#[derive(Debug, Clone, Default)]
pub struct SvelteVersionInfo {
    dependency_ranges: Vec<String>,
}

impl SvelteVersionInfo {
    pub fn includes_major(&self, major: u8) -> bool {
        self.dependency_ranges
            .iter()
            .any(|range| npm_range_may_include_major(range, major))
    }

    /// Whether any declared range can resolve to `major.minor` or a later minor
    /// of the same major.
    pub fn may_include(&self, major: u8, minor: u32) -> bool {
        self.dependency_ranges
            .iter()
            .flat_map(|range| range.split("||"))
            .any(|range| {
                npm_range_segment_may_include_major(range, major)
                    && pinned_minor(range).is_none_or(|pinned| pinned >= minor)
            })
    }

    pub fn is_unknown(&self) -> bool {
        self.dependency_ranges.is_empty()
    }
}

/// Context provided to lint rules during execution.
pub struct LintContext<'a> {
    pub ast: &'a SvelteAst<'a>,
    pub source: &'a str,
    pub config: RuleConfig,
    /// Path to the file being linted (for cross-file resolution)
    pub file_path: Option<String>,
    /// True when linting a `.svelte.js` or `.svelte.ts` module (not a `.svelte` component).
    pub is_svelte_module: bool,
    /// Pre-parsed JS/TS semantic model for the instance `<script>` block.
    /// `None` if there is no instance script or it failed to parse.
    pub instance_semantic: Option<&'a oxc::semantic::Semantic<'a>>,
    /// Pre-parsed JS/TS semantic model for the module (`<script module>`) block.
    pub module_semantic: Option<&'a oxc::semantic::Semantic<'a>>,
    /// Byte offset in `source` where the instance script's content starts
    /// (i.e. just after the `<script ...>` open tag's `>`). 0 if no instance.
    pub instance_content_offset: u32,
    /// Byte offset in `source` where the module script's content starts.
    pub module_content_offset: u32,
    /// Whether the file is in runes mode, decided like `svelte-eslint-parser` and
    /// the compiler: `.svelte.js` modules always are, `<svelte:options runes>`
    /// wins for components, and otherwise a rune reference or a top-level `await`
    /// turns it on. Upstream's `runes: [false, 'undetermined']` rules skip files
    /// where this is `true`, and `[true, 'undetermined']` rules need it.
    pub is_runes: bool,
    /// True when the root `<svelte:options>` explicitly sets `runes={false}`.
    /// This is distinct from the undetermined state, because some vendor rules
    /// run for `runes: [true, 'undetermined']` but not explicit false.
    pub runes_explicit_false: bool,
    /// Svelte package version/range found in the nearest `package.json` that
    /// declares a `svelte` dependency. This is the shared signal for upstream
    /// `meta.conditions.svelteVersions` style gates.
    pub svelte_version: SvelteVersionInfo,
    allocator: Option<&'a Allocator>,
    component_program: OnceCell<Option<Rc<ComponentProgram<'a>>>>,
    component_model: OnceCell<Option<Rc<ComponentModel<'a>>>>,
    diagnostics: Vec<LintDiagnostic>,
    current_rule: &'static str,
}

impl<'a> LintContext<'a> {
    pub fn new(ast: &'a SvelteAst<'a>, source: &'a str) -> Self {
        Self::with_config(ast, source, RuleConfig::default())
    }

    pub fn with_config(ast: &'a SvelteAst<'a>, source: &'a str, config: RuleConfig) -> Self {
        Self {
            ast,
            source,
            config,
            file_path: None,
            is_svelte_module: false,
            instance_semantic: None,
            module_semantic: None,
            instance_content_offset: 0,
            module_content_offset: 0,
            is_runes: false,
            runes_explicit_false: false,
            svelte_version: SvelteVersionInfo::default(),
            allocator: None,
            component_program: OnceCell::new(),
            component_model: OnceCell::new(),
            diagnostics: Vec::new(),
            current_rule: "",
        }
    }

    /// The scripts and template as one program with one semantic model. Built on
    /// first use and shared by all rules. `None` when a script doesn't parse.
    pub(crate) fn component_program(&self) -> Option<Rc<ComponentProgram<'a>>> {
        self.component_program
            .get_or_init(|| {
                ComponentProgram::parse(self.allocator?, self.ast, self.source).map(Rc::new)
            })
            .clone()
    }

    /// Semantic model for the "primary" script in the current lint mode.
    /// For a normal component lint, returns the instance script's semantic.
    /// For a `.svelte.js/.ts` module lint (`is_svelte_module`), returns the instance
    /// script's semantic (we stash the file's content in `instance` for module lints).
    pub fn primary_semantic(&self) -> Option<&'a oxc::semantic::Semantic<'a>> {
        self.instance_semantic
    }

    /// Content offset paired with `primary_semantic`.
    pub fn primary_content_offset(&self) -> u32 {
        self.instance_content_offset
    }

    /// Like [`Self::component_program`], for rules that need `$:` variables,
    /// `$store` references or the place a template expression is used in.
    pub(crate) fn component_model(&self) -> Option<Rc<ComponentModel<'a>>> {
        self.component_model
            .get_or_init(|| {
                ComponentModel::build(
                    self.ast,
                    self.source,
                    self.allocator?,
                    self.instance_semantic,
                    self.module_semantic,
                    self.runes_explicit_false,
                )
                .map(Rc::new)
            })
            .clone()
    }

    #[inline]
    pub fn diagnostic(&mut self, message: impl Into<String>, span: Span) {
        self.diagnostics.push(LintDiagnostic {
            rule_name: self.current_rule,
            message: message.into(),
            span,
            fix: None,
        });
    }

    pub fn diagnostic_with_fix(&mut self, message: impl Into<String>, span: Span, fix: Fix) {
        self.diagnostics.push(LintDiagnostic {
            rule_name: self.current_rule,
            message: message.into(),
            span,
            fix: Some(fix),
        });
    }

    #[inline]
    fn set_rule(&mut self, name: &'static str) {
        self.current_rule = name;
    }
    pub fn into_diagnostics(self) -> Vec<LintDiagnostic> {
        self.diagnostics
    }
}

/// The trait all lint rules implement.
pub trait Rule: Send + Sync {
    fn name(&self) -> &'static str;
    fn is_recommended(&self) -> bool {
        false
    }
    fn is_fixable(&self) -> bool {
        false
    }
    /// Whether this rule can apply to plain .js/.ts files (not just .svelte).
    fn applies_to_scripts(&self) -> bool {
        false
    }
    /// Whether this rule can apply to .svelte.js/.svelte.ts modules.
    fn applies_to_svelte_scripts(&self) -> bool {
        false
    }
    fn run(&self, ctx: &mut LintContext);
}

/// The linter: holds rules and runs them on parsed files.
pub struct Linter {
    rules: Vec<Box<dyn Rule>>,
    has_script_rules: bool,
    runes: Option<bool>,
}

enum RuleConfigSource<'a> {
    Fixed(RuleConfig),
    Project(&'a crate::config::OxvelteConfig),
}

impl RuleConfigSource<'_> {
    fn for_rule(&self, rule_name: &str) -> RuleConfig {
        match self {
            Self::Fixed(config) => config.clone(),
            Self::Project(config) => config.rule_config(rule_name),
        }
    }
}

impl Linter {
    pub fn recommended() -> Self {
        let rules = rules::recommended_rules();
        let has_script_rules = rules.iter().any(|r| r.applies_to_scripts());
        Self {
            rules,
            has_script_rules,
            runes: None,
        }
    }
    pub fn all() -> Self {
        let rules = rules::all_rules();
        let has_script_rules = rules.iter().any(|r| r.applies_to_scripts());
        Self {
            rules,
            has_script_rules,
            runes: None,
        }
    }

    /// Force runes mode on or off for components, like the `svelteFeatures.runes`
    /// option of `svelte-eslint-parser`. It wins over `<svelte:options>`.
    pub fn with_runes(mut self, runes: Option<bool>) -> Self {
        self.runes = runes;
        self
    }

    /// Rules a project runs: the recommended set, or every active rule with
    /// `all_rules`, adjusted by what the config turns on or off.
    pub fn for_config(config: &crate::config::OxvelteConfig, all_rules: bool) -> Self {
        let mut linter = Self::all();
        linter.rules.retain(|rule| {
            let name = rule.name();
            let on_by_default = if all_rules {
                !rules::is_deprecated(name)
            } else {
                rule.is_recommended()
            };
            !config.is_rule_off(name) && (on_by_default || config.is_rule_on(name))
        });
        linter.has_script_rules = linter.rules.iter().any(|r| r.applies_to_scripts());
        linter
    }

    pub fn with_custom_rules(mut self, rules: Vec<Box<dyn Rule>>) -> Self {
        self.has_script_rules =
            self.has_script_rules || rules.iter().any(|r| r.applies_to_scripts());
        self.rules.extend(rules);
        self
    }

    pub fn rules(&self) -> &[Box<dyn Rule>] {
        &self.rules
    }

    pub fn lint<'a>(&self, ast: &'a SvelteAst<'a>, source: &'a str) -> Vec<LintDiagnostic> {
        self.lint_impl(
            ast,
            source,
            RuleConfigSource::Fixed(RuleConfig::default()),
            None,
            ScriptMode::Full,
            /*is_svelte_module*/ false,
        )
    }

    /// Lint a plain JS/TS file. Only runs rules marked with `applies_to_scripts`.
    /// Wraps the source in a synthetic SvelteAst with the content as an instance script.
    pub fn lint_script(&self, source: &str) -> Vec<LintDiagnostic> {
        self.lint_synthetic_script(
            source,
            false,
            RuleConfigSource::Fixed(RuleConfig::default()),
            None,
            ScriptMode::ScriptOnly,
            false,
        )
    }

    pub fn lint_script_with_project_config(
        &self,
        source: &str,
        config: &crate::config::OxvelteConfig,
    ) -> Vec<LintDiagnostic> {
        self.lint_synthetic_script(
            source,
            false,
            RuleConfigSource::Project(config),
            None,
            ScriptMode::ScriptOnly,
            false,
        )
    }

    pub fn lint_script_with_project_config_and_path(
        &self,
        source: &str,
        config: &crate::config::OxvelteConfig,
        file_path: &str,
    ) -> Vec<LintDiagnostic> {
        let is_ts = is_ts_like_path(file_path);
        self.lint_synthetic_script(
            source,
            is_ts,
            RuleConfigSource::Project(config),
            Some(file_path.to_string()),
            ScriptMode::ScriptOnly,
            false,
        )
    }

    pub fn lint_script_with_config_and_path(
        &self,
        source: &str,
        config: RuleConfig,
        file_path: &str,
    ) -> Vec<LintDiagnostic> {
        let is_ts = is_ts_like_path(file_path);
        self.lint_synthetic_script(
            source,
            is_ts,
            RuleConfigSource::Fixed(config),
            Some(file_path.to_string()),
            ScriptMode::ScriptOnly,
            false,
        )
    }

    /// Lint a `.svelte.js` or `.svelte.ts` module. Runs rules marked with
    /// `applies_to_scripts` or `applies_to_svelte_scripts`.
    pub fn lint_svelte_script(&self, source: &str, is_ts: bool) -> Vec<LintDiagnostic> {
        self.lint_synthetic_script(
            source,
            is_ts,
            RuleConfigSource::Fixed(RuleConfig::default()),
            None,
            ScriptMode::SvelteModule,
            true,
        )
    }

    pub fn lint_svelte_script_with_project_config(
        &self,
        source: &str,
        is_ts: bool,
        config: &crate::config::OxvelteConfig,
    ) -> Vec<LintDiagnostic> {
        self.lint_synthetic_script(
            source,
            is_ts,
            RuleConfigSource::Project(config),
            None,
            ScriptMode::SvelteModule,
            true,
        )
    }

    pub fn lint_svelte_script_with_project_config_and_path(
        &self,
        source: &str,
        is_ts: bool,
        config: &crate::config::OxvelteConfig,
        file_path: &str,
    ) -> Vec<LintDiagnostic> {
        self.lint_synthetic_script(
            source,
            is_ts,
            RuleConfigSource::Project(config),
            Some(file_path.to_string()),
            ScriptMode::SvelteModule,
            true,
        )
    }

    pub fn lint_svelte_script_with_config_and_path(
        &self,
        source: &str,
        is_ts: bool,
        config: RuleConfig,
        file_path: &str,
    ) -> Vec<LintDiagnostic> {
        self.lint_synthetic_script(
            source,
            is_ts,
            RuleConfigSource::Fixed(config),
            Some(file_path.to_string()),
            ScriptMode::SvelteModule,
            true,
        )
    }

    fn lint_synthetic_script(
        &self,
        source: &str,
        is_ts: bool,
        config: RuleConfigSource<'_>,
        file_path: Option<String>,
        script_mode: ScriptMode,
        is_svelte_module: bool,
    ) -> Vec<LintDiagnostic> {
        if matches!(script_mode, ScriptMode::ScriptOnly) && !self.has_script_rules {
            return vec![];
        }
        use std::marker::PhantomData;
        let ast = SvelteAst {
            html: Fragment {
                nodes: vec![],
                span: oxc::span::Span::new(0, 0),
                template_tag_spans: Vec::new(),
                _phantom: PhantomData,
            },
            instance: Some(Script {
                content: source.to_string(),
                module: false,
                lang: if is_ts { Some("ts".to_string()) } else { None },
                strict_events: false,
                has_generics: false,
                span: oxc::span::Span::new(0, source.len() as u32),
                attrs_span: oxc::span::Span::new(0, 0),
                content_span: oxc::span::Span::new(0, source.len() as u32),
            }),
            module: None,
            css: None,
            _phantom: PhantomData,
        };
        self.lint_impl(
            &ast,
            source,
            config,
            file_path,
            script_mode,
            is_svelte_module,
        )
    }

    pub fn lint_with_config<'a>(
        &self,
        ast: &'a SvelteAst<'a>,
        source: &'a str,
        config: RuleConfig,
    ) -> Vec<LintDiagnostic> {
        self.lint_impl(
            ast,
            source,
            RuleConfigSource::Fixed(config),
            None,
            ScriptMode::Full,
            false,
        )
    }

    pub fn lint_with_project_config<'a>(
        &self,
        ast: &'a SvelteAst<'a>,
        source: &'a str,
        config: &crate::config::OxvelteConfig,
    ) -> Vec<LintDiagnostic> {
        self.lint_impl(
            ast,
            source,
            RuleConfigSource::Project(config),
            None,
            ScriptMode::Full,
            false,
        )
    }

    pub fn lint_with_config_and_path<'a>(
        &self,
        ast: &'a SvelteAst<'a>,
        source: &'a str,
        config: RuleConfig,
        file_path: &str,
    ) -> Vec<LintDiagnostic> {
        self.lint_impl(
            ast,
            source,
            RuleConfigSource::Fixed(config),
            Some(file_path.to_string()),
            ScriptMode::Full,
            false,
        )
    }

    pub fn lint_with_project_config_and_path<'a>(
        &self,
        ast: &'a SvelteAst<'a>,
        source: &'a str,
        config: &crate::config::OxvelteConfig,
        file_path: &str,
    ) -> Vec<LintDiagnostic> {
        self.lint_impl(
            ast,
            source,
            RuleConfigSource::Project(config),
            Some(file_path.to_string()),
            ScriptMode::Full,
            false,
        )
    }

    /// Central lint driver. Creates an allocator, parses script blocks into oxc ASTs
    /// (with semantic), populates `LintContext`, runs each applicable rule, and filters
    /// suppressed diagnostics.
    fn lint_impl<'a>(
        &self,
        ast: &'a SvelteAst<'a>,
        source: &'a str,
        config: RuleConfigSource<'_>,
        file_path: Option<String>,
        script_mode: ScriptMode,
        is_svelte_module: bool,
    ) -> Vec<LintDiagnostic> {
        use oxc::parser::Parser;
        use oxc::span::SourceType;

        let alloc = Allocator::default();

        // Compute content offsets first (don't depend on parse success).
        let instance_offset = ast
            .instance
            .as_ref()
            .map(|s| {
                if is_svelte_module || matches!(script_mode, ScriptMode::ScriptOnly) {
                    s.span.start
                } else {
                    s.content_span.start
                }
            })
            .unwrap_or(0);
        let module_offset = ast
            .module
            .as_ref()
            .map(|s| s.content_span.start)
            .unwrap_or(0);

        // Parse each script. On parse error we just leave semantic as None — rules that
        // need a semantic model early-return, matching existing behavior.
        let instance_parse = ast.instance.as_ref().and_then(|s| {
            if s.content.trim().is_empty() {
                return None;
            }
            let st = if matches!(s.lang.as_deref(), Some("ts" | "typescript")) {
                SourceType::ts()
            } else {
                SourceType::mjs()
            };
            let r = Parser::new(&alloc, &s.content, st).parse();
            if r.diagnostics.has_errors() {
                None
            } else {
                Some(r)
            }
        });
        let module_parse = ast.module.as_ref().and_then(|s| {
            if s.content.trim().is_empty() {
                return None;
            }
            let st = if matches!(s.lang.as_deref(), Some("ts" | "typescript")) {
                SourceType::ts()
            } else {
                SourceType::mjs()
            };
            let r = Parser::new(&alloc, &s.content, st).parse();
            if r.diagnostics.has_errors() {
                None
            } else {
                Some(r)
            }
        });
        let instance_semantic = instance_parse
            .as_ref()
            .map(|p| crate::linter::semantic_builder().build(&p.program).semantic);
        let module_semantic = module_parse
            .as_ref()
            .map(|p| crate::linter::semantic_builder().build(&p.program).semantic);

        let runes_option = self.runes.or_else(|| detect_runes_option(&ast.html));
        let svelte_version = svelte_version_info_for_file(file_path.as_deref());

        let mut ctx = LintContext::with_config(ast, source, RuleConfig::default());
        ctx.allocator = Some(&alloc);
        ctx.file_path = file_path;
        ctx.is_svelte_module = is_svelte_module;
        ctx.instance_semantic = instance_semantic.as_ref();
        ctx.module_semantic = module_semantic.as_ref();
        ctx.instance_content_offset = instance_offset;
        ctx.module_content_offset = module_offset;
        ctx.runes_explicit_false = runes_option == Some(false);
        ctx.svelte_version = svelte_version;
        ctx.is_runes = is_svelte_module
            || runes_option
                .unwrap_or_else(|| matches!(script_mode, ScriptMode::Full) && infers_runes(&ctx));

        let mut report_unused_svelte_ignore = false;
        let mut active_rule_names = Vec::new();
        for rule in &self.rules {
            let include = match script_mode {
                ScriptMode::Full => true,
                ScriptMode::ScriptOnly => rule.applies_to_scripts(),
                ScriptMode::SvelteModule => {
                    rule.applies_to_scripts() || rule.applies_to_svelte_scripts()
                }
            };
            if !include {
                continue;
            }
            if rule.name() == "svelte/no-unused-svelte-ignore" {
                report_unused_svelte_ignore = true;
            }
            active_rule_names.push(rule.name());
            ctx.set_rule(rule.name());
            ctx.config = config.for_rule(rule.name());
            rule.run(&mut ctx);
        }
        filter_suppressed(
            ctx.into_diagnostics(),
            source,
            report_unused_svelte_ignore,
            &active_rule_names,
        )
    }
}

/// Which subset of rules to run, based on the kind of file being linted.
#[derive(Clone, Copy)]
enum ScriptMode {
    /// Normal `.svelte` component — run every rule.
    Full,
    /// Plain `.js`/`.ts` — run only `applies_to_scripts` rules.
    ScriptOnly,
    /// `.svelte.js`/`.svelte.ts` module — run `applies_to_scripts` or `applies_to_svelte_scripts`.
    SvelteModule,
}

fn is_ts_like_path(file_path: &str) -> bool {
    file_path.ends_with(".ts") || file_path.ends_with(".mts")
}

/// Runes mode of a component that doesn't set it with `<svelte:options>`.
fn infers_runes(ctx: &LintContext<'_>) -> bool {
    let supports_runes = ctx.svelte_version.is_unknown() || ctx.svelte_version.includes_major(5);
    supports_runes
        && ctx
            .component_model()
            .is_some_and(|component| component.infers_runes())
}

fn detect_runes_option(fragment: &Fragment<'_>) -> Option<bool> {
    let mut found = None;
    walk_template_nodes(fragment, &mut |node| {
        if found.is_some() {
            return;
        }
        let TemplateNode::Element(el) = node else {
            return;
        };
        if el.kind() != ElementKind::SvelteSpecial(SvelteSpecial::Options) {
            return;
        }
        for attr in &el.attributes {
            let Attribute::NormalAttribute { name, value, .. } = attr else {
                continue;
            };
            if name == "runes" {
                found = attribute_bool_value(value);
                return;
            }
        }
    });

    found
}

fn attribute_bool_value(value: &AttributeValue) -> Option<bool> {
    match value {
        AttributeValue::True => Some(true),
        AttributeValue::Static(value) | AttributeValue::Expression(value) => {
            bool_literal_value(value.trim())
        }
        AttributeValue::Concat(parts) => match parts.as_slice() {
            [AttributeValuePart::Expression(value)] => bool_literal_value(value.trim()),
            _ => None,
        },
    }
}

fn bool_literal_value(value: &str) -> Option<bool> {
    match value {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The closest installed `svelte`, or else the closest declared dependency on it.
fn svelte_version_info_for_file(file_path: Option<&str>) -> SvelteVersionInfo {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, SvelteVersionInfo>>> =
        LazyLock::new(Mutex::default);

    // A relative path has no ancestors above the current directory.
    let path = file_path.and_then(|path| std::path::absolute(path).ok());
    let Some(directory) = path.as_deref().and_then(Path::parent) else {
        return SvelteVersionInfo::default();
    };
    if let Some(info) = CACHE.lock().unwrap().get(directory) {
        return info.clone();
    }
    let info = directory
        .ancestors()
        .map(svelte_version_info_in_directory)
        .find(|info| !info.is_unknown())
        .unwrap_or_default();
    CACHE
        .lock()
        .unwrap()
        .insert(directory.to_path_buf(), info.clone());
    info
}

fn svelte_version_info_in_directory(directory: &Path) -> SvelteVersionInfo {
    let read = |path: &str| std::fs::read_to_string(directory.join(path)).ok();
    let installed = read("node_modules/svelte/package.json")
        .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
        .and_then(|package| Some(package.get("version")?.as_str()?.to_string()));
    match installed {
        Some(version) => SvelteVersionInfo {
            dependency_ranges: vec![version],
        },
        None => read("package.json")
            .map(|content| svelte_version_info_from_package_json(&content))
            .unwrap_or_default(),
    }
}

fn svelte_version_info_from_package_json(content: &str) -> SvelteVersionInfo {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(content) else {
        return SvelteVersionInfo::default();
    };
    let dependency_ranges = ["dependencies", "devDependencies", "peerDependencies"]
        .iter()
        .filter_map(|section| json.get(section))
        .filter_map(|section| section.get("svelte"))
        .filter_map(serde_json::Value::as_str)
        // `catalog:`, `workspace:*` or a git URL says nothing about the version.
        .filter(|range| {
            range
                .split_whitespace()
                .any(|token| parse_range_token(token).is_some())
        })
        .map(str::to_string)
        .collect();
    SvelteVersionInfo { dependency_ranges }
}

/// The minor version of a range that can't move to a later minor: `5.1.0`, `~5.1`.
fn pinned_minor(range: &str) -> Option<u32> {
    let version = range.trim().trim_start_matches(['~', '=', 'v']);
    if !version.starts_with(|ch: char| ch.is_ascii_digit()) || version.contains(' ') {
        return None;
    }
    version.split('.').nth(1)?.parse().ok()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RangeOp {
    Any,
    Exact,
    Compatible,
    GreaterThan,
    GreaterThanOrEqual,
    LessThan,
    LessThanOrEqual,
}

fn npm_range_may_include_major(range: &str, major: u8) -> bool {
    range
        .split("||")
        .any(|segment| npm_range_segment_may_include_major(segment, major))
}

fn npm_range_segment_may_include_major(segment: &str, major: u8) -> bool {
    let mut saw_constraint = false;
    let mut has_exact_or_compatible_constraint = false;
    let mut lower_allows = true;
    let mut upper_allows = true;

    for token in segment.split(|ch: char| ch.is_whitespace() || ch == ',') {
        let Some((op, token_major)) = parse_range_token(token) else {
            continue;
        };
        saw_constraint = true;
        match op {
            RangeOp::Any => return true,
            RangeOp::Exact | RangeOp::Compatible => {
                has_exact_or_compatible_constraint = true;
                if token_major == major {
                    return true;
                }
            }
            RangeOp::GreaterThan | RangeOp::GreaterThanOrEqual => {
                if token_major > major {
                    lower_allows = false;
                }
            }
            RangeOp::LessThan => {
                if token_major <= major {
                    upper_allows = false;
                }
            }
            RangeOp::LessThanOrEqual => {
                if token_major < major {
                    upper_allows = false;
                }
            }
        }
    }

    saw_constraint && !has_exact_or_compatible_constraint && lower_allows && upper_allows
}

fn parse_range_token(token: &str) -> Option<(RangeOp, u8)> {
    let mut token = token.trim_matches(|ch: char| {
        matches!(
            ch,
            '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ';' | ','
        )
    });
    if token.is_empty() {
        return None;
    }
    if token == "*" || token.eq_ignore_ascii_case("x") {
        return Some((RangeOp::Any, 0));
    }
    if let Some((_, version)) = token.rsplit_once('@') {
        token = version;
    }

    let (op, rest) = if let Some(rest) = token.strip_prefix(">=") {
        (RangeOp::GreaterThanOrEqual, rest)
    } else if let Some(rest) = token.strip_prefix('>') {
        (RangeOp::GreaterThan, rest)
    } else if let Some(rest) = token.strip_prefix("<=") {
        (RangeOp::LessThanOrEqual, rest)
    } else if let Some(rest) = token.strip_prefix('<') {
        (RangeOp::LessThan, rest)
    } else if let Some(rest) = token.strip_prefix('^') {
        (RangeOp::Compatible, rest)
    } else if let Some(rest) = token.strip_prefix('~') {
        (RangeOp::Compatible, rest)
    } else if let Some(rest) = token.strip_prefix('=') {
        (RangeOp::Exact, rest)
    } else {
        (RangeOp::Exact, token)
    };

    let rest = rest.trim_start_matches('v');
    let major = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    if major.is_empty() {
        if rest == "*" || rest.eq_ignore_ascii_case("x") {
            return Some((RangeOp::Any, 0));
        }
        return None;
    }
    major.parse::<u8>().ok().map(|major| (op, major))
}

// ---------------------------------------------------------------------------
// Ignore-comment support
// ---------------------------------------------------------------------------
//
// Recognizes these comment directives (in JS/TS comments and HTML comments):
//
//   File-level disable (until re-enabled or EOF):
//     /* eslint-disable */                    — all rules
//     /* eslint-disable rule1, rule2 */       — specific rules
//     /* oxlint-disable rule1 */
//     /* oxvelte-disable rule1 */
//     /* eslint-enable */                     — re-enable
//
//   Next-line disable:
//     // eslint-disable-next-line             — all rules
//     // eslint-disable-next-line rule1       — specific rules
//     // oxlint-disable-next-line rule1
//     // oxvelte-disable-next-line rule1
//     <!-- svelte-ignore rule1 rule2 -->      — template (next sibling)
//     <!-- eslint-disable-next-line rule1 --> — template variant
//     <!-- oxvelte-disable-next-line rule1 -->
//
//   Same-line disable:
//     code // eslint-disable-line rule1
//     code // oxlint-disable-line rule1
//     code // oxvelte-disable-line rule1

/// A parsed ignore directive.
#[derive(Debug)]
enum Directive {
    /// Disable rules from this line until re-enabled.
    DisableBlock { line: usize, rules: Vec<String> },
    /// Re-enable rules.
    EnableBlock { line: usize, rules: Vec<String> },
    /// Disable rules on the next line only.
    DisableNextLine {
        line: usize,
        rules: Vec<String>,
        span: Span,
        svelte_ignore: bool,
    },
    /// Disable rules on this line only.
    DisableLine { line: usize, rules: Vec<String> },
}

/// Parse all ignore directives from source text.
fn parse_directives(source: &str) -> Vec<Directive> {
    let mut directives = Vec::new();
    let mut line_start = 0usize;

    for (line_idx, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        let trimmed_start = line_start + (line.len() - line.trim_start().len());
        let trimmed_span = Span::new(
            trimmed_start as u32,
            (trimmed_start + trimmed.len()) as u32,
        );

        let whole_line =
            extract_html_comment(trimmed).or_else(|| extract_js_block_comment(trimmed));
        if let Some(comment) = whole_line {
            parse_directive_comment(comment.trim(), line_idx, trimmed_span, &mut directives);
        } else if let Some((comment, span)) = extract_js_line_comment(line, line_start) {
            parse_directive_comment(comment.trim(), line_idx, span, &mut directives);
        }
        line_start += line.len() + 1;
    }

    directives
}

fn parse_directive_comment(
    comment: &str,
    line: usize,
    span: Span,
    directives: &mut Vec<Directive>,
) {
    // svelte-ignore rule1 rule2 (optional notes)
    if let Some(rest) = comment.strip_prefix("svelte-ignore") {
        let rules = parse_svelte_ignore_rules(rest.trim());
        if !rules.is_empty() {
            directives.push(Directive::DisableNextLine {
                line,
                rules,
                span,
                svelte_ignore: true,
            });
        }
        return;
    }

    let Some(rest) = ["eslint", "oxlint", "oxvelte"]
        .iter()
        .find_map(|tool| comment.strip_prefix(tool))
    else {
        return;
    };
    let (keyword, rest) = rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len()));
    let rules = || parse_rule_list(rest);
    match keyword {
        "-disable-next-line" => directives.push(Directive::DisableNextLine {
            line,
            rules: rules(),
            span,
            svelte_ignore: false,
        }),
        "-disable-line" => directives.push(Directive::DisableLine {
            line,
            rules: rules(),
        }),
        "-disable" => directives.push(Directive::DisableBlock {
            line,
            rules: rules(),
        }),
        "-enable" => directives.push(Directive::EnableBlock {
            line,
            rules: rules(),
        }),
        // `/* eslint svelte/some-rule: "off" */` configures the whole file.
        "" => {
            let rules = parse_rules_turned_off(rest);
            if !rules.is_empty() {
                directives.push(Directive::DisableBlock { line: 0, rules });
            }
        }
        _ => {}
    }
}

/// Names of the rules set to `off` or `0` in an inline configuration comment.
fn parse_rules_turned_off(config: &str) -> Vec<String> {
    let unquote = |text: &str| text.trim().trim_matches(['"', '\'']).to_string();
    without_description(config)
        .split(',')
        .filter_map(|entry| entry.rsplit_once(':'))
        .filter(|(_, severity)| matches!(unquote(severity).as_str(), "off" | "0"))
        .map(|(rule, _)| unquote(rule))
        .collect()
}

/// Drop the ` -- why this is disabled` part of a directive.
fn without_description(directive: &str) -> &str {
    directive
        .split_once("--")
        .map_or(directive, |(directive, _)| directive)
}

/// Extract content from `<!-- ... -->`.
fn extract_html_comment(s: &str) -> Option<&str> {
    let s = s.strip_prefix("<!--")?;
    let s = s.strip_suffix("-->")?;
    Some(s)
}

/// Extract content from `// ...` (the first `//` in the line).
fn extract_js_line_comment(line: &str, line_start: usize) -> Option<(&str, Span)> {
    // Find // that's not inside a string — simplified: just find the first //
    let pos = line.find("//")?;
    let span = Span::new((line_start + pos) as u32, (line_start + line.len()) as u32);
    Some((&line[pos + 2..], span))
}

/// Extract content from `/* ... */`.
fn extract_js_block_comment(s: &str) -> Option<&str> {
    let s = s.strip_prefix("/*")?;
    let s = s.strip_suffix("*/")?;
    Some(s)
}

/// Parse comma-separated rule names. Empty list means "all rules".
fn parse_rule_list(rules: &str) -> Vec<String> {
    without_description(rules)
        .split([',', ' ', '\t'])
        .filter(|rule| !rule.is_empty())
        .map(str::to_string)
        .collect()
}

/// Parse svelte-ignore rules (space or comma separated, may have parenthesized notes).
fn parse_svelte_ignore_rules(s: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let rest_trimmed = rest.trim_start();
        if rest_trimmed.is_empty() {
            break;
        }
        // Skip parenthesized notes: (reason text)
        if rest_trimmed.starts_with('(') {
            if let Some(close) = rest_trimmed.find(')') {
                rest = &rest_trimmed[close + 1..];
                continue;
            }
            break;
        }
        // Extract rule name (until space, comma, or paren)
        let end = rest_trimmed
            .find(|c: char| c == ' ' || c == ',' || c == '(')
            .unwrap_or(rest_trimmed.len());
        let rule = &rest_trimmed[..end];
        if !rule.is_empty() {
            // Normalize underscores to hyphens for svelte rules
            rules.push(rule.replace('_', "-"));
        }
        rest = &rest_trimmed[end..];
        // Skip comma
        rest = rest.trim_start_matches(',');
    }
    rules
}

/// Check if a rule name matches a directive's rule list.
/// If the directive's rule list is empty, it matches ALL rules.
fn rule_matches(rule_name: &str, directive_rules: &[String]) -> bool {
    if directive_rules.is_empty() {
        return true;
    } // empty = all rules
    directive_rules.iter().any(|r| {
        r == rule_name
            || rule_name.rsplit('/').next() == Some(r.as_str()) // "no-console" matches "svelte/no-console"
            || r.replace('_', "-") == rule_name.replace('_', "-") // normalize
    })
}

/// Filter diagnostics by removing any suppressed by ignore comments.
fn filter_suppressed(
    diagnostics: Vec<LintDiagnostic>,
    source: &str,
    report_unused_svelte_ignore: bool,
    active_rule_names: &[&'static str],
) -> Vec<LintDiagnostic> {
    if diagnostics.is_empty() && !report_unused_svelte_ignore {
        return diagnostics;
    }

    let directives = parse_directives(source);
    if directives.is_empty() {
        return diagnostics;
    }

    // Build line offset table for mapping span → line number
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(
            source
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .map(|(i, _)| i + 1),
        )
        .collect();

    let span_to_line = |offset: u32| -> usize {
        line_starts
            .partition_point(|&start| start <= offset as usize)
            .saturating_sub(1)
    };

    let mut used_directives = vec![false; directives.len()];
    let mut kept = Vec::new();

    for diag in diagnostics {
        let diag_line = span_to_line(diag.span.start);
        let mut suppressed_by: Option<usize> = None;

        for (idx, dir) in directives.iter().enumerate() {
            match dir {
                Directive::DisableNextLine { line, rules, .. } => {
                    if diag_line == line + 1 && rule_matches(diag.rule_name, rules) {
                        suppressed_by = Some(idx);
                        break;
                    }
                }
                Directive::DisableLine { line, rules, .. } => {
                    if diag_line == *line && rule_matches(diag.rule_name, rules) {
                        suppressed_by = Some(idx);
                        break;
                    }
                }
                Directive::DisableBlock { line, rules, .. } => {
                    if diag_line >= *line && rule_matches(diag.rule_name, rules) {
                        // Check if re-enabled before this diagnostic
                        let re_enabled = directives.iter().any(|d| {
                            if let Directive::EnableBlock {
                                line: enable_line,
                                rules: enable_rules,
                            } = d
                            {
                                *enable_line > *line
                                    && *enable_line <= diag_line
                                    && (enable_rules.is_empty()
                                        || rules.iter().all(|r| enable_rules.contains(r)))
                            } else {
                                false
                            }
                        });
                        if !re_enabled {
                            suppressed_by = Some(idx);
                            break;
                        }
                    }
                }
                Directive::EnableBlock { .. } => {} // handled inside DisableBlock
            }
        }

        if let Some(idx) = suppressed_by {
            used_directives[idx] = true;
        } else {
            kept.push(diag);
        }
    }

    if report_unused_svelte_ignore {
        for (idx, dir) in directives.iter().enumerate() {
            if used_directives[idx] {
                continue;
            }
            let Directive::DisableNextLine {
                span,
                rules,
                svelte_ignore: true,
                ..
            } = dir
            else {
                continue;
            };
            if !directive_targets_active_rule(rules, active_rule_names) {
                continue;
            }
            kept.push(LintDiagnostic {
                rule_name: "svelte/no-unused-svelte-ignore",
                message: "svelte-ignore comment is used, but not warned".to_string(),
                span: *span,
                fix: None,
            });
        }
    }

    kept
}

fn directive_targets_active_rule(
    directive_rules: &[String],
    active_rule_names: &[&'static str],
) -> bool {
    !directive_rules.is_empty()
        && active_rule_names
            .iter()
            .any(|rule_name| rule_matches(rule_name, directive_rules))
}

/// Walk all template nodes recursively, calling visitor on each.
pub fn walk_template_nodes<F>(fragment: &Fragment, visitor: &mut F)
where
    F: FnMut(&TemplateNode),
{
    walk_nodes(&fragment.nodes, visitor);
}

fn walk_nodes<F>(nodes: &[TemplateNode], visitor: &mut F)
where
    F: FnMut(&TemplateNode),
{
    for node in nodes {
        visitor(node);
        match node {
            TemplateNode::Element(el) => {
                walk_nodes(&el.children, visitor);
            }
            TemplateNode::IfBlock(block) => {
                walk_nodes(&block.consequent.nodes, visitor);
                if let Some(alt) = &block.alternate {
                    visitor(alt);
                    // Recurse into the alternate node
                    match alt.as_ref() {
                        TemplateNode::IfBlock(ib) => {
                            walk_nodes(&ib.consequent.nodes, visitor);
                            if let Some(a) = &ib.alternate {
                                walk_alt(a, visitor);
                            }
                        }
                        _ => {}
                    }
                }
            }
            TemplateNode::EachBlock(block) => {
                walk_nodes(&block.body.nodes, visitor);
                if let Some(fb) = &block.fallback {
                    walk_nodes(&fb.nodes, visitor);
                }
            }
            TemplateNode::AwaitBlock(block) => {
                if let Some(p) = &block.pending {
                    walk_nodes(&p.nodes, visitor);
                }
                if let Some(t) = &block.then {
                    walk_nodes(&t.nodes, visitor);
                }
                if let Some(c) = &block.catch {
                    walk_nodes(&c.nodes, visitor);
                }
            }
            TemplateNode::KeyBlock(block) => walk_nodes(&block.body.nodes, visitor),
            TemplateNode::SnippetBlock(block) => walk_nodes(&block.body.nodes, visitor),
            _ => {}
        }
    }
}

fn walk_alt<F>(alt: &Box<TemplateNode>, visitor: &mut F)
where
    F: FnMut(&TemplateNode),
{
    visitor(alt);
    if let TemplateNode::IfBlock(ib) = alt.as_ref() {
        walk_nodes(&ib.consequent.nodes, visitor);
        if let Some(a) = &ib.alternate {
            walk_alt(a, visitor);
        }
    }
}
