//! Finds the class, ID and type selectors in a rule's selector, split up the
//! way postcss-selector-parser does it. That parser also accepts selectors that
//! aren't valid CSS, like SCSS placeholders and interpolations.

use super::postcss::Syntax;
use oxc::span::Span;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SelectorKind {
    Class,
    Id,
    Type,
}

pub(super) struct SimpleSelector {
    pub(super) kind: SelectorKind,
    pub(super) name: String,
    /// Position in the selector text, including the `.` or `#`.
    pub(super) span: Span,
}

/// Collect the simple selectors of `selector`. The ones inside `:global(...)`
/// are left out unless `include_global` is set.
pub(super) fn simple_selectors(
    selector: &str,
    syntax: Syntax,
    include_global: bool,
) -> Vec<SimpleSelector> {
    let mut scanner = Scanner {
        text: selector,
        bytes: selector.as_bytes(),
        syntax,
        include_global,
        position: 0,
        found: Vec::new(),
    };
    while scanner.position < scanner.bytes.len() {
        scanner.scan_list(true);
        // A `)` without an opening one.
        scanner.position += 1;
    }
    scanner.found
}

struct Scanner<'s> {
    text: &'s str,
    bytes: &'s [u8],
    syntax: Syntax,
    include_global: bool,
    position: usize,
    found: Vec<SimpleSelector>,
}

impl Scanner<'_> {
    fn peek(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.position + offset).copied()
    }

    fn skip_past(&mut self, end: &str) {
        self.position = self.text[self.position..]
            .find(end)
            .map_or(self.bytes.len(), |index| self.position + index + end.len());
    }

    /// Scan up to the end or an unmatched `)`.
    fn scan_list(&mut self, collect: bool) {
        while let Some(byte) = self.peek(0) {
            match byte {
                b')' => return,
                b'(' => self.skip_group(),
                b'[' => self.skip_attribute(),
                b'"' | b'\'' => self.skip_string(byte),
                b'/' if self.peek(1) == Some(b'*') => {
                    self.position += 2;
                    self.skip_past("*/");
                }
                b'/' if self.syntax == Syntax::Scss && self.peek(1) == Some(b'/') => {
                    self.skip_past("\n");
                }
                // A named combinator like `/deep/`.
                b'/' => {
                    self.position += 1;
                    self.skip_past("/");
                }
                b':' => self.scan_pseudo(collect),
                _ if is_delimiter(byte) => self.position += 1,
                _ => {
                    let word = self.read_word();
                    // `svg|a`: the word is a namespace.
                    if self.peek(0) != Some(b'|') {
                        self.add_word(word, collect, false);
                    }
                }
            }
        }
    }

    fn scan_pseudo(&mut self, collect: bool) {
        while self.peek(0) == Some(b':') {
            self.position += 1;
        }
        let colons_end = self.position;
        let word = self.read_word();
        let name_end = self.add_word(word, collect, true);
        if self.peek(0) != Some(b'(') {
            return;
        }
        let is_global = self.text[..colons_end].ends_with(':')
            && !self.text[..colons_end].ends_with("::")
            && &self.text[colons_end..name_end] == "global";
        self.position += 1;
        self.scan_list(collect && (self.include_global || !is_global));
        self.position += 1;
    }

    /// Skip `(...)` that doesn't belong to a pseudo selector.
    fn skip_group(&mut self) {
        self.position += 1;
        self.scan_list(false);
        self.position += 1;
    }

    fn skip_attribute(&mut self) {
        while let Some(byte) = self.peek(0) {
            match byte {
                b']' => {
                    self.position += 1;
                    return;
                }
                b'"' | b'\'' => self.skip_string(byte),
                _ => self.position += 1,
            }
        }
    }

    fn skip_string(&mut self, quote: u8) {
        self.position += 1;
        while let Some(byte) = self.peek(0) {
            self.position += if byte == b'\\' { 2 } else { 1 };
            if byte == quote {
                return;
            }
        }
    }

    fn read_word(&mut self) -> Span {
        let start = self.position;
        while let Some(byte) = self.peek(0).filter(|&byte| !is_delimiter(byte)) {
            self.position += 1;
            if byte == b'\\' {
                self.position += escape_len(&self.text[self.position..]);
            }
        }
        Span::new(start as u32, self.position as u32)
    }

    /// Split a word like `a.b#c` and add its parts. Returns the end of the first
    /// part, which isn't added when it is the name of a pseudo selector.
    fn add_word(&mut self, word: Span, collect: bool, is_pseudo: bool) -> usize {
        let text = word.source_text(self.text);
        let mut starts = vec![0];
        if !is_keyframe_percentage(text) {
            let bytes = text.as_bytes();
            let mut index = 0;
            while index < bytes.len() {
                let splits = match bytes[index] {
                    b'\\' => {
                        index += 2;
                        continue;
                    }
                    b'.' => true,
                    b'#' => bytes.get(index + 1) != Some(&b'{'),
                    _ => false,
                };
                if splits && index > 0 {
                    starts.push(index);
                }
                index += 1;
            }
        }
        for (i, &start) in starts.iter().enumerate() {
            let end = starts.get(i + 1).copied().unwrap_or(text.len());
            let part = &text[start..end];
            if !collect || part.is_empty() || (is_pseudo && i == 0) {
                continue;
            }
            let (kind, name) = if let Some(class) = part.strip_prefix('.') {
                (SelectorKind::Class, class)
            } else if let Some(id) = part.strip_prefix('#').filter(|id| !id.starts_with('{')) {
                (SelectorKind::Id, id)
            } else {
                (SelectorKind::Type, part)
            };
            self.found.push(SimpleSelector {
                kind,
                name: unescape(name),
                span: Span::new(word.start + start as u32, word.start + end as u32),
            });
        }
        word.start as usize + starts.get(1).copied().unwrap_or(text.len())
    }
}

/// Bytes that end a word. `$`, `^` and `=` are missing because words continue after them.
fn is_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace() || b"&*!,:;()[]'\"+|~>/".contains(&byte)
}

/// `12.5%` in `@keyframes` is one part, not a class.
fn is_keyframe_percentage(word: &str) -> bool {
    let is_digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    word.strip_suffix('%')
        .and_then(|number| number.split_once('.'))
        .is_some_and(|(integer, fraction)| is_digits(integer) && is_digits(fraction))
}

/// Length of an escape sequence after its backslash.
fn escape_len(text: &str) -> usize {
    let digits = text
        .bytes()
        .take(6)
        .take_while(u8::is_ascii_hexdigit)
        .count();
    if digits == 0 {
        return text.chars().next().map_or(0, char::len_utf8);
    }
    digits + usize::from(digits < 6 && text[digits..].starts_with(' '))
}

fn unescape(name: &str) -> String {
    let mut result = String::with_capacity(name.len());
    let mut rest = name;
    while let Some((before, after)) = rest.split_once('\\') {
        result.push_str(before);
        let (escape, remaining) = after.split_at(escape_len(after));
        match u32::from_str_radix(escape.trim_end(), 16) {
            Ok(code) => result.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)),
            Err(_) => result.push_str(escape),
        }
        rest = remaining;
    }
    result + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(selector: &str, include_global: bool) -> Vec<(String, String)> {
        simple_selectors(selector, Syntax::Css, include_global)
            .into_iter()
            .map(|found| {
                let text = found.span.source_text(selector).to_string();
                (found.name, text)
            })
            .collect()
    }

    #[test]
    fn splits_compound_selectors() {
        let pair = |name: &str, text: &str| (name.to_string(), text.to_string());
        assert_eq!(
            found("div#i.md\\:w:not(.b) > [c='.d'] /* .e */ *", false),
            [
                pair("div", "div"),
                pair("i", "#i"),
                pair("md:w", ".md\\:w"),
                pair("b", ".b"),
            ]
        );
    }

    #[test]
    fn skips_global_selectors() {
        assert!(found(":global(.a .b)", false).is_empty());
        assert_eq!(found(":global(.a .b)", true).len(), 2);
    }
}
