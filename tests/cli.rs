//! End-to-end checks of the `oxvelte` binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Project(PathBuf);

impl Project {
    fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            std::fs::write(dir.join(file), text).unwrap();
        }
        Self(dir)
    }

    fn lint(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_oxvelte"))
            .arg("lint")
            .args(args)
            .arg(&self.0)
            .output()
            .unwrap()
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.0.join(file)).unwrap()
    }
}

fn rules(output: &Output) -> Vec<String> {
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    json.as_array()
        .unwrap()
        .iter()
        .map(|d| d["rule"].as_str().unwrap().to_string())
        .collect()
}

const BUTTON: &str = "<button>hi</button>\n";

#[test]
fn config_enables_rules_outside_the_recommended_set() {
    let config = r#"{ "rules": { "svelte/button-has-type": "error" } }"#;
    let with_config = Project::new(
        "config-on",
        &[("A.svelte", BUTTON), ("oxvelte.config.json", config)],
    );
    let output = with_config.lint(&["--json"]);
    assert_eq!(rules(&output), ["svelte/button-has-type"]);
    assert_eq!(output.status.code(), Some(1));

    let empty = [("A.svelte", BUTTON), ("oxvelte.config.json", "{}")];
    let output = Project::new("config-empty", &empty).lint(&["--json"]);
    assert!(rules(&output).is_empty());
}

#[test]
fn broken_config_is_an_error() {
    let project = Project::new(
        "config-broken",
        &[
            ("A.svelte", BUTTON),
            ("oxvelte.config.json", "{ \"rules\": "),
        ],
    );
    let output = project.lint(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("oxvelte.config.json"));
}

#[test]
fn all_rules_skips_deprecated_rules_unless_configured() {
    let slot = "<script>\n\tconst x = foo();\n</script>\n\n<slot name={x} />\n";
    let deprecated = "svelte/no-dynamic-slot-name".to_string();

    let project = Project::new(
        "deprecated-default",
        &[("A.svelte", slot), ("oxvelte.config.json", "{}")],
    );
    assert!(!rules(&project.lint(&["--json", "--all-rules"])).contains(&deprecated));

    let config = r#"{ "rules": { "svelte/no-dynamic-slot-name": "warn" } }"#;
    let project = Project::new(
        "deprecated-on",
        &[("A.svelte", slot), ("oxvelte.config.json", config)],
    );
    assert!(rules(&project.lint(&["--json", "--all-rules"])).contains(&deprecated));
}

#[test]
fn fix_rewrites_files_and_only_reports_what_is_left() {
    let before = "<script>\n\tlet a = 1;\n</script>\n\n<p>{ a }</p>\n<Foo a={a} />\n{@html a}\n";
    let after = "<script>\n\tconst a = 1;\n</script>\n\n<p>{a}</p>\n<Foo {a} />\n{@html a}\n";
    let project = Project::new(
        "fix",
        &[("A.svelte", before), ("oxvelte.config.json", "{}")],
    );

    project.lint(&["--all-rules"]);
    assert_eq!(project.read("A.svelte"), before, "no writes without --fix");

    let output = project.lint(&["--all-rules", "--fix", "--json"]);
    assert_eq!(project.read("A.svelte"), after);
    assert_eq!(rules(&output), ["svelte/no-at-html-tags"]);
}

/// Lint `source` with only `rule` reported.
fn lint_with(name: &str, rule: &str, source: &str) -> Vec<serde_json::Value> {
    let output = Project::new(name, &[("A.svelte", source)]).lint(&["--json", "--all-rules"]);
    let json: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    json.into_iter().filter(|d| d["rule"] == rule).collect()
}

#[test]
fn columns_are_utf16_code_units() {
    let source = "💥 {@html x}\n";
    let found = lint_with("utf16", "svelte/no-at-html-tags", source);
    assert_eq!(found[0]["column"], 4);
}

#[test]
fn directive_comments_suppress_rules() {
    let rule = "svelte/no-at-html-tags";
    for (name, source) in [
        (
            "next-line",
            "<!-- eslint-disable-next-line svelte/no-at-html-tags -- trusted -->\n{@html x}\n",
        ),
        (
            "described",
            "<!-- eslint-disable-next-line -- trusted input -->\n{@html x}\n",
        ),
        (
            "config",
            "<script>\n/* eslint svelte/no-at-html-tags: \"off\" */\n</script>\n{@html x}\n",
        ),
    ] {
        assert!(lint_with(name, rule, source).is_empty(), "{source}");
    }
    let other = "<!-- eslint-disable-next-line html-tags -->\n{@html x}\n";
    assert_eq!(lint_with("other-rule", rule, other).len(), 1);
}

#[test]
fn class_directive_names_keep_tailwind_syntax() {
    let source = "<p class:w-[10px]={a} class:!p-0={b}></p>\n";
    let messages: Vec<_> = lint_with("tailwind", "svelte/no-unused-class-name", source)
        .iter()
        .map(|d| d["message"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        messages,
        [r#"Unused class "w-[10px]"."#, r#"Unused class "!p-0"."#]
    );
}

#[test]
fn prefer_const_sees_writes_anywhere_in_the_template() {
    let rule = "svelte/prefer-const";
    for (name, template) in [
        ("spread", "<form {...enhance(() => { a = 2; })}></form>"),
        ("const-tag", "{#if true}{@const b = (a = 2)}{b}{/if}"),
    ] {
        let source = format!("<script>\nlet a = 1;\n</script>\n{template}{{a}}\n");
        assert!(lint_with(name, rule, &source).is_empty(), "{source}");
    }
    let source =
        "<script>\nfunction f(xs) { for (let x of xs) g(x); let y; y = 1; return y; }\n</script>\n";
    assert_eq!(lint_with("prefer-const-deferred", rule, source).len(), 2);
}

#[test]
fn unresolvable_svelte_version_does_not_turn_rules_off() {
    let source = "<script>\nconst a = $derived.by(() => b);\n</script>\n";
    for (name, version, expected) in [
        ("catalog", "catalog:", 1),
        ("svelte-5", "^5.0.0", 1),
        ("svelte-4", "^4.0.0", 0),
    ] {
        let package = format!(r#"{{ "devDependencies": {{ "svelte": "{version}" }} }}"#);
        let project = Project::new(name, &[("A.svelte", source), ("package.json", &package)]);
        let found = rules(&project.lint(&["--json", "--all-rules"]));
        let count = found
            .iter()
            .filter(|rule| *rule == "svelte/prefer-derived-over-derived-by")
            .count();
        assert_eq!(count, expected, "{version}");
    }
}

#[test]
fn script_positions_survive_generics_with_angle_brackets() {
    let source =
        "<script lang=\"ts\" generics=\"T extends Array<string>\">\n  $inspect(a);\n</script>\n";
    let found = lint_with("generics", "svelte/no-inspect", source);
    assert_eq!(
        (&found[0]["line"], &found[0]["column"]),
        (&2.into(), &3.into())
    );
}

#[test]
fn event_attributes_only_accept_stores_in_svelte_5() {
    let source = include_str!(
        "../fixtures/linter/require-store-reactive-access/invalid/ts/ts-callable-store02-input.svelte"
    );
    for (version, expected) in [("^4.0.0", 2), ("^5.0.0", 0)] {
        let package = format!(r#"{{ "devDependencies": {{ "svelte": "{version}" }} }}"#);
        let project = Project::new(
            &format!("event-stores-{expected}"),
            &[("A.svelte", source), ("package.json", &package)],
        );
        let output = project.lint(&["--json", "--all-rules"]);
        let reports = rules(&output)
            .into_iter()
            .filter(|rule| rule == "svelte/require-store-reactive-access")
            .count();
        assert_eq!(reports, expected, "svelte {version}");
    }
}

#[test]
fn svelte_version_is_found_above_the_current_directory() {
    let source = "<script>\nconst a = $derived.by(() => b);\n</script>\n";
    let package = r#"{ "devDependencies": { "svelte": "^4.0.0" } }"#;
    let project = Project::new("monorepo", &[("package.json", package)]);
    let app = project.0.join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("A.svelte"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_oxvelte"))
        .args(["lint", "--json", "--all-rules", "A.svelte"])
        .current_dir(&app)
        .output()
        .unwrap();
    let found = rules(&output);
    assert!(!found.contains(&"svelte/prefer-derived-over-derived-by".to_string()));
}

#[test]
fn lib_imports_resolve_from_inside_the_project() {
    let source = "<script lang=\"ts\">\nimport { count } from '$lib/stores';\n</script>\n{count}\n";
    let project = Project::new("lib-alias", &[]);
    let (lib, routes) = (project.0.join("src/lib"), project.0.join("src/routes"));
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::create_dir_all(&routes).unwrap();
    let store = "import { writable } from 'svelte/store';\nexport const count = writable(0);\n";
    std::fs::write(lib.join("stores.ts"), store).unwrap();
    std::fs::write(routes.join("A.svelte"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_oxvelte"))
        .args(["lint", "--json", "--all-rules", "A.svelte"])
        .current_dir(&routes)
        .output()
        .unwrap();
    let found = rules(&output);
    assert!(found.contains(&"svelte/require-store-reactive-access".to_string()));
}

#[test]
fn arrow_bodies_are_not_statements() {
    let source = "<script>\nconst f = () => store.subscribe(g);\nstore.subscribe(g);\n</script>\n";
    let found = lint_with("arrow-body", "svelte/no-ignored-unsubscribe", source);
    let lines: Vec<_> = found.iter().map(|d| d["line"].as_u64().unwrap()).collect();
    assert_eq!(lines, [3]);
}
