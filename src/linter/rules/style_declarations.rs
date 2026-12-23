//! Parser for the CSS declarations in a `style` attribute.
//!
//! Follows the tokenizer and safe parser of PostCSS, which upstream uses. A `{mustache}`
//! counts as one word.

use oxc::span::Span;

pub(super) enum StyleNode {
    Declaration(StyleDeclaration),
    Comment(Span),
    /// A mustache outside of any declaration, as an index into the given mustaches.
    Mustache(usize),
}

pub(super) struct StyleDeclaration {
    /// Includes the closing semicolon.
    pub(super) span: Span,
    pub(super) property: String,
    pub(super) value: Span,
    pub(super) important: bool,
    /// Whether a mustache is part of anything but the value.
    pub(super) has_mustache_outside_value: bool,
}

/// Parse the CSS at `span`, which contains `mustaches`.
/// Returns `None` if it isn't a plain list of declarations.
pub(super) fn parse_style(source: &str, span: Span, mustaches: &[Span]) -> Option<Vec<StyleNode>> {
    let mut parser = Parser {
        css: span.source_text(source),
        offset: span.start,
        nodes: Vec::new(),
    };
    parser.parse()?;

    let mut nodes = Vec::new();
    let mut remaining = mustaches.iter().enumerate().peekable();
    for mut node in parser.nodes {
        let span = node.span(mustaches);
        while let Some((index, mustache)) = remaining.next_if(|(_, m)| m.start < span.end) {
            if mustache.end <= span.start {
                nodes.push(StyleNode::Mustache(index));
                continue;
            }
            let StyleNode::Declaration(declaration) = &mut node else {
                return None;
            };
            let value = declaration.value;
            if !(value.start <= mustache.start && mustache.start < value.end) {
                declaration.has_mustache_outside_value = true;
            }
        }
        nodes.push(node);
    }
    nodes.extend(remaining.map(|(index, _)| StyleNode::Mustache(index)));
    Some(nodes)
}

impl StyleNode {
    pub(super) fn span(&self, mustaches: &[Span]) -> Span {
        match self {
            Self::Declaration(declaration) => declaration.span,
            Self::Comment(span) => *span,
            Self::Mustache(index) => mustaches[*index],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Space,
    Word,
    String,
    Brackets,
    AtWord,
    Comment,
    /// One of `[]{}:;()`.
    Punctuation(u8),
}

#[derive(Clone, Copy)]
struct Token {
    kind: TokenKind,
    start: usize,
    end: usize,
}

impl Token {
    fn is(&self, punctuation: u8) -> bool {
        self.kind == TokenKind::Punctuation(punctuation)
    }

    fn is_trivia(&self) -> bool {
        matches!(self.kind, TokenKind::Space | TokenKind::Comment)
    }
}

struct Parser<'s> {
    css: &'s str,
    offset: u32,
    nodes: Vec<StyleNode>,
}

impl Parser<'_> {
    fn text(&self, token: &Token) -> &str {
        &self.css[token.start..token.end]
    }

    fn file_span(&self, start: usize, end: usize) -> Span {
        Span::new(self.offset + start as u32, self.offset + end as u32)
    }

    fn parse(&mut self) -> Option<()> {
        let tokens = join_mustaches(tokenize(self.css));
        let mut i = 0;
        while let Some(token) = tokens.get(i) {
            match token.kind {
                TokenKind::Space | TokenKind::Punctuation(b';') => i += 1,
                TokenKind::Comment => {
                    let span = self.file_span(token.start, token.end);
                    self.nodes.push(StyleNode::Comment(span));
                    i += 1;
                }
                TokenKind::AtWord => return None,
                _ => i += self.parse_statement(&tokens[i..]),
            }
        }
        Some(())
    }

    /// Parse up to the next `;`. Returns the number of tokens used.
    fn parse_statement(&mut self, tokens: &[Token]) -> usize {
        let is_custom_property = self.text(&tokens[0]).starts_with("--");
        let mut closing = Vec::new();
        let mut has_colon = false;
        for (i, token) in tokens.iter().enumerate() {
            match token.kind {
                TokenKind::Punctuation(b'(') => closing.push(b')'),
                TokenKind::Punctuation(b'[') => closing.push(b']'),
                TokenKind::Punctuation(b';') if closing.is_empty() => {
                    if has_colon {
                        self.parse_declaration(&tokens[..=i], is_custom_property);
                    }
                    return i + 1;
                }
                TokenKind::Punctuation(b':') if closing.is_empty() => has_colon = true,
                TokenKind::Punctuation(ch) if closing.last() == Some(&ch) => {
                    closing.pop();
                }
                _ => {}
            }
        }
        if !has_colon {
            return tokens.len();
        }
        let used = if is_custom_property {
            tokens
        } else {
            trim_end(tokens, Token::is_trivia)
        };
        self.parse_declaration(used, is_custom_property);
        used.len()
    }

    fn parse_declaration(&mut self, tokens: &[Token], is_custom_property: bool) {
        let Some(first_word) = tokens.iter().position(|t| t.kind == TokenKind::Word) else {
            return;
        };
        if tokens.len() == 1 {
            return;
        }
        let end = trim_end(tokens, |t| t.kind == TokenKind::Space)
            .last()
            .map_or(0, |t| t.end);
        let tokens = match tokens.split_last() {
            Some((last, rest)) if last.is(b';') => rest,
            _ => tokens,
        };

        let start = tokens[first_word].start;
        let property_len = tokens[first_word..]
            .iter()
            .take_while(|t| !t.is(b':') && !t.is_trivia())
            .count();
        let property_end = tokens[first_word + property_len - 1].end;
        let property = &self.css[start..property_end];
        // `*color` and `_color` are old browser hacks.
        let property = property.strip_prefix(['*', '_']).unwrap_or(property);

        let after_property = &tokens[first_word + property_len..];
        let colon = after_property.iter().position(|t| t.is(b':'));
        let value_start = colon.map_or(property_end, |i| after_property[i].end);
        let value = &after_property[colon.map_or(after_property.len(), |i| i + 1)..];
        let leading_trivia = value.iter().take_while(|t| t.is_trivia()).count();
        let (value, next) = self.split_missed_semicolon(&value[leading_trivia..]);

        let is_ignored = |t: &Token| !is_custom_property && t.is_trivia();
        let value_span = match (value.first(), trim_end(value, is_ignored).last()) {
            (Some(first), Some(last)) => self.file_span(first.start, last.end),
            _ => self.file_span(value_start, value_start),
        };
        self.nodes.push(StyleNode::Declaration(StyleDeclaration {
            span: self.file_span(start, end),
            property: property.to_string(),
            value: value_span,
            important: self.is_important(value),
            has_mustache_outside_value: false,
        }));
        if !next.is_empty() {
            self.parse_declaration(next, false);
        }
    }

    /// Split `red width: 1px` before `width`.
    fn split_missed_semicolon<'t>(&self, value: &'t [Token]) -> (&'t [Token], &'t [Token]) {
        let next = self
            .find_colon(value)
            .and_then(|colon| {
                value[..colon]
                    .iter()
                    .rposition(|t| t.kind == TokenKind::Word)
            })
            .filter(|&next| next > 0);
        match next {
            Some(next) => {
                let current = trim_end(&value[..next], |t| t.kind == TokenKind::Space);
                (current, &value[next..])
            }
            None => (value, &[]),
        }
    }

    fn find_colon(&self, tokens: &[Token]) -> Option<usize> {
        let mut depth = 0;
        for (i, token) in tokens.iter().enumerate() {
            match token.kind {
                TokenKind::Punctuation(b'(') => depth += 1,
                TokenKind::Punctuation(b')') => depth -= 1,
                // `progid:` starts an old Internet Explorer filter.
                TokenKind::Punctuation(b':')
                    if depth == 0 && i > 0 && self.text(&tokens[i - 1]) != "progid" =>
                {
                    return Some(i);
                }
                _ => {}
            }
        }
        None
    }

    fn is_important(&self, value: &[Token]) -> bool {
        let Some((last, rest)) = trim_end(value, Token::is_trivia).split_last() else {
            return false;
        };
        let text = self.text(last);
        text.eq_ignore_ascii_case("!important")
            || (text.eq_ignore_ascii_case("important")
                && trim_end(rest, Token::is_trivia)
                    .last()
                    .is_some_and(|t| self.text(t) == "!"))
    }
}

fn trim_end(tokens: &[Token], skip: impl Fn(&Token) -> bool) -> &[Token] {
    let len = tokens.iter().rposition(|t| !skip(t)).map_or(0, |i| i + 1);
    &tokens[..len]
}

/// Join the tokens between matching curly braces into one word.
fn join_mustaches(tokens: Vec<Token>) -> Vec<Token> {
    let mut joined: Vec<Token> = Vec::with_capacity(tokens.len());
    let mut depth = 0;
    for token in tokens {
        let is_inside = depth != 0;
        match token.kind {
            TokenKind::Punctuation(b'{') => depth += 1,
            TokenKind::Punctuation(b'}') => depth -= 1,
            _ => {}
        }
        match joined.last_mut() {
            Some(word) if is_inside => {
                if token.kind != TokenKind::Space {
                    word.end = token.end;
                }
            }
            _ if depth != 0 => joined.push(Token {
                kind: TokenKind::Word,
                ..token
            }),
            _ => joined.push(token),
        }
    }
    joined
}

fn is_css_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\t' | b'\r' | 0x0c)
}

fn tokenize(css: &str) -> Vec<Token> {
    let bytes = css.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let (kind, mut end) = next_token(css, pos);
        while !css.is_char_boundary(end) {
            end += 1;
        }
        tokens.push(Token {
            kind,
            start: pos,
            end,
        });
        pos = end;
    }
    tokens
}

/// The kind and end of the token at `pos`.
fn next_token(css: &str, pos: usize) -> (TokenKind, usize) {
    let bytes = css.as_bytes();
    let find = |from: usize, matches: &dyn Fn(usize) -> bool| {
        (from..bytes.len())
            .find(|&i| matches(i))
            .unwrap_or(bytes.len())
    };
    let byte = bytes[pos];
    match byte {
        _ if is_css_space(byte) => (
            TokenKind::Space,
            find(pos + 1, &|i| !is_css_space(bytes[i])),
        ),
        b'[' | b']' | b'{' | b'}' | b':' | b';' | b')' => (TokenKind::Punctuation(byte), pos + 1),
        b'(' => match brackets_end(css, pos) {
            Some(end) => (TokenKind::Brackets, end),
            None => (TokenKind::Punctuation(byte), pos + 1),
        },
        b'\'' | b'"' => {
            // An unclosed quote only takes the next character with it.
            let end =
                find_unescaped(bytes, pos + 1, byte).map_or((pos + 2).min(bytes.len()), |i| i + 1);
            (TokenKind::String, end)
        }
        b'@' => (
            TokenKind::AtWord,
            find(pos + 1, &|i| {
                is_css_space(bytes[i]) || b"\"#'()/;[\\]{}".contains(&bytes[i])
            }),
        ),
        b'\\' => (TokenKind::Word, escape_end(bytes, pos)),
        b'/' if bytes.get(pos + 1) == Some(&b'*') => {
            let end = css[pos + 2..]
                .find("*/")
                .map_or(bytes.len(), |i| pos + 2 + i + 2);
            (TokenKind::Comment, end)
        }
        _ => (
            TokenKind::Word,
            find(pos + 1, &|i| {
                is_css_space(bytes[i])
                    || b"!\"#'():;@[\\]{}".contains(&bytes[i])
                    || bytes[i..].starts_with(b"/*")
            }),
        ),
    }
}

fn find_unescaped(bytes: &[u8], from: usize, wanted: u8) -> Option<usize> {
    (from..bytes.len()).find(|&i| {
        let backslashes = bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count();
        bytes[i] == wanted && backslashes % 2 == 0
    })
}

/// End of a `(…)` that can be one token: an unquoted `url(…)` or simple content.
fn brackets_end(css: &str, pos: usize) -> Option<usize> {
    let bytes = css.as_bytes();
    let is_url = pos >= 3
        && bytes[pos - 3..pos].eq_ignore_ascii_case(b"url")
        && (pos == 3 || is_css_space(bytes[pos - 4]) || b"\"'(),/:;[]{}".contains(&bytes[pos - 4]));
    let is_quoted = bytes[pos + 1..]
        .iter()
        .find(|&&b| !is_css_space(b))
        .is_some_and(|b| matches!(b, b'"' | b'\''));
    if is_url && !is_quoted {
        return Some(find_unescaped(bytes, pos + 1, b')').map_or(pos + 1, |i| i + 1));
    }
    let end = pos + 1 + css[pos + 1..].find(')')? + 1;
    let is_simple = !bytes[pos..end]
        .windows(2)
        .any(|pair| !matches!(pair[0], b'\n' | b'\r') && b"\r\n\"'(/\\".contains(&pair[1]));
    is_simple.then_some(end)
}

fn escape_end(bytes: &[u8], pos: usize) -> usize {
    let mut end = pos + bytes[pos..].iter().take_while(|&&b| b == b'\\').count();
    let is_escape = (end - pos) % 2 == 1;
    let Some(&next) = bytes.get(end).filter(|_| is_escape) else {
        return end;
    };
    if next == b'/' || is_css_space(next) {
        return end;
    }
    end += 1;
    if next.is_ascii_hexdigit() {
        end += bytes[end..]
            .iter()
            .take_while(|b| b.is_ascii_hexdigit())
            .count();
        if bytes[end..].starts_with(b"\r\n") {
            end += 2;
        } else if bytes.get(end).is_some_and(|&b| is_css_space(b)) {
            end += 1;
        }
    }
    end
}
