//! Port of the PostCSS tokenizer and parser, plus the variants upstream uses:
//! postcss-scss for `<style lang="scss">` and a postcss-safe-parser that treats
//! `{...}` as one word for `style="..."` attributes.
//!
//! Positions are byte offsets into the parsed text. Raw whitespace and other
//! data that no rule reads is left out.

use oxc::span::Span;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Syntax {
    Css,
    Scss,
    /// Declarations with `{...}` interpolations. Never fails on malformed CSS.
    Template,
}

#[derive(Debug)]
pub(super) struct SyntaxError {
    pub(super) message: String,
    pub(super) offset: usize,
}

type Result<T> = std::result::Result<T, SyntaxError>;

pub(super) struct Node<'s> {
    pub(super) kind: NodeKind<'s>,
    pub(super) span: Span,
}

pub(super) enum NodeKind<'s> {
    Rule {
        /// Source range of the selector, comments included.
        selector: Span,
        nodes: Vec<Node<'s>>,
    },
    AtRule(Vec<Node<'s>>),
    /// SCSS `font: 12px { family: x }`.
    NestedDeclaration,
    Declaration(Declaration<'s>),
    Comment,
}

pub(super) struct Declaration<'s> {
    pub(super) prop: &'s str,
    /// Length of the text between the property and the value.
    pub(super) between_len: usize,
    /// Length of the value without `!important`.
    pub(super) value_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TokenKind {
    Space,
    Word,
    String,
    AtWord,
    Comment,
    Brackets,
    /// One of `[ ] { } ( ) : ;`.
    Punctuation(u8),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Token {
    pub(super) kind: TokenKind,
    pub(super) start: usize,
    pub(super) end: usize,
}

impl Token {
    fn is(&self, punctuation: u8) -> bool {
        self.kind == TokenKind::Punctuation(punctuation)
    }

    fn is_blank(&self) -> bool {
        matches!(self.kind, TokenKind::Space | TokenKind::Comment)
    }

    fn text<'s>(&self, css: &'s str) -> &'s str {
        &css[self.start..self.end]
    }
}

/// All tokens of `css`, or the first tokenizer error.
pub(super) fn tokenize(css: &str, syntax: Syntax) -> Result<Vec<Token>> {
    let mut tokenizer = Tokenizer::new(css, syntax);
    let mut tokens = Vec::new();
    while let Some(token) = tokenizer.next_token()? {
        tokens.push(token);
    }
    Ok(tokens)
}

/// Parse a stylesheet, or the declarations of a style attribute, into its top-level nodes.
pub(super) fn parse(css: &str, syntax: Syntax) -> Result<Vec<Node<'_>>> {
    let mut parser = Parser {
        css,
        syntax,
        tokenizer: Tokenizer::new(css, syntax),
        root: Vec::new(),
        open: Vec::new(),
    };
    parser.parse()?;
    Ok(parser.root)
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\t' | b'\r' | b'\x0c')
}

fn has_word_char(text: &str) -> bool {
    text.bytes().any(|b| b.is_ascii_alphanumeric() || b == b'_')
}

struct Tokenizer<'s> {
    css: &'s str,
    bytes: &'s [u8],
    syntax: Syntax,
    pos: usize,
    returned: Vec<Token>,
    /// Before this offset every `(` is known to have no simple closing bracket.
    last_bad_paren: Option<usize>,
    /// SCSS only: the word before a `(`, to find `url(`.
    last_word: Option<Token>,
}

impl<'s> Tokenizer<'s> {
    fn new(css: &'s str, syntax: Syntax) -> Self {
        Self {
            css,
            bytes: css.as_bytes(),
            syntax,
            pos: 0,
            returned: Vec::new(),
            last_bad_paren: None,
            last_word: None,
        }
    }

    fn end_of_file(&self) -> bool {
        self.returned.is_empty() && self.pos >= self.bytes.len()
    }

    fn back(&mut self, token: Token) {
        self.returned.push(token);
    }

    fn next_token(&mut self) -> Result<Option<Token>> {
        if self.syntax != Syntax::Template {
            return self.next_css_token();
        }
        // Merge `{...}` into one word.
        let mut depth = 0i32;
        let mut merged: Option<Token> = None;
        while let Some(token) = self.next_css_token()? {
            if token.is(b'{') {
                depth += 1;
            } else if token.is(b'}') {
                depth -= 1;
            }
            if merged.is_none() && depth == 0 {
                return Ok(Some(token));
            }
            let start = merged.map_or(token.start, |merged| merged.start);
            merged = Some(Token {
                kind: TokenKind::Word,
                start,
                end: token.end,
            });
            if depth == 0 {
                break;
            }
        }
        Ok(merged)
    }

    fn next_css_token(&mut self) -> Result<Option<Token>> {
        if let Some(token) = self.returned.pop() {
            return Ok(Some(token));
        }
        let start = self.pos;
        let Some(&byte) = self.bytes.get(start) else {
            return Ok(None);
        };
        let next = self.bytes.get(start + 1).copied();
        let scss = self.syntax == Syntax::Scss;
        let (kind, end) = match byte {
            b if is_space(b) => (TokenKind::Space, self.scan_while(start + 1, is_space)),
            b'[' | b']' | b'{' | b'}' | b':' | b';' | b')' => {
                (TokenKind::Punctuation(byte), start + 1)
            }
            b',' if scss => (TokenKind::Word, start + 1),
            b'(' => self.bracket(start)?,
            b'"' | b'\'' => (TokenKind::String, self.string_end(start, byte)?),
            b'@' => (
                TokenKind::AtWord,
                self.scan_while(start + 1, |b| {
                    !is_space(b) && !b"\"#'()/;[\\]{}".contains(&b)
                }),
            ),
            b'\\' => (TokenKind::Word, self.escape_end(start)),
            b'#' if scss && next == Some(b'{') => (TokenKind::Word, self.interpolation_end(start)?),
            b'/' if next == Some(b'*') => {
                let end = match self.css[start + 2..].find("*/") {
                    Some(index) => start + 2 + index + 2,
                    None => self.unclosed("comment", start, self.bytes.len())?,
                };
                (TokenKind::Comment, end)
            }
            b'/' if scss && next == Some(b'/') => (
                TokenKind::Comment,
                self.scan_while(start + 2, |b| !matches!(b, b'\n' | b'\r' | b'\x0c')),
            ),
            _ => (TokenKind::Word, self.word_end(start)),
        };
        self.pos = end;
        let token = Token { kind, start, end };
        if scss && kind == TokenKind::Word {
            self.last_word = Some(token);
        }
        Ok(Some(token))
    }

    /// Fail, or in the error tolerant syntax end the token at `fallback`.
    fn unclosed(&self, what: &str, offset: usize, fallback: usize) -> Result<usize> {
        if self.syntax == Syntax::Template {
            return Ok(fallback);
        }
        Err(SyntaxError {
            message: format!("Unclosed {what}"),
            offset,
        })
    }

    fn scan_while(&self, from: usize, matches: impl Fn(u8) -> bool) -> usize {
        self.bytes[from.min(self.bytes.len())..]
            .iter()
            .position(|&b| !matches(b))
            .map_or(self.bytes.len(), |index| from + index)
    }

    fn word_end(&self, start: usize) -> usize {
        let mut end = start + 1;
        while let Some(&byte) = self.bytes.get(end) {
            let is_end = is_space(byte)
                || b"!\"#'():;@[\\]{}".contains(&byte)
                || (byte == b',' && self.syntax == Syntax::Scss)
                || (byte == b'/' && self.bytes.get(end + 1) == Some(&b'*'));
            if is_end {
                break;
            }
            end += 1;
        }
        end
    }

    fn escape_end(&self, start: usize) -> usize {
        let slashes = self.scan_while(start, |b| b == b'\\');
        let escapes_next = (slashes - start) % 2 == 1;
        let Some(next) = self.css[slashes..].chars().next().filter(|_| escapes_next) else {
            return slashes;
        };
        if next == '/' || (next.is_ascii() && is_space(next as u8)) {
            return slashes;
        }
        if !next.is_ascii_hexdigit() {
            return slashes + next.len_utf8();
        }
        let end = self.scan_while(slashes, |b| b.is_ascii_hexdigit());
        match self.bytes.get(end) {
            Some(b'\r') if self.bytes.get(end + 1) == Some(&b'\n') => end + 2,
            Some(&b) if is_space(b) => end + 1,
            _ => end,
        }
    }

    fn string_end(&mut self, start: usize, quote: u8) -> Result<usize> {
        let mut index = start + 1;
        while let Some(&byte) = self.bytes.get(index) {
            match byte {
                b'\\' => index += 2,
                b if b == quote => return Ok(index + 1),
                b'#' if self.syntax == Syntax::Scss && self.bytes.get(index + 1) == Some(&b'{') => {
                    index = self.interpolation_end(index).map_err(|error| SyntaxError {
                        offset: start,
                        ..error
                    })?;
                }
                _ => index += 1,
            }
        }
        let after_quote = self.css[start + 1..].chars().next();
        self.unclosed(
            "string",
            start,
            start + 1 + after_quote.map_or(0, char::len_utf8),
        )
    }

    /// End of a SCSS `#{...}` that starts at `start`.
    fn interpolation_end(&self, start: usize) -> Result<usize> {
        let mut depth = 0;
        let mut quote = None;
        let mut index = start;
        while let Some(&byte) = self.bytes.get(index) {
            match (byte, quote) {
                (b'\\', Some(_)) => index += 1,
                (_, Some(open)) => {
                    if byte == open {
                        quote = None;
                    }
                }
                (b'"' | b'\'', None) => quote = Some(byte),
                (b'#', None) if self.bytes.get(index + 1) == Some(&b'{') => depth += 1,
                (b'}', None) => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(index + 1);
                    }
                }
                _ => {}
            }
            index += 1;
        }
        self.unclosed("interpolation", start, self.bytes.len())
    }

    /// `(...)` as one token when its content is simple, otherwise just the `(`.
    fn bracket(&mut self, start: usize) -> Result<(TokenKind, usize)> {
        let open = (TokenKind::Punctuation(b'('), start + 1);
        if self.is_unquoted_url(start) {
            let mut depth = 0;
            let mut index = start;
            while let Some(&byte) = self.bytes.get(index) {
                match byte {
                    b'\\' => index += 1,
                    b'(' if self.syntax == Syntax::Scss || index == start => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            return Ok((TokenKind::Brackets, index + 1));
                        }
                    }
                    _ => {}
                }
                index += 1;
            }
            if self.syntax == Syntax::Scss {
                return Ok((TokenKind::Brackets, self.bytes.len()));
            }
            let end = self.unclosed("bracket", start, start + 1)?;
            return Ok((TokenKind::Brackets, end));
        }
        if self.syntax != Syntax::Scss && self.last_bad_paren.is_some_and(|bad| start <= bad) {
            return Ok(open);
        }
        let close = self.css[start + 1..].find(')').map(|i| start + 1 + i);
        let simple_end = close.filter(|&close| {
            !self.bytes[start..close]
                .windows(2)
                .any(|pair| !matches!(pair[0], b'\n' | b'\r') && b"\r\n\"'(/\\".contains(&pair[1]))
        });
        match simple_end {
            Some(close) => Ok((TokenKind::Brackets, close + 1)),
            None => {
                self.last_bad_paren = Some(close.unwrap_or(self.bytes.len()));
                Ok(open)
            }
        }
    }

    fn is_unquoted_url(&mut self, paren: usize) -> bool {
        if self.syntax == Syntax::Scss {
            let word = self.last_word.take();
            return word.is_some_and(|word| word.text(self.css) == "url")
                && !matches!(self.bytes.get(paren + 1), Some(b'"' | b'\''));
        }
        let content = self.scan_while(paren + 1, is_space);
        paren >= 3
            && self.bytes[paren - 3..paren].eq_ignore_ascii_case(b"url")
            && (paren == 3 || {
                let before = self.bytes[paren - 4];
                is_space(before) || b"\"'(),/:;[]{}".contains(&before)
            })
            && !matches!(self.bytes.get(content), Some(b'"' | b'\''))
    }
}

/// A block whose `}` hasn't been reached yet.
struct OpenNode<'s> {
    kind: OpenKind,
    start: usize,
    nodes: Vec<Node<'s>>,
}

enum OpenKind {
    Rule(Span),
    AtRule,
    NestedDeclaration,
}

struct Parser<'s> {
    css: &'s str,
    syntax: Syntax,
    tokenizer: Tokenizer<'s>,
    root: Vec<Node<'s>>,
    open: Vec<OpenNode<'s>>,
}

impl<'s> Parser<'s> {
    fn is_safe(&self) -> bool {
        self.syntax == Syntax::Template
    }

    /// Report a syntax error, which the safe parser ignores.
    fn fail(&self, message: impl Into<String>, offset: usize) -> Result<()> {
        if self.is_safe() {
            return Ok(());
        }
        Err(SyntaxError {
            message: message.into(),
            offset,
        })
    }

    fn unknown_word(&self, token: Token) -> Result<()> {
        self.fail(
            format!("Unknown word {}", token.text(self.css)),
            token.start,
        )
    }

    fn push(&mut self, kind: NodeKind<'s>, start: usize, end: usize) {
        let node = Node {
            kind,
            span: Span::new(start as u32, end as u32),
        };
        match self.open.last_mut() {
            Some(parent) => parent.nodes.push(node),
            None => self.root.push(node),
        }
    }

    fn open(&mut self, kind: OpenKind, start: usize) {
        self.open.push(OpenNode {
            kind,
            start,
            nodes: Vec::new(),
        });
    }

    fn parse(&mut self) -> Result<()> {
        loop {
            if self.skip_html_comment_marker() {
                continue;
            }
            let Some(token) = self.tokenizer.next_token()? else {
                break;
            };
            match token.kind {
                TokenKind::Space | TokenKind::Punctuation(b';') => {}
                TokenKind::Punctuation(b'}') => self.end(token)?,
                TokenKind::Comment => self.push(NodeKind::Comment, token.start, token.end),
                TokenKind::AtWord => self.at_rule(token)?,
                TokenKind::Punctuation(b'{') => {
                    let selector = Span::empty(token.start as u32);
                    self.open(OpenKind::Rule(selector), token.start);
                }
                _ => self.other(token)?,
            }
        }
        if let Some(block) = self.open.last() {
            self.fail("Unclosed block", block.start)?;
        }
        while !self.open.is_empty() {
            self.close(self.css.len());
        }
        Ok(())
    }

    /// CSS ignores `<!--` and `-->` between top-level rules, PostCSS doesn't.
    /// svelte-eslint-parser blanks them before it calls PostCSS.
    fn skip_html_comment_marker(&mut self) -> bool {
        if self.is_safe() || !self.open.is_empty() || !self.tokenizer.returned.is_empty() {
            return false;
        }
        let rest = &self.css[self.tokenizer.pos..];
        let marker = ["<!--", "-->"].into_iter().find(|m| rest.starts_with(m));
        self.tokenizer.pos += marker.map_or(0, str::len);
        marker.is_some()
    }

    /// Close the innermost open block.
    fn close(&mut self, end: usize) {
        let Some(OpenNode { kind, start, nodes }) = self.open.pop() else {
            return;
        };
        let kind = match kind {
            OpenKind::Rule(selector) => NodeKind::Rule { selector, nodes },
            OpenKind::AtRule => NodeKind::AtRule(nodes),
            OpenKind::NestedDeclaration => NodeKind::NestedDeclaration,
        };
        self.push(kind, start, end);
    }

    fn end(&mut self, token: Token) -> Result<()> {
        if self.open.is_empty() {
            return self.fail("Unexpected }", token.start);
        }
        self.close(token.end);
        Ok(())
    }

    fn at_rule(&mut self, at_word: Token) -> Result<()> {
        if at_word.end - at_word.start == 1 {
            self.fail("At-rule without name", at_word.start)?;
        }
        let mut end = at_word.end;
        let mut brackets: Vec<u8> = Vec::new();
        while let Some(token) = self.tokenizer.next_token()? {
            match token.kind {
                TokenKind::Punctuation(b'(') => brackets.push(b')'),
                TokenKind::Punctuation(b'[') => brackets.push(b']'),
                TokenKind::Punctuation(b'{') if !brackets.is_empty() => brackets.push(b'}'),
                TokenKind::Punctuation(byte) if brackets.last() == Some(&byte) => {
                    brackets.pop();
                }
                TokenKind::Punctuation(b';') if brackets.is_empty() => {
                    end = token.end;
                    break;
                }
                TokenKind::Punctuation(b'{') => {
                    self.open(OpenKind::AtRule, at_word.start);
                    return Ok(());
                }
                TokenKind::Punctuation(b'}') if brackets.is_empty() => {
                    self.push(NodeKind::AtRule(Vec::new()), at_word.start, end);
                    return self.end(token);
                }
                _ => {}
            }
            if !token.is_blank() {
                end = token.end;
            }
        }
        self.push(NodeKind::AtRule(Vec::new()), at_word.start, end);
        Ok(())
    }

    /// A rule or a declaration.
    fn other(&mut self, start: Token) -> Result<()> {
        let custom_property = start.text(self.css).starts_with("--");
        let mut end = false;
        let mut colon = false;
        let mut first_bracket: Option<Token> = None;
        let mut brackets: Vec<u8> = Vec::new();
        let mut tokens = Vec::new();
        let mut current = Some(start);
        while let Some(token) = current {
            tokens.push(token);
            let closing = match token.kind {
                TokenKind::Punctuation(b'(') => Some(b')'),
                TokenKind::Punctuation(b'[') => Some(b']'),
                TokenKind::Punctuation(b'{') if custom_property && colon => Some(b'}'),
                _ => None,
            };
            if let Some(closing) = closing {
                first_bracket.get_or_insert(token);
                brackets.push(closing);
            } else if let Some(&expected) = brackets.last() {
                if token.is(expected) {
                    brackets.pop();
                    if brackets.is_empty() {
                        first_bracket = None;
                    }
                }
            } else {
                match token.kind {
                    TokenKind::Punctuation(b';') if colon => {
                        return self.declaration(tokens, custom_property);
                    }
                    TokenKind::Punctuation(b';') => break,
                    TokenKind::Punctuation(b'{') => return self.rule(tokens),
                    TokenKind::Punctuation(b'}') => {
                        tokens.pop();
                        self.tokenizer.back(token);
                        end = true;
                        break;
                    }
                    TokenKind::Punctuation(b':') => colon = true,
                    _ => {}
                }
            }
            current = self.tokenizer.next_token()?;
        }
        end |= self.tokenizer.end_of_file();
        if let Some(bracket) = first_bracket {
            self.fail("Unclosed bracket", bracket.start)?;
        }
        if !(end && colon) {
            return self.unknown_word(start);
        }
        if !custom_property {
            while let Some(token) = tokens.pop_if(|token| token.is_blank()) {
                self.tokenizer.back(token);
            }
        }
        self.declaration(tokens, custom_property)
    }

    fn rule(&mut self, mut tokens: Vec<Token>) -> Result<()> {
        tokens.pop();
        let start = tokens[0].start;
        if self.syntax == Syntax::Scss && self.is_nested_declaration(&tokens) {
            self.open(OpenKind::NestedDeclaration, start);
            return Ok(());
        }
        let end = tokens
            .iter()
            .rfind(|token| !token.is_blank())
            .map_or(start, |token| token.end);
        self.open(OpenKind::Rule(Span::new(start as u32, end as u32)), start);
        Ok(())
    }

    /// Whether `prop: value {` is a SCSS nested declaration and not a selector.
    fn is_nested_declaration(&self, tokens: &[Token]) -> bool {
        let mut depth = 0;
        for (i, token) in tokens.iter().enumerate() {
            match token.kind {
                TokenKind::Space if token.text(self.css).contains('\n') => return false,
                TokenKind::Punctuation(b'(') => depth += 1,
                TokenKind::Punctuation(b')') => depth -= 1,
                TokenKind::Punctuation(b':') if depth == 0 => {
                    let value: String = tokens[i + 1..]
                        .iter()
                        .filter(|token| token.kind != TokenKind::Comment)
                        .map(|token| token.text(self.css))
                        .collect();
                    return !value.trim().is_empty()
                        && !value
                            .starts_with(|c: char| c.is_ascii_alphabetic() || "#:-".contains(c));
                }
                _ => {}
            }
        }
        false
    }

    fn declaration(&mut self, mut tokens: Vec<Token>, custom_property: bool) -> Result<()> {
        let is_word = |token: &Token| token.kind == TokenKind::Word;
        if self.is_safe() && (tokens.len() < 2 || !tokens.iter().any(is_word)) {
            return Ok(());
        }
        let last = tokens[tokens.len() - 1];
        if last.is(b';') {
            tokens.pop();
        }
        let end = if last.kind == TokenKind::Space {
            tokens
                .iter()
                .rfind(|token| token.kind != TokenKind::Space)
                .map_or(last.end, |token| token.end)
        } else {
            last.end
        };

        let Some(prop_start) = tokens.iter().position(is_word) else {
            return self.unknown_word(last);
        };
        let prop_end = tokens[prop_start..]
            .iter()
            .position(|token| token.is(b':') || token.is_blank())
            .map_or(tokens.len(), |index| prop_start + index);
        let start = tokens[prop_start].start;
        let mut prop = &self.css[start..tokens[prop_end - 1].end];
        // The old IE hacks `*prop` and `_prop`.
        prop = prop.strip_prefix(['_', '*']).unwrap_or(prop);

        let mut value_start = prop_end;
        while let Some(&token) = tokens.get(value_start) {
            value_start += 1;
            if token.is(b':') {
                break;
            }
            if token.kind == TokenKind::Word && has_word_char(token.text(self.css)) {
                self.unknown_word(token)?;
            }
        }
        let mut between: usize = tokens[prop_end..value_start].iter().map(token_len).sum();
        let mut value = tokens.split_off(value_start);
        let first_spaces = value
            .iter()
            .position(|token| !token.is_blank())
            .unwrap_or(value.len());
        let leading: Vec<Token> = value.drain(..first_spaces).collect();

        let missed_declaration = if self.is_safe() {
            self.split_missed_semicolon(&mut value)?
        } else {
            None
        };
        self.remove_important(&mut value);
        if value.iter().any(|token| !token.is_blank()) {
            between += leading.iter().map(token_len).sum::<usize>();
        } else {
            value.splice(0..0, leading);
        }

        if !custom_property {
            self.check_missed_semicolon(&value)?;
        }
        let declaration = Declaration {
            prop,
            between_len: between,
            value_len: self.value_len(&value, custom_property),
        };
        self.push(NodeKind::Declaration(declaration), start, end);
        match missed_declaration {
            Some(tokens) => self.declaration(tokens, false),
            None => Ok(()),
        }
    }

    /// Length of the value after PostCSS removes its last space and the comments next to a space.
    fn value_len(&self, tokens: &[Token], custom_property: bool) -> usize {
        let is_safe_neighbor =
            |index: Option<usize>| match index.and_then(|index| tokens.get(index)) {
                Some(token) => token.kind == TokenKind::Space,
                None => true,
            };
        let mut len = 0;
        let mut ends_with_comma = false;
        for (i, token) in tokens.iter().enumerate() {
            let removed = match token.kind {
                TokenKind::Space => i == tokens.len() - 1 && !custom_property,
                TokenKind::Comment => {
                    is_safe_neighbor(i.checked_sub(1))
                        || is_safe_neighbor(Some(i + 1))
                        || ends_with_comma
                }
                _ => false,
            };
            if !removed {
                len += token_len(token);
                ends_with_comma = token.text(self.css).ends_with(',');
            }
        }
        len
    }

    /// Cut `!important` off the end of a value.
    fn remove_important(&self, tokens: &mut Vec<Token>) {
        let Some(last) = tokens.iter().rposition(|token| !token.is_blank()) else {
            return;
        };
        let text = tokens[last].text(self.css);
        let cut = if text.eq_ignore_ascii_case("!important") {
            Some(last)
        } else if text.eq_ignore_ascii_case("important") {
            tokens[..last]
                .iter()
                .rposition(|token| !token.is_blank())
                .filter(|&index| tokens[index].text(self.css) == "!")
        } else {
            None
        };
        if let Some(cut) = cut {
            tokens.truncate(cut);
            while tokens
                .pop_if(|token| token.kind == TokenKind::Space)
                .is_some()
            {}
        }
    }

    /// Index of the colon that starts a value.
    fn colon(&self, tokens: &[Token]) -> Result<Option<usize>> {
        let mut depth = 0;
        let mut previous: Option<&Token> = None;
        for (i, token) in tokens.iter().enumerate() {
            match token.kind {
                TokenKind::Punctuation(b'(') => depth += 1,
                TokenKind::Punctuation(b')') => depth -= 1,
                TokenKind::Punctuation(b':') if depth == 0 => match previous {
                    None => self.fail("Double colon", token.start)?,
                    Some(word)
                        if word.kind == TokenKind::Word && word.text(self.css) == "progid" =>
                    {
                        continue;
                    }
                    Some(_) => return Ok(Some(i)),
                },
                _ => {}
            }
            previous = Some(token);
        }
        Ok(None)
    }

    fn check_missed_semicolon(&self, tokens: &[Token]) -> Result<()> {
        let Some(colon) = self.colon(tokens)? else {
            return Ok(());
        };
        let before: Vec<&Token> = tokens[..colon]
            .iter()
            .rev()
            .filter(|token| token.kind != TokenKind::Space)
            .take(2)
            .collect();
        let token = before.last().copied().unwrap_or(&tokens[0]);
        let offset = if token.kind == TokenKind::Word {
            token.end
        } else {
            token.start
        };
        self.fail("Missed semicolon", offset)
    }

    /// In `a: b c: d`, cut `c: d` off the value and return it.
    fn split_missed_semicolon(&self, tokens: &mut Vec<Token>) -> Result<Option<Vec<Token>>> {
        let Some(colon) = self.colon(tokens)? else {
            return Ok(None);
        };
        let word = tokens[..colon]
            .iter()
            .rposition(|token| token.kind == TokenKind::Word);
        let Some(word) = word.filter(|&index| index > 0) else {
            return Ok(None);
        };
        let declaration = tokens.split_off(word);
        while tokens
            .pop_if(|token| token.kind == TokenKind::Space)
            .is_some()
        {}
        Ok(Some(declaration))
    }
}

fn token_len(token: &Token) -> usize {
    token.end - token.start
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The error PostCSS 8 gives for each input, and its offset.
    #[test]
    fn reports_postcss_errors() {
        let cases = [
            (".a { color: red", "Unclosed block", 0),
            (".a { b \"x }", "Unclosed string", 7),
            ("} .a {}", "Unexpected }", 0),
            (".a { b: c d: e }", "Missed semicolon", 9),
            (".a { b: (c; }", "Unclosed bracket", 8),
            (".a { foo }", "Unknown word foo", 5),
            (".a { b:: c }", "Double colon", 7),
        ];
        for (css, message, offset) in cases {
            let error = parse(css, Syntax::Css).err().expect(css);
            assert_eq!((error.message.as_str(), error.offset), (message, offset));
        }
    }

    #[test]
    fn accepts_valid_styles() {
        assert!(parse("<!-- .a {} --> .b { c: \"a:b\"; }", Syntax::Css).is_ok());
        assert!(parse(".a { font: 12px { family: x } } // it's", Syntax::Scss).is_ok());
        assert!(parse(".a { b: #{\"}\"} }", Syntax::Scss).is_ok());
    }

    #[test]
    fn template_syntax_splits_missed_semicolons() {
        let css = "a: {x ? 'b: c' : ''} d: e";
        let nodes = parse(css, Syntax::Template).unwrap();
        let props: Vec<&str> = nodes
            .iter()
            .filter_map(|node| match &node.kind {
                NodeKind::Declaration(declaration) => Some(declaration.prop),
                _ => None,
            })
            .collect();
        assert_eq!(props, ["a", "d"]);
    }
}
