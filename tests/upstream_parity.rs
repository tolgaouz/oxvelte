//! Strict parity with eslint-plugin-svelte's own fixtures.
//!
//! Every fixture must match upstream exactly: message, line and column of each
//! diagnostic, plus the autofix output. Fixtures that don't match yet are listed
//! in `fixtures/parity-gaps.txt`. The list only shrinks: a listed fixture that
//! starts passing fails the test until its line is removed.
//!
//! Regenerate the list with `PARITY_WRITE_GAPS=1 cargo test --test upstream_parity`.
//! Print every mismatch for some rules with
//! `PARITY_SHOW=no-unused-props cargo test --test upstream_parity -- --nocapture`.

use oxvelte::linter::{apply_fixes, LintDiagnostic, Linter, RuleConfig};
use rayon::prelude::*;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const ROOT: &str = "fixtures/linter";
const GAPS_FILE: &str = "fixtures/parity-gaps.txt";

/// Rules that need the Svelte compiler or are out of scope by design (see README).
const EXCLUDED_RULES: &[&str] = &[
    "@typescript-eslint",
    "indent",
    "no-unused-svelte-ignore",
    "valid-compile",
];

#[derive(Debug, Deserialize)]
struct ExpectedError {
    message: String,
    line: usize,
    column: usize,
}

type Reported = (usize, usize, String);

fn is_input(name: &str) -> bool {
    name.starts_with('+')
        || [
            "input.svelte",
            "input.svelte.js",
            "input.svelte.ts",
            "input.js",
            "input.ts",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

fn collect_inputs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('_') {
            continue;
        }
        if path.is_dir() {
            collect_inputs(&path, out);
        } else if is_input(&name) {
            out.push(path);
        }
    }
}

/// `foo-input.svelte` + `errors.yaml` -> `foo-errors.yaml`; `+page.svelte` -> `errors.yaml`.
fn sibling(input: &Path, suffix: &str) -> PathBuf {
    let name = input.file_name().unwrap().to_string_lossy();
    let prefix = if name.starts_with('+') {
        ""
    } else {
        &name[..name.rfind("input.").unwrap()]
    };
    input.with_file_name(format!("{prefix}{suffix}"))
}

fn sibling_or_dir_default(input: &Path, suffix: &str) -> Option<serde_json::Value> {
    [
        sibling(input, suffix),
        input.with_file_name(format!("_{suffix}")),
    ]
    .iter()
    .find_map(|path| std::fs::read_to_string(path).ok())
    .map(|text| serde_json::from_str(&text).expect("fixture JSON"))
}

/// Upstream skips fixtures whose requirements the installed packages don't meet.
/// We model the current toolchain: Svelte 5, ESLint 10, latest TypeScript.
fn requirements_met(input: &Path) -> bool {
    let Some(requirements) = sibling_or_dir_default(input, "requirements.json") else {
        return true;
    };
    requirements
        .as_object()
        .unwrap()
        .iter()
        .all(|(package, range)| {
            let range = range.as_str().unwrap_or_default();
            match package.as_str() {
                "svelte" => range
                    .split("||")
                    .any(|part| part.trim().starts_with(">=") || part.trim().starts_with("^5")),
                "eslint" => range.starts_with(">=") || range.starts_with("^10"),
                "@typescript-eslint/parser" => !range.starts_with('<'),
                _ => true,
            }
        })
}

fn load_config(input: &Path) -> RuleConfig {
    let Some(json) = sibling_or_dir_default(input, "config.json") else {
        return RuleConfig::default();
    };
    RuleConfig {
        options: json.get("options").cloned(),
        settings: json.get("settings").cloned(),
    }
}

fn lint(linter: &Linter, rule: &str, source: &str, path: &Path) -> Vec<LintDiagnostic> {
    let config = load_config(path);
    let path = path.to_string_lossy();
    let mut diagnostics = if path.ends_with(".svelte") {
        let alloc = oxc::allocator::Allocator::default();
        let parsed = oxvelte::parser::parse(source, &alloc);
        linter.lint_with_config_and_path(&parsed.ast, source, config, &path)
    } else if path.ends_with(".svelte.js") || path.ends_with(".svelte.ts") {
        linter.lint_svelte_script_with_config_and_path(source, path.ends_with(".ts"), config, &path)
    } else {
        linter.lint_script_with_config_and_path(source, config, &path)
    };
    let rule_name = format!("svelte/{rule}");
    diagnostics.retain(|d| d.rule_name == rule_name);
    diagnostics
}

/// 1-based line and UTF-16 column, as ESLint reports them.
fn line_column(source: &str, offset: u32) -> (usize, usize) {
    let before = &source[..offset as usize];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    (
        before.matches('\n').count() + 1,
        before[line_start..].encode_utf16().count() + 1,
    )
}

fn check(linter: &Linter, rule: &str, valid: bool, input: &Path) -> Result<(), String> {
    let source = std::fs::read_to_string(input).unwrap();
    let runes = sibling_or_dir_default(input, "config.json").and_then(|json| {
        json.pointer("/languageOptions/parserOptions/svelteFeatures/runes")?
            .as_bool()
    });
    let configured = Linter::all().with_runes(runes);
    let linter = if runes.is_some() { &configured } else { linter };
    let diagnostics = lint(linter, rule, &source, input);

    let mut actual: Vec<Reported> = diagnostics
        .iter()
        .map(|d| {
            let (line, column) = line_column(&source, d.span.start);
            (line, column, d.message.clone())
        })
        .collect();
    actual.sort();

    let mut expected: Vec<Reported> = Vec::new();
    if !valid {
        let Ok(yaml) = std::fs::read_to_string(sibling(input, "errors.yaml")) else {
            // Local fixtures without expectations only assert that the rule fires.
            return if actual.is_empty() {
                Err("expected a diagnostic".into())
            } else {
                Ok(())
            };
        };
        // Some messages contain the fixture's path in the upstream repository.
        let yaml = yaml.replace("tests/fixtures/rules/", "fixtures/linter/");
        let errors: Vec<ExpectedError> = serde_yaml_ng::from_str(&yaml).expect("errors.yaml");
        expected = errors
            .into_iter()
            .map(|e| (e.line, e.column, e.message))
            .collect();
        expected.sort();
    }

    let mut problems = String::new();
    for item in expected.iter().filter(|e| !actual.contains(e)) {
        problems.push_str(&format!(
            "    missing    {}:{} {}\n",
            item.0, item.1, item.2
        ));
    }
    for item in actual.iter().filter(|a| !expected.contains(a)) {
        problems.push_str(&format!(
            "    unexpected {}:{} {}\n",
            item.0, item.1, item.2
        ));
    }
    if problems.is_empty() && expected.len() != actual.len() {
        problems.push_str(&format!(
            "    count      expected {}, got {}\n",
            expected.len(),
            actual.len()
        ));
    }

    let extension = if input.to_string_lossy().ends_with(".svelte.js") {
        "svelte.js"
    } else {
        input.extension().unwrap().to_str().unwrap()
    };
    if let Ok(output) = std::fs::read_to_string(sibling(input, &format!("output.{extension}"))) {
        let fixed = apply_fixes(&source, &diagnostics);
        if fixed != output {
            let line = fixed
                .lines()
                .zip(output.lines())
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            problems.push_str(&format!(
                "    fix        line {}: expected {:?}, got {:?}\n",
                line + 1,
                output.lines().nth(line).unwrap_or_default(),
                fixed.lines().nth(line).unwrap_or_default(),
            ));
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

#[test]
fn matches_upstream_fixtures() {
    let mut cases = Vec::new();
    for entry in std::fs::read_dir(ROOT).unwrap().flatten() {
        let rule = entry.file_name().to_string_lossy().to_string();
        if !entry.path().is_dir() || EXCLUDED_RULES.contains(&rule.as_str()) {
            continue;
        }
        for (kind, valid) in [("valid", true), ("invalid", false)] {
            let mut inputs = Vec::new();
            collect_inputs(&entry.path().join(kind), &mut inputs);
            cases.extend(
                inputs
                    .into_iter()
                    .filter(|input| requirements_met(input))
                    .map(|input| (rule.clone(), valid, input)),
            );
        }
    }
    assert!(cases.len() > 1000, "fixtures not found");

    let linter = Linter::all();
    let mut failures: Vec<(String, String)> = cases
        .par_iter()
        .filter_map(|(rule, valid, input)| {
            let name = input
                .strip_prefix(ROOT)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            check(&linter, rule, *valid, input).err().map(|e| (name, e))
        })
        .collect();
    failures.sort();

    if let Ok(filter) = std::env::var("PARITY_SHOW") {
        for (name, problems) in &failures {
            if filter == "all"
                || filter
                    .split(',')
                    .any(|r| name.starts_with(&format!("{r}/")))
            {
                println!("{name}\n{problems}");
            }
        }
    }

    println!("{} fixtures, {} gaps", cases.len(), failures.len());
    let failing: BTreeSet<&str> = failures.iter().map(|(name, _)| name.as_str()).collect();
    let gaps_text = std::fs::read_to_string(GAPS_FILE).unwrap_or_default();
    if std::env::var_os("PARITY_WRITE_GAPS").is_some() {
        let mut text: String = gaps_text
            .lines()
            .take_while(|line| line.starts_with('#'))
            .map(|line| format!("{line}\n"))
            .collect();
        for name in &failing {
            text.push_str(name);
            text.push('\n');
        }
        std::fs::write(GAPS_FILE, text).unwrap();
        return;
    }

    let known: BTreeSet<&str> = gaps_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let regressions: Vec<String> = failures
        .iter()
        .filter(|(name, _)| !known.contains(name.as_str()))
        .map(|(name, problems)| format!("  {name}\n{problems}"))
        .collect();
    let stale: Vec<&&str> = known
        .iter()
        .filter(|name| !failing.contains(**name))
        .collect();
    assert!(
        regressions.is_empty(),
        "{} fixtures no longer match upstream:\n{}",
        regressions.len(),
        regressions.join("\n")
    );
    assert!(
        stale.is_empty(),
        "these now match upstream, remove them from {GAPS_FILE}: {stale:#?}"
    );
}
