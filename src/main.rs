use oxvelte::{linter, parser};

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "oxvelte",
    version,
    about = "A fast Svelte linter powered by oxc"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the linter on Svelte files.
    Lint {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Path to an oxvelte.config.json file.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Run all rules instead of just recommended ones.
        #[arg(long)]
        all_rules: bool,
        /// Auto-fix problems (where supported).
        #[arg(long)]
        fix: bool,
        /// Output results as JSON.
        #[arg(long)]
        json: bool,
        /// Suppress warnings, only show errors.
        #[arg(long, short)]
        quiet: bool,
    },
    /// Parse a Svelte file and dump the AST as JSON.
    Parse {
        file: PathBuf,
        /// Pretty-print the JSON output.
        #[arg(long, short)]
        pretty: bool,
        /// Output format: "legacy" (Svelte 4) or "modern" (Svelte 5).
        #[arg(long, default_value = "legacy")]
        format: String,
    },
    /// Parse + lint (alias for lint).
    Check {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// List all available lint rules.
    Rules,
    /// Migrate an ESLint svelte config to oxvelte.config.json.
    Migrate {
        /// Path to ESLint config file (.eslintrc.json, eslint.config.json, etc.)
        file: PathBuf,
        /// Write output to oxvelte.config.json instead of stdout.
        #[arg(long, short)]
        write: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Lint {
            paths,
            config,
            all_rules,
            fix,
            json,
            quiet,
        } => cmd_lint(&paths, config.as_ref(), all_rules, fix, json, quiet),
        Command::Parse {
            file,
            pretty,
            format,
        } => cmd_parse(&file, pretty, &format),
        Command::Check { paths } => cmd_lint(&paths, None, false, false, false, false),
        Command::Rules => cmd_rules(),
        Command::Migrate { file, write } => cmd_convert_config(&file, write),
    }
}

struct FileDiagnostic {
    line: usize,
    col: usize,
    end_line: usize,
    end_col: usize,
    message: String,
    rule_name: &'static str,
    severity: DiagnosticSeverity,
}

struct FileResult {
    path: String,
    diagnostics: Vec<FileDiagnostic>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiagnosticSeverity {
    Warning,
    Error,
}

impl DiagnosticSeverity {
    fn as_str(self) -> &'static str {
        match self {
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

fn load_lint_config(
    search_dir: &std::path::Path,
    config_path: Option<&PathBuf>,
) -> Result<(oxvelte::config::OxvelteConfig, PathBuf), String> {
    if let Some(path) = config_path {
        let path = if path.is_absolute() {
            path.clone()
        } else {
            std::env::current_dir()
                .map_err(|e| format!("Error reading current directory: {e}"))?
                .join(path)
        };
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("Error reading config {}: {e}", path.display()))?;
        let config = oxvelte::config::OxvelteConfig::parse(&content)
            .map_err(|e| format!("Error parsing config {}: {e}", path.display()))?;
        let config_dir = path
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        return Ok((config, config_dir));
    }

    Ok((
        oxvelte::config::OxvelteConfig::load(search_dir)?,
        search_dir.to_path_buf(),
    ))
}

fn cmd_lint(
    paths: &[PathBuf],
    config_path: Option<&PathBuf>,
    all_rules: bool,
    fix: bool,
    json_output: bool,
    quiet: bool,
) -> ExitCode {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Load config (walks up from the first path, or cwd).
    let config_dir = paths
        .first()
        .and_then(|p| {
            if p.is_dir() {
                Some(p.clone())
            } else {
                p.parent().map(|p| p.to_path_buf())
            }
        })
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let (config, config_dir) = match load_lint_config(&config_dir, config_path) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(1);
        }
    };
    #[cfg(not(feature = "custom-rules"))]
    let _ = &config_dir;

    #[allow(unused_mut)]
    let mut lint = linter::Linter::for_config(&config, all_rules);

    // Load custom JS rules when the feature is enabled.
    #[cfg(feature = "custom-rules")]
    {
        if !config.custom_rules.is_empty() {
            let custom =
                oxvelte::custom_rules::load_custom_rules(&config.custom_rules, &config_dir);
            lint = lint.with_custom_rules(custom);
        }
    }

    let files = collect_lint_files(paths);
    let file_count = files.len();
    let use_color = !json_output && atty::is(atty::Stream::Stderr);
    let start = std::time::Instant::now();

    let write_failed = AtomicBool::new(false);
    let mut file_results: Vec<FileResult> = files
        .par_iter()
        .filter_map(|path| {
            let mut source = std::fs::read_to_string(path).ok()?;
            let mut diags = lint_source(&lint, &config, path, &source)?;
            if fix {
                let original = source.clone();
                for _ in 0..MAX_FIX_PASSES {
                    let fixed = linter::apply_fixes(&source, &diags);
                    if fixed == source {
                        break;
                    }
                    diags = lint_source(&lint, &config, path, &fixed)?;
                    source = fixed;
                }
                if source != original {
                    if let Err(e) = std::fs::write(path, &source) {
                        eprintln!("oxvelte: could not write {}: {e}", path.display());
                        write_failed.store(true, Ordering::Relaxed);
                        diags = lint_source(&lint, &config, path, &original)?;
                        source = original;
                    }
                }
            }
            if diags.is_empty() {
                return None;
            }
            let abs_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            let path_str = abs_path.display().to_string();
            let diagnostics: Vec<FileDiagnostic> = diags
                .iter()
                .map(|d| {
                    let (line, col) = offset_to_line_col(&source, d.span.start as usize);
                    let (end_line, end_col) = offset_to_line_col(&source, d.span.end as usize);
                    FileDiagnostic {
                        line,
                        col,
                        end_line,
                        end_col,
                        message: d.message.clone(),
                        rule_name: d.rule_name,
                        severity: diagnostic_severity(&config, d.rule_name),
                    }
                })
                .collect();
            Some(FileResult {
                path: path_str,
                diagnostics,
            })
        })
        .collect();

    file_results.sort_by(|a, b| a.path.cmp(&b.path));

    let total_diags: usize = file_results.iter().map(|f| f.diagnostics.len()).sum();
    let files_with_diags = file_results.len();
    let error_count: usize = file_results
        .iter()
        .flat_map(|f| f.diagnostics.iter())
        .filter(|d| d.severity == DiagnosticSeverity::Error)
        .count();
    let warning_count = total_diags.saturating_sub(error_count);

    if json_output {
        let json_results: Vec<serde_json::Value> = visible_file_diagnostics(&file_results, quiet)
            .into_iter()
            .map(|(f, d)| {
                serde_json::json!({
                    "file": &f.path,
                    "rule": d.rule_name,
                    "severity": d.severity.as_str(),
                    "message": &d.message,
                    "line": d.line,
                    "column": d.col,
                    "endLine": d.end_line,
                    "endColumn": d.end_col,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json_results).unwrap_or_default()
        );
    } else if !quiet {
        print_diagnostics(&file_results, use_color);

        if total_diags > 0 {
            print_summary(
                total_diags,
                warning_count,
                error_count,
                files_with_diags,
                use_color,
            );
        }
    }
    if quiet {
        let elapsed = start.elapsed();
        if use_color {
            if error_count > 0 {
                eprintln!("\x1b[1m{}\x1b[0m file(s) scanned in \x1b[1m{:.0?}\x1b[0m, \x1b[1;31m{} error(s)\x1b[0m and \x1b[1m{} warning(s)\x1b[0m found.", file_count, elapsed, error_count, warning_count);
            } else {
                eprintln!("\x1b[1m{}\x1b[0m file(s) scanned in \x1b[1m{:.0?}\x1b[0m, \x1b[1;32m0 errors\x1b[0m and \x1b[1m{} warning(s)\x1b[0m found.", file_count, elapsed, warning_count);
            }
        } else {
            eprintln!(
                "{} file(s) scanned in {:.0?}, {} error(s) and {} warning(s) found.",
                file_count, elapsed, error_count, warning_count
            );
        }
    }
    if error_count > 0 || write_failed.into_inner() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// A fix can expose another one. ESLint stops after the same number of passes.
const MAX_FIX_PASSES: usize = 10;

/// Lint one file's text. Returns `None` if the parser or a rule panicked.
fn lint_source(
    lint: &linter::Linter,
    config: &oxvelte::config::OxvelteConfig,
    path: &std::path::Path,
    source: &str,
) -> Option<Vec<linter::LintDiagnostic>> {
    let file = path.to_string_lossy();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if file.ends_with(".svelte") {
            let alloc = oxc::allocator::Allocator::default();
            let parsed = parser::parse(source, &alloc);
            lint.lint_with_project_config_and_path(&parsed.ast, source, config, &file)
        } else if file.ends_with(".svelte.js") || file.ends_with(".svelte.ts") {
            let is_ts = file.ends_with(".ts");
            lint.lint_svelte_script_with_project_config_and_path(source, is_ts, config, &file)
        } else {
            lint.lint_script_with_project_config_and_path(source, config, &file)
        }
    }));
    if result.is_err() {
        eprintln!("oxvelte: internal error linting {}", path.display());
    }
    result.ok()
}

fn diagnostic_severity(
    config: &oxvelte::config::OxvelteConfig,
    rule_name: &str,
) -> DiagnosticSeverity {
    let Some(entry) = config.rules.get(rule_name) else {
        return DiagnosticSeverity::Warning;
    };

    if entry.severity == "error" || entry.severity == "2" {
        DiagnosticSeverity::Error
    } else {
        DiagnosticSeverity::Warning
    }
}

fn visible_file_diagnostics<'a>(
    file_results: &'a [FileResult],
    quiet: bool,
) -> Vec<(&'a FileResult, &'a FileDiagnostic)> {
    file_results
        .iter()
        .flat_map(|f| {
            f.diagnostics.iter().filter_map(move |d| {
                if quiet && d.severity == DiagnosticSeverity::Warning {
                    None
                } else {
                    Some((f, d))
                }
            })
        })
        .collect()
}

fn print_diagnostics(file_results: &[FileResult], use_color: bool) {
    for file_result in file_results {
        // File header — underlined, clickable in VS Code
        if use_color {
            eprintln!("\n\x1b[4m{}\x1b[0m", file_result.path);
        } else {
            eprintln!("\n{}", file_result.path);
        }

        // Find max widths for alignment
        let max_loc_width = file_result
            .diagnostics
            .iter()
            .map(|d| format!("{}:{}", d.line, d.col).len())
            .max()
            .unwrap_or(0);

        for d in &file_result.diagnostics {
            let loc = format!("{}:{}", d.line, d.col);
            if use_color {
                let color = match d.severity {
                    DiagnosticSeverity::Warning => "\x1b[33m",
                    DiagnosticSeverity::Error => "\x1b[31m",
                };
                eprintln!(
                    "  \x1b[2m{:<width$}\x1b[0m  {}{}\x1b[0m  {}  \x1b[2m{}\x1b[0m",
                    loc,
                    color,
                    d.severity.as_str(),
                    d.message,
                    d.rule_name,
                    width = max_loc_width
                );
            } else {
                eprintln!(
                    "  {:<width$}  {}  {}  {}",
                    loc,
                    d.severity.as_str(),
                    d.message,
                    d.rule_name,
                    width = max_loc_width
                );
            }
        }
    }
}

fn print_summary(
    total_diags: usize,
    warning_count: usize,
    error_count: usize,
    files_with_diags: usize,
    use_color: bool,
) {
    if use_color {
        let color = if error_count > 0 {
            "\x1b[1;31m"
        } else {
            "\x1b[1;33m"
        };
        eprintln!(
            "\n{}{} problem(s) in {} file(s): {} error(s), {} warning(s).\x1b[0m",
            color, total_diags, files_with_diags, error_count, warning_count
        );
    } else {
        eprintln!(
            "\n{} problem(s) in {} file(s): {} error(s), {} warning(s).",
            total_diags, files_with_diags, error_count, warning_count
        );
    }
}

fn cmd_parse(file: &PathBuf, pretty: bool, format: &str) -> ExitCode {
    use oxvelte::parser::serialize::{to_legacy_json, to_modern_json};

    let source = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error reading {}: {}", file.display(), e);
            return ExitCode::from(1);
        }
    };
    let alloc = oxc::allocator::Allocator::default();
    let result = parser::parse(&source, &alloc);
    for err in &result.errors {
        eprintln!("Parse error: {:?}", err);
    }

    let json_value = match format {
        "modern" => to_modern_json(&result.ast, &source),
        _ => to_legacy_json(&result.ast, &source),
    };

    let output = if pretty {
        serde_json::to_string_pretty(&json_value)
    } else {
        serde_json::to_string(&json_value)
    };
    match output {
        Ok(j) => {
            println!("{}", j);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("JSON error: {}", e);
            ExitCode::from(1)
        }
    }
}

fn cmd_rules() -> ExitCode {
    let rules = linter::rules::all_rules();
    let recommended = linter::rules::recommended_rules();
    let rec_names: std::collections::HashSet<String> =
        recommended.iter().map(|r| r.name().to_string()).collect();

    println!("{:<50} {:>5}  {:>5}", "Rule", "Rec", "Fix");
    println!("{}", "-".repeat(65));
    for rule in &rules {
        let name = rule.name();
        let is_rec = if rec_names.contains(name) {
            "  *  "
        } else {
            "     "
        };
        let is_fix = if rule.is_fixable() { "  *  " } else { "     " };
        println!("{:<50} {:>5}  {:>5}", name, is_rec, is_fix);
    }
    println!(
        "\n{} rules total ({} recommended)",
        rules.len(),
        recommended.len()
    );
    ExitCode::SUCCESS
}

fn cmd_convert_config(file: &PathBuf, write: bool) -> ExitCode {
    let content = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error reading {}: {}", file.display(), e);
            return ExitCode::from(1);
        }
    };

    // Try to extract JSON from JS/MJS config files (common flat config pattern)
    let json_str = if file
        .extension()
        .is_some_and(|e| e == "mjs" || e == "js" || e == "cjs")
    {
        eprintln!("Note: JS config files are partially supported. Only inline JSON objects with svelte rules will be extracted.");
        eprintln!("For best results, export your ESLint config as JSON first:");
        eprintln!("  npx eslint --print-config yourfile.svelte > eslint-resolved.json");
        eprintln!("  oxvelte convert-config eslint-resolved.json");
        // Try to extract rules from JS — look for "svelte/" patterns
        extract_rules_from_js(&content)
    } else {
        content.clone()
    };

    let config = match oxvelte::config::OxvelteConfig::from_eslint(&json_str) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error parsing config: {}", e);
            return ExitCode::from(1);
        }
    };

    // Detect custom plugin rules and classify them
    let config_dir = file.parent().unwrap_or(std::path::Path::new("."));
    emit_custom_rule_hints(&content, config_dir);

    if config.rules.is_empty() {
        eprintln!("No svelte/* rules found in the config.");
        return ExitCode::from(1);
    }

    let output = config.to_json();

    if write {
        match std::fs::write("oxvelte.config.json", &output) {
            Ok(_) => {
                eprintln!("Wrote oxvelte.config.json ({} rules)", config.rules.len());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Error writing oxvelte.config.json: {}", e);
                ExitCode::from(1)
            }
        }
    } else {
        println!("{}", output);
        ExitCode::SUCCESS
    }
}

/// ESTree visitor keys that signal a JS/TS-only rule.
const JS_ONLY_VISITORS: &[&str] = &[
    "ImportDeclaration",
    "ExportNamedDeclaration",
    "ExportDefaultDeclaration",
    "ExportAllDeclaration",
    "VariableDeclaration",
    "VariableDeclarator",
    "FunctionDeclaration",
    "FunctionExpression",
    "ArrowFunctionExpression",
    "ClassDeclaration",
    "ClassExpression",
    "CallExpression",
    "MemberExpression",
    "TSSatisfiesExpression",
    "TSAsExpression",
    "TSTypeAnnotation",
    "TSTypeReference",
    "Program:exit",
];

/// Svelte-specific visitor keys used by eslint-plugin-svelte rules.
const SVELTE_VISITORS: &[&str] = &[
    "SvelteElement",
    "SvelteStartTag",
    "SvelteEndTag",
    "SvelteAttribute",
    "SvelteDirective",
    "SvelteSpecialDirective",
    "SvelteIfBlock",
    "SvelteEachBlock",
    "SvelteAwaitBlock",
    "SvelteKeyBlock",
    "SvelteText",
    "SvelteMustacheTag",
    "SvelteRawMustacheTag",
    "SvelteSnippetBlock",
    "SvelteRenderTag",
    "SvelteDebugTag",
    "SvelteConstTag",
    "SvelteDeclarationTag",
    "SvelteScriptElement",
    "SvelteStyleElement",
    "SvelteFragment",
];

#[derive(Debug, PartialEq)]
enum RuleLayer {
    JsTsOnly,
    SvelteTemplate,
    Mixed,
    Unknown,
}

fn classify_rule_file(source: &str) -> RuleLayer {
    let has_svelte = SVELTE_VISITORS.iter().any(|v| source.contains(v));
    let has_js = JS_ONLY_VISITORS.iter().any(|v| source.contains(v));
    match (has_svelte, has_js) {
        (true, true) => RuleLayer::Mixed,
        (true, false) => RuleLayer::SvelteTemplate,
        (false, true) => RuleLayer::JsTsOnly,
        (false, false) => RuleLayer::Unknown,
    }
}

/// Scan the ESLint config source for custom rule file references and emit migration hints.
fn emit_custom_rule_hints(config_source: &str, config_dir: &std::path::Path) {
    // Find local plugin/rule file references: require('./...') or import '...' paths ending in .js/.ts/.cjs/.mjs
    let mut rule_files: Vec<String> = Vec::new();
    for line in config_source.lines() {
        for pattern in &["require('", "require(\"", "from '", "from \""] {
            if let Some(start) = line.find(pattern) {
                let rest = &line[start + pattern.len()..];
                let quote = if pattern.ends_with('\'') { '\'' } else { '"' };
                if let Some(end) = rest.find(quote) {
                    let path = &rest[..end];
                    if (path.starts_with("./") || path.starts_with("../"))
                        && path.ends_with(|c: char| matches!(c, 's' | 'j'))
                    {
                        rule_files.push(path.to_string());
                    }
                }
            }
        }
    }
    rule_files.dedup();

    for rel_path in &rule_files {
        let full_path = config_dir.join(rel_path.trim_start_matches("./"));
        let source = match std::fs::read_to_string(&full_path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        match classify_rule_file(&source) {
            RuleLayer::JsTsOnly => {
                eprintln!(
                    "\nCustom rule file {} uses only JS/TS visitors — oxvelte is the wrong layer.",
                    rel_path
                );
                eprintln!(
                    "  Implement it as an oxlint JS plugin instead: https://oxc.rs/docs/guide/usage/linter/plugins"
                );
            }
            RuleLayer::Mixed => {
                eprintln!(
                    "\nCustom rule file {} uses both Svelte template and JS/TS visitors.",
                    rel_path
                );
                eprintln!(
                    "  Split it: template checks → oxvelte custom rule, script checks → oxlint plugin."
                );
            }
            RuleLayer::SvelteTemplate => {
                eprintln!(
                    "\nCustom rule file {} uses Svelte template visitors — migrate to an oxvelte custom rule.",
                    rel_path
                );
                eprintln!("  See: docs/custom-rules.md");
            }
            RuleLayer::Unknown => {}
        }
    }
}

/// Best-effort extraction of svelte rules from a JS config file.
fn extract_rules_from_js(content: &str) -> String {
    let mut rules = serde_json::Map::new();
    // Find patterns like "svelte/rule-name": "error" or 'svelte/rule-name': ['error', {...}]
    for line in content.lines() {
        let trimmed = line.trim().trim_end_matches(',');
        // Match: "svelte/rule-name": value  or  'svelte/rule-name': value
        for quote in &["\"", "'"] {
            let prefix = format!("{}svelte/", quote);
            if let Some(start) = trimmed.find(&prefix) {
                let after = &trimmed[start + 1..]; // skip opening quote
                if let Some(end) = after.find(*quote) {
                    let rule_name = &after[..end];
                    // Find the value after :
                    let rest = &after[end + 1..].trim_start();
                    if let Some(rest) = rest.strip_prefix(':') {
                        let val = rest.trim().trim_end_matches(',');
                        // Try to parse as JSON
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(val) {
                            rules.insert(
                                format!(
                                    "svelte/{}",
                                    rule_name.strip_prefix("svelte/").unwrap_or(rule_name)
                                ),
                                v,
                            );
                        } else {
                            // Try with quotes normalized
                            let normalized = val.replace('\'', "\"");
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&normalized) {
                                rules.insert(
                                    format!(
                                        "svelte/{}",
                                        rule_name.strip_prefix("svelte/").unwrap_or(rule_name)
                                    ),
                                    v,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    let obj = serde_json::json!({ "rules": rules });
    serde_json::to_string(&obj).unwrap_or_default()
}

fn offset_to_line_col(source: &str, offset: usize) -> (usize, usize) {
    let mut line = 1;
    let mut col = 1;
    for (i, ch) in source.char_indices() {
        if i >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            // Editors and ESLint count columns in UTF-16 code units.
            col += ch.len_utf16();
        }
    }
    (line, col)
}

fn collect_lint_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let extensions = ["svelte", "js", "ts", "mjs", "mts"];
    let mut stack: Vec<PathBuf> = paths.to_vec();
    while let Some(path) = stack.pop() {
        if path.is_file() {
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if extensions.contains(&ext) {
                    files.push(path);
                }
            }
        } else if path.is_dir() {
            let dirname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(
                dirname,
                "node_modules" | ".svelte-kit" | "build" | "dist" | ".git"
            ) {
                continue;
            }
            if let Ok(entries) = std::fs::read_dir(&path) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        }
    }
    files
}
