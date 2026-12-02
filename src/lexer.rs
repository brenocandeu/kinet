//! Zero-copy lexer operating directly on `&[u8]` and literal parsers.

use crate::diagnostics::DiagnosticBag;
use crate::source::{FileId, Span};
use crate::token::{Token, TokenKind};

const CC_WS: u8 = 1;
const CC_IDENT_START: u8 = 2;
const CC_IDENT_CONT: u8 = 4;

const CHAR_CLASS: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b' ' as usize] = CC_WS;
    table[b'\t' as usize] = CC_WS;
    table[b'\r' as usize] = CC_WS;
    table[b'\n' as usize] = CC_WS;
    let mut c = b'a';
    while c <= b'z' {
        table[c as usize] = CC_IDENT_START | CC_IDENT_CONT;
        c += 1;
    }
    let mut c = b'A';
    while c <= b'Z' {
        table[c as usize] = CC_IDENT_START | CC_IDENT_CONT;
        c += 1;
    }
    table[b'_' as usize] = CC_IDENT_START | CC_IDENT_CONT;
    let mut c = b'0';
    while c <= b'9' {
        table[c as usize] = CC_IDENT_CONT;
        c += 1;
    }
    table
};

/// Lexes UTF-8 Kinet source into a flat token stream without per-token String allocations.
pub fn lex(file_id: FileId, src: &str, diags: &mut DiagnosticBag) -> Vec<Token> {
    let mut tokens = Vec::with_capacity((src.len() / 4).max(16));
    let mut lexer = Lexer {
        file_id,
        src,
        bytes: src.as_bytes(),
        pos: 0,
        diags,
    };

    lexer.lex_all(&mut tokens);

    let eof_offset = src.len().min(u32::MAX as usize) as u32;
    tokens.push(Token::new(TokenKind::Eof, Span::new(eof_offset, 0)));
    tokens
}

struct Lexer<'a> {
    file_id: FileId,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    diags: &'a mut DiagnosticBag,
}

impl<'a> Lexer<'a> {
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.pos
            .checked_add(offset)
            .and_then(|idx| self.bytes.get(idx).copied())
    }

    #[inline]
    fn make_span(start: usize, end: usize) -> Span {
        let start_u32 = start.min(u32::MAX as usize) as u32;
        let len_u32 = end.saturating_sub(start).min(u32::MAX as usize) as u32;
        Span::new(start_u32, len_u32)
    }

    #[inline]
    fn is_ident_start(b: u8) -> bool {
        (CHAR_CLASS[b as usize] & CC_IDENT_START) != 0
    }

    #[inline]
    fn is_ident_continue(b: u8) -> bool {
        (CHAR_CLASS[b as usize] & CC_IDENT_CONT) != 0
    }

    fn advance_utf8_char(&mut self) {
        if let Some(rest) = self.src.get(self.pos..) {
            if let Some(ch) = rest.chars().next() {
                self.pos += ch.len_utf8();
                return;
            }
        }
        if self.pos < self.bytes.len() {
            self.pos += 1;
        }
    }

    fn lex_all(&mut self, tokens: &mut Vec<Token>) {
        while let Some(b) = self.peek() {
            match b {
                b' ' | b'\t' | b'\r' | b'\n' => {
                    self.skip_whitespace();
                }
                b'/' if self.peek_at(1) == Some(b'/') => {
                    self.skip_line_comment();
                }
                b'/' if self.peek_at(1) == Some(b'*') => {
                    self.skip_block_comment();
                }
                b'"' => {
                    tokens.push(self.lex_string());
                }
                b'\'' => {
                    tokens.push(self.lex_char());
                }
                b if Self::is_ident_start(b) => {
                    tokens.push(self.lex_ident_or_keyword());
                }
                b if b.is_ascii_digit() => {
                    tokens.push(self.lex_number());
                }
                _ => {
                    tokens.push(self.lex_punct_or_invalid(b));
                }
            }
        }
    }

    #[inline]
    fn skip_whitespace(&mut self) {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut pos = self.pos + 1;
        while pos < len && (CHAR_CLASS[bytes[pos] as usize] & CC_WS) != 0 {
            pos += 1;
        }
        self.pos = pos;
    }

    fn skip_line_comment(&mut self) {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut pos = self.pos + 2;
        while pos < len && bytes[pos] != b'\n' {
            pos += 1;
        }
        self.pos = pos;
    }

    fn skip_block_comment(&mut self) {
        let start = self.pos;
        self.pos += 2;
        let mut depth: usize = 1;

        while self.pos < self.bytes.len() && depth > 0 {
            match (self.peek(), self.peek_at(1)) {
                (Some(b'/'), Some(b'*')) => {
                    self.pos += 2;
                    depth += 1;
                }
                (Some(b'*'), Some(b'/')) => {
                    self.pos += 2;
                    depth -= 1;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }

        if depth > 0 {
            self.diags.error(
                "E0101",
                self.file_id,
                Self::make_span(start, self.pos),
                "unterminated block comment",
                Some("add a matching `*/` to close the block comment".to_string()),
            );
        }
    }

    #[inline]
    fn lex_ident_or_keyword(&mut self) -> Token {
        let start = self.pos;
        let bytes = self.bytes;
        let len = bytes.len();
        let mut pos = start + 1;
        while pos < len && (CHAR_CLASS[bytes[pos] as usize] & CC_IDENT_CONT) != 0 {
            pos += 1;
        }
        self.pos = pos;
        let kind = TokenKind::lookup_keyword_bytes(&bytes[start..pos]).unwrap_or(TokenKind::Ident);
        Token::new(kind, Self::make_span(start, pos))
    }

    fn lex_number(&mut self) -> Token {
        let start = self.pos;

        if self.peek() == Some(b'0') && matches!(self.peek_at(1), Some(b'x' | b'X')) {
            self.pos += 2;
            let mut has_digits = false;
            while let Some(b) = self.peek() {
                if b.is_ascii_hexdigit() {
                    has_digits = true;
                    self.pos += 1;
                } else if b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if !has_digits {
                self.diags.error(
                    "E0104",
                    self.file_id,
                    Self::make_span(start, self.pos),
                    "invalid hexadecimal integer literal: expected at least one hex digit after `0x`",
                    None,
                );
            }
            return Token::new(TokenKind::IntLit, Self::make_span(start, self.pos));
        }

        if self.peek() == Some(b'0') && matches!(self.peek_at(1), Some(b'b' | b'B')) {
            self.pos += 2;
            let mut has_digits = false;
            let mut has_invalid_digit = false;
            while let Some(b) = self.peek() {
                if b == b'0' || b == b'1' {
                    has_digits = true;
                    self.pos += 1;
                } else if b == b'_' {
                    self.pos += 1;
                } else if b.is_ascii_digit() {
                    has_invalid_digit = true;
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if !has_digits || has_invalid_digit {
                self.diags.error(
                    "E0104",
                    self.file_id,
                    Self::make_span(start, self.pos),
                    if has_invalid_digit {
                        "invalid binary integer literal: only `0` and `1` digits are allowed"
                    } else {
                        "invalid binary integer literal: expected at least one binary digit after `0b`"
                    },
                    None,
                );
            }
            return Token::new(TokenKind::IntLit, Self::make_span(start, self.pos));
        }

        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }

        // Require a digit after '.' so member access like `10.foo` stays separate.
        if self.peek() == Some(b'.') && self.peek_at(1).is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() || b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }

            if matches!(self.peek(), Some(b'e' | b'E')) {
                self.lex_float_exponent(start);
            }

            return Token::new(TokenKind::FloatLit, Self::make_span(start, self.pos));
        }

        // Match B/KB/MB only when not followed by an identifier character.
        if self.peek() == Some(b'K')
            && self.peek_at(1) == Some(b'B')
            && !self.peek_at(2).is_some_and(Self::is_ident_continue)
        {
            self.pos += 2;
            return Token::new(TokenKind::MemSizeLit, Self::make_span(start, self.pos));
        }
        if self.peek() == Some(b'M')
            && self.peek_at(1) == Some(b'B')
            && !self.peek_at(2).is_some_and(Self::is_ident_continue)
        {
            self.pos += 2;
            return Token::new(TokenKind::MemSizeLit, Self::make_span(start, self.pos));
        }
        if self.peek() == Some(b'B') && !self.peek_at(1).is_some_and(Self::is_ident_continue) {
            self.pos += 1;
            return Token::new(TokenKind::MemSizeLit, Self::make_span(start, self.pos));
        }

        Token::new(TokenKind::IntLit, Self::make_span(start, self.pos))
    }

    fn lex_float_exponent(&mut self, lit_start: usize) {
        self.pos += 1;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        let mut has_exp_digits = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                has_exp_digits = true;
                self.pos += 1;
            } else if b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if !has_exp_digits {
            self.diags.error(
                "E0104",
                self.file_id,
                Self::make_span(lit_start, self.pos),
                "invalid float literal: expected exponent digits",
                None,
            );
        }
    }

    fn lex_string(&mut self) -> Token {
        let start = self.pos;
        self.pos += 1;
        let mut terminated = false;

        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    terminated = true;
                    break;
                }
                b'\n' | b'\r' => {
                    break;
                }
                b'\\' => {
                    let esc_start = self.pos;
                    self.pos += 1;
                    match self.peek() {
                        Some(b'n' | b't' | b'r' | b'\\' | b'"' | b'0') => {
                            self.pos += 1;
                        }
                        Some(b'\n' | b'\r') | None => {
                            break;
                        }
                        Some(_) => {
                            self.advance_utf8_char();
                            let esc_text = self.src.get(esc_start..self.pos).unwrap_or("\\?");
                            self.diags.error(
                                "E0102",
                                self.file_id,
                                Self::make_span(esc_start, self.pos),
                                format!("unknown escape sequence `{esc_text}` in string literal"),
                                Some(
                                    "supported escapes are `\\n`, `\\t`, `\\r`, `\\\\`, `\\\"`, and `\\0`"
                                        .to_string(),
                                ),
                            );
                        }
                    }
                }
                _ => {
                    self.pos += 1;
                }
            }
        }

        if !terminated {
            self.diags.error(
                "E0102",
                self.file_id,
                Self::make_span(start, self.pos),
                "unterminated string literal",
                Some("add a closing `\"` before the end of the line".to_string()),
            );
        }

        Token::new(TokenKind::StringLit, Self::make_span(start, self.pos))
    }

    fn lex_char(&mut self) -> Token {
        let start = self.pos;
        self.pos += 1;

        match self.peek() {
            None | Some(b'\n' | b'\r') => {
                self.diags.error(
                    "E0103",
                    self.file_id,
                    Self::make_span(start, self.pos),
                    "unterminated char literal",
                    None,
                );
            }
            Some(b'\'') => {
                self.pos += 1;
                self.diags.error(
                    "E0103",
                    self.file_id,
                    Self::make_span(start, self.pos),
                    "empty char literal",
                    None,
                );
            }
            Some(b'\\') => {
                self.pos += 1;
                match self.peek() {
                    None | Some(b'\n' | b'\r') => {
                        self.diags.error(
                            "E0103",
                            self.file_id,
                            Self::make_span(start, self.pos),
                            "unterminated char literal",
                            None,
                        );
                    }
                    Some(b'n' | b't' | b'r' | b'\\' | b'\'' | b'0') => {
                        self.pos += 1;
                        if self.peek() == Some(b'\'') {
                            self.pos += 1;
                        } else {
                            let closed = self.consume_rest_of_invalid_char();
                            self.diags.error(
                                "E0103",
                                self.file_id,
                                Self::make_span(start, self.pos),
                                if closed {
                                    "char literal may only contain a single character"
                                } else {
                                    "unterminated char literal"
                                },
                                None,
                            );
                        }
                    }
                    Some(_) => {
                        self.advance_utf8_char();
                        self.consume_rest_of_invalid_char();
                        self.diags.error(
                            "E0103",
                            self.file_id,
                            Self::make_span(start, self.pos),
                            "unknown escape sequence in char literal",
                            Some(
                                "supported escapes are `\\n`, `\\t`, `\\r`, `\\\\`, `\\'`, and `\\0`"
                                    .to_string(),
                            ),
                        );
                    }
                }
            }
            Some(b) if b < 0x80 => {
                self.pos += 1;
                if self.peek() == Some(b'\'') {
                    self.pos += 1;
                } else {
                    let closed = self.consume_rest_of_invalid_char();
                    self.diags.error(
                        "E0103",
                        self.file_id,
                        Self::make_span(start, self.pos),
                        if closed {
                            "char literal may only contain a single character"
                        } else {
                            "unterminated char literal"
                        },
                        None,
                    );
                }
            }
            Some(_) => {
                self.advance_utf8_char();
                self.consume_rest_of_invalid_char();
                self.diags.error(
                    "E0103",
                    self.file_id,
                    Self::make_span(start, self.pos),
                    "char literal must be a single ASCII character",
                    None,
                );
            }
        }

        Token::new(TokenKind::CharLit, Self::make_span(start, self.pos))
    }

    fn consume_rest_of_invalid_char(&mut self) -> bool {
        while let Some(b) = self.peek() {
            if b == b'\'' {
                self.pos += 1;
                return true;
            }
            if b == b'\n' || b == b'\r' {
                return false;
            }
            self.pos += 1;
        }
        false
    }

    fn lex_punct_or_invalid(&mut self, b: u8) -> Token {
        let start = self.pos;
        let next = self.peek_at(1);

        let kind = match b {
            b'(' => {
                self.pos += 1;
                TokenKind::LParen
            }
            b')' => {
                self.pos += 1;
                TokenKind::RParen
            }
            b'{' => {
                self.pos += 1;
                TokenKind::LBrace
            }
            b'}' => {
                self.pos += 1;
                TokenKind::RBrace
            }
            b'[' => {
                self.pos += 1;
                TokenKind::LBracket
            }
            b']' => {
                self.pos += 1;
                TokenKind::RBracket
            }
            b';' => {
                self.pos += 1;
                TokenKind::Semi
            }
            b',' => {
                self.pos += 1;
                TokenKind::Comma
            }
            b':' => {
                self.pos += 1;
                TokenKind::Colon
            }
            b'@' => {
                self.pos += 1;
                TokenKind::At
            }
            b'%' => {
                self.pos += 1;
                TokenKind::Percent
            }
            b'^' => {
                self.pos += 1;
                TokenKind::Caret
            }
            b'~' => {
                self.pos += 1;
                TokenKind::Tilde
            }
            b'.' => {
                if next == Some(b'.') && self.peek_at(2) == Some(b'.') {
                    self.pos += 3;
                    TokenKind::DotDotDot
                } else {
                    self.pos += 1;
                    TokenKind::Dot
                }
            }
            b'+' => match next {
                Some(b'+') => {
                    self.pos += 2;
                    TokenKind::PlusPlus
                }
                Some(b'=') => {
                    self.pos += 2;
                    TokenKind::PlusEq
                }
                _ => {
                    self.pos += 1;
                    TokenKind::Plus
                }
            },
            b'-' => match next {
                Some(b'-') => {
                    self.pos += 2;
                    TokenKind::MinusMinus
                }
                Some(b'=') => {
                    self.pos += 2;
                    TokenKind::MinusEq
                }
                Some(b'>') => {
                    self.pos += 2;
                    TokenKind::Arrow
                }
                _ => {
                    self.pos += 1;
                    TokenKind::Minus
                }
            },
            b'*' => {
                if next == Some(b'=') {
                    self.pos += 2;
                    TokenKind::StarEq
                } else {
                    self.pos += 1;
                    TokenKind::Star
                }
            }
            b'/' => {
                if next == Some(b'=') {
                    self.pos += 2;
                    TokenKind::SlashEq
                } else {
                    self.pos += 1;
                    TokenKind::Slash
                }
            }
            b'=' => {
                if next == Some(b'=') {
                    self.pos += 2;
                    TokenKind::EqEq
                } else {
                    self.pos += 1;
                    TokenKind::Eq
                }
            }
            b'!' => {
                if next == Some(b'=') {
                    self.pos += 2;
                    TokenKind::BangEq
                } else {
                    self.pos += 1;
                    TokenKind::Bang
                }
            }
            b'<' => match next {
                Some(b'=') => {
                    self.pos += 2;
                    TokenKind::LtEq
                }
                Some(b'<') => {
                    self.pos += 2;
                    TokenKind::Shl
                }
                _ => {
                    self.pos += 1;
                    TokenKind::Lt
                }
            },
            b'>' => match next {
                Some(b'=') => {
                    self.pos += 2;
                    TokenKind::GtEq
                }
                Some(b'>') => {
                    self.pos += 2;
                    TokenKind::Shr
                }
                _ => {
                    self.pos += 1;
                    TokenKind::Gt
                }
            },
            b'&' => {
                if next == Some(b'&') {
                    self.pos += 2;
                    TokenKind::AmpAmp
                } else {
                    self.pos += 1;
                    TokenKind::Amp
                }
            }
            b'|' => {
                if next == Some(b'|') {
                    self.pos += 2;
                    TokenKind::PipePipe
                } else {
                    self.pos += 1;
                    TokenKind::Pipe
                }
            }
            _ => {
                self.advance_utf8_char();
                let span = Self::make_span(start, self.pos);
                let bad = self.src.get(start..self.pos).unwrap_or("?");
                self.diags.error(
                    "E0105",
                    self.file_id,
                    span,
                    format!("unexpected character `{bad}`"),
                    None,
                );
                return Token::new(TokenKind::Invalid, span);
            }
        };

        Token::new(kind, Self::make_span(start, self.pos))
    }
}

/// Parses an integer literal (`42`, `1_000`, `0xFF_00`, `0b1010_0101`) into `u64`.
pub fn parse_int_literal(raw: &str) -> Result<u64, &'static str> {
    let (radix, digits) =
        if let Some(rest) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
            (16u64, rest)
        } else if let Some(rest) = raw.strip_prefix("0b").or_else(|| raw.strip_prefix("0B")) {
            (2u64, rest)
        } else {
            (10u64, raw)
        };

    let mut value: u64 = 0;
    let mut has_digit = false;

    for &b in digits.as_bytes() {
        if b == b'_' {
            continue;
        }
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as u64,
            b'a'..=b'f' if radix == 16 => (b - b'a' + 10) as u64,
            b'A'..=b'F' if radix == 16 => (b - b'A' + 10) as u64,
            _ => return Err("invalid digit in integer literal"),
        };
        if digit >= radix {
            return Err("invalid digit in integer literal");
        }
        has_digit = true;
        value = value
            .checked_mul(radix)
            .and_then(|v| v.checked_add(digit))
            .ok_or("integer literal overflow")?;
    }

    if !has_digit {
        return Err("empty integer literal");
    }

    Ok(value)
}

/// Parses a memory size literal (`512B`, `4KB`, `2MB`) into bytes (`u64`).
pub fn parse_mem_size_literal(raw: &str) -> Result<u64, &'static str> {
    let (num_part, mult) = if let Some(num) = raw.strip_suffix("KB") {
        (num, 1024u64)
    } else if let Some(num) = raw.strip_suffix("MB") {
        (num, 1024u64 * 1024u64)
    } else if let Some(num) = raw.strip_suffix('B') {
        (num, 1u64)
    } else {
        return Err("invalid memory size suffix: expected B, KB, or MB");
    };

    let mut value: u64 = 0;
    let mut has_digit = false;
    for &b in num_part.as_bytes() {
        if b == b'_' {
            continue;
        }
        if !b.is_ascii_digit() {
            return Err("invalid digit in memory size literal");
        }
        has_digit = true;
        let digit = (b - b'0') as u64;
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(digit))
            .ok_or("memory size literal overflow")?;
    }

    if !has_digit {
        return Err("empty memory size literal");
    }

    value
        .checked_mul(mult)
        .ok_or("memory size literal overflow")
}

/// Parses a float literal (`3.14`, `0.016`, `1.5e-3`) into `f64`.
pub fn parse_float_literal(raw: &str) -> Result<f64, &'static str> {
    let bytes = raw.as_bytes();
    let Some(&first) = bytes.first() else {
        return Err("empty float literal");
    };
    if !first.is_ascii_digit() {
        return Err("invalid float literal");
    }

    let mut has_underscore = false;
    for &b in bytes {
        if b == b'_' {
            has_underscore = true;
        } else if !matches!(b, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
            return Err("invalid character in float literal");
        }
    }

    let val = if has_underscore {
        let mut cleaned = String::with_capacity(bytes.len());
        for &b in bytes {
            if b != b'_' {
                cleaned.push(b as char);
            }
        }
        cleaned
            .parse::<f64>()
            .map_err(|_| "invalid float literal")?
    } else {
        raw.parse::<f64>().map_err(|_| "invalid float literal")?
    };

    if !val.is_finite() {
        return Err("float literal overflow");
    }

    Ok(val)
}

/// Unescapes a quoted string literal (`"hello\n"` -> `hello\n`).
pub fn unescape_string_literal(raw: &str) -> Result<String, &'static str> {
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or("string literal must be enclosed in double quotes")?;

    if !inner.as_bytes().contains(&b'\\') {
        return Ok(inner.to_string());
    }

    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('0') => out.push('\0'),
                Some(_) => return Err("unknown escape sequence in string literal"),
                None => return Err("unterminated escape sequence in string literal"),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

/// Unescapes a quoted char literal (`'a'`, `'\n'`) into a byte.
pub fn unescape_char_literal(raw: &str) -> Result<u8, &'static str> {
    let inner = raw
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .ok_or("char literal must be enclosed in single quotes")?;

    match inner.as_bytes() {
        [b'\\', esc] => match esc {
            b'n' => Ok(b'\n'),
            b't' => Ok(b'\t'),
            b'r' => Ok(b'\r'),
            b'\\' => Ok(b'\\'),
            b'\'' => Ok(b'\''),
            b'0' => Ok(b'\0'),
            _ => Err("unknown escape sequence in char literal"),
        },
        [b] if *b != b'\\' && *b != b'\'' && *b < 0x80 => Ok(*b),
        [] => Err("empty char literal"),
        _ => Err("invalid char literal"),
    }
}
