//! Names in rule options, given exactly or as a `/regex/flags` string.

use regex::{Regex, RegexBuilder};

pub(super) enum NamePattern {
    Exact(String),
    Regex(Regex),
}

impl NamePattern {
    /// `/regex/flags`, or an exact name.
    pub(super) fn parse(pattern: &str) -> Option<Self> {
        let regex = pattern
            .strip_prefix('/')
            .and_then(|rest| rest.rsplit_once('/'))
            .filter(|(body, flags)| {
                !body.is_empty() && flags.chars().all(|flag| flag.is_ascii_alphabetic())
            });
        let Some((body, flags)) = regex else {
            return Some(Self::Exact(pattern.to_string()));
        };
        RegexBuilder::new(body)
            .case_insensitive(flags.contains('i'))
            .multi_line(flags.contains('m'))
            .dot_matches_new_line(flags.contains('s'))
            .build()
            .ok()
            .map(Self::Regex)
    }

    pub(super) fn matches(&self, key: &str) -> bool {
        match self {
            Self::Exact(name) => name == key,
            Self::Regex(regex) => regex.is_match(key),
        }
    }
}

/// The valid patterns in an array option.
pub(super) fn name_patterns(option: Option<&serde_json::Value>) -> Vec<NamePattern> {
    option
        .and_then(|patterns| patterns.as_array())
        .into_iter()
        .flatten()
        .filter_map(|pattern| NamePattern::parse(pattern.as_str()?))
        .collect()
}
