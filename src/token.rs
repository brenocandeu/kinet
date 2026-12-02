//! Compact zero-copy Token and TokenKind.

use crate::source::Span;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TokenKind {
    IntLit,
    FloatLit,
    MemSizeLit,
    StringLit,
    CharLit,
    Ident,

    KwFn,
    KwVar,
    KwConst,
    KwStruct,
    KwSoa,
    KwArena,
    KwIf,
    KwElse,
    KwFor,
    KwWhile,
    KwBreak,
    KwContinue,
    KwReturn,
    KwImport,
    KwExtern,
    KwAs,
    KwVolatile,
    KwTrue,
    KwFalse,
    KwNull,

    TyI8,
    TyI16,
    TyI32,
    TyI64,
    TyU8,
    TyU16,
    TyU32,
    TyU64,
    TyF32,
    TyF64,
    TyBool,
    TyVoid,
    TyUsize,

    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Colon,
    Dot,
    DotDotDot,
    At,
    Arrow,

    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    EqEq,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    AmpAmp,
    PipePipe,
    Bang,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,

    Eof,
    Invalid,
}

impl TokenKind {
    #[inline]
    pub const fn is_prim_type(self) -> bool {
        matches!(
            self,
            TokenKind::TyI8
                | TokenKind::TyI16
                | TokenKind::TyI32
                | TokenKind::TyI64
                | TokenKind::TyU8
                | TokenKind::TyU16
                | TokenKind::TyU32
                | TokenKind::TyU64
                | TokenKind::TyF32
                | TokenKind::TyF64
                | TokenKind::TyBool
                | TokenKind::TyVoid
                | TokenKind::TyUsize
        )
    }

    #[inline]
    pub fn lookup_keyword(s: &str) -> Option<TokenKind> {
        Self::lookup_keyword_bytes(s.as_bytes())
    }

    #[inline]
    pub fn lookup_keyword_bytes(b: &[u8]) -> Option<TokenKind> {
        match b.len() {
            2 => match b {
                b"fn" => Some(TokenKind::KwFn),
                b"if" => Some(TokenKind::KwIf),
                b"as" => Some(TokenKind::KwAs),
                b"i8" => Some(TokenKind::TyI8),
                b"u8" => Some(TokenKind::TyU8),
                _ => None,
            },
            3 => match b {
                b"var" => Some(TokenKind::KwVar),
                b"soa" => Some(TokenKind::KwSoa),
                b"for" => Some(TokenKind::KwFor),
                b"i16" => Some(TokenKind::TyI16),
                b"i32" => Some(TokenKind::TyI32),
                b"i64" => Some(TokenKind::TyI64),
                b"u16" => Some(TokenKind::TyU16),
                b"u32" => Some(TokenKind::TyU32),
                b"u64" => Some(TokenKind::TyU64),
                b"f32" => Some(TokenKind::TyF32),
                b"f64" => Some(TokenKind::TyF64),
                _ => None,
            },
            4 => match b {
                b"else" => Some(TokenKind::KwElse),
                b"true" => Some(TokenKind::KwTrue),
                b"null" => Some(TokenKind::KwNull),
                b"bool" => Some(TokenKind::TyBool),
                b"void" => Some(TokenKind::TyVoid),
                _ => None,
            },
            5 => match b {
                b"const" => Some(TokenKind::KwConst),
                b"arena" => Some(TokenKind::KwArena),
                b"while" => Some(TokenKind::KwWhile),
                b"break" => Some(TokenKind::KwBreak),
                b"false" => Some(TokenKind::KwFalse),
                b"usize" => Some(TokenKind::TyUsize),
                _ => None,
            },
            6 => match b {
                b"struct" => Some(TokenKind::KwStruct),
                b"return" => Some(TokenKind::KwReturn),
                b"import" => Some(TokenKind::KwImport),
                b"extern" => Some(TokenKind::KwExtern),
                _ => None,
            },
            8 => match b {
                b"continue" => Some(TokenKind::KwContinue),
                b"volatile" => Some(TokenKind::KwVolatile),
                _ => None,
            },
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            TokenKind::IntLit => "integer literal",
            TokenKind::FloatLit => "float literal",
            TokenKind::MemSizeLit => "memory size literal",
            TokenKind::StringLit => "string literal",
            TokenKind::CharLit => "char literal",
            TokenKind::Ident => "identifier",
            TokenKind::KwFn => "fn",
            TokenKind::KwVar => "var",
            TokenKind::KwConst => "const",
            TokenKind::KwStruct => "struct",
            TokenKind::KwSoa => "soa",
            TokenKind::KwArena => "arena",
            TokenKind::KwIf => "if",
            TokenKind::KwElse => "else",
            TokenKind::KwFor => "for",
            TokenKind::KwWhile => "while",
            TokenKind::KwBreak => "break",
            TokenKind::KwContinue => "continue",
            TokenKind::KwReturn => "return",
            TokenKind::KwImport => "import",
            TokenKind::KwExtern => "extern",
            TokenKind::KwAs => "as",
            TokenKind::KwVolatile => "volatile",
            TokenKind::KwTrue => "true",
            TokenKind::KwFalse => "false",
            TokenKind::KwNull => "null",
            TokenKind::TyI8 => "i8",
            TokenKind::TyI16 => "i16",
            TokenKind::TyI32 => "i32",
            TokenKind::TyI64 => "i64",
            TokenKind::TyU8 => "u8",
            TokenKind::TyU16 => "u16",
            TokenKind::TyU32 => "u32",
            TokenKind::TyU64 => "u64",
            TokenKind::TyF32 => "f32",
            TokenKind::TyF64 => "f64",
            TokenKind::TyBool => "bool",
            TokenKind::TyVoid => "void",
            TokenKind::TyUsize => "usize",
            TokenKind::LParen => "(",
            TokenKind::RParen => ")",
            TokenKind::LBrace => "{",
            TokenKind::RBrace => "}",
            TokenKind::LBracket => "[",
            TokenKind::RBracket => "]",
            TokenKind::Semi => ";",
            TokenKind::Comma => ",",
            TokenKind::Colon => ":",
            TokenKind::Dot => ".",
            TokenKind::DotDotDot => "...",
            TokenKind::At => "@",
            TokenKind::Arrow => "->",
            TokenKind::Plus => "+",
            TokenKind::Minus => "-",
            TokenKind::Star => "*",
            TokenKind::Slash => "/",
            TokenKind::Percent => "%",
            TokenKind::PlusPlus => "++",
            TokenKind::MinusMinus => "--",
            TokenKind::Eq => "=",
            TokenKind::PlusEq => "+=",
            TokenKind::MinusEq => "-=",
            TokenKind::StarEq => "*=",
            TokenKind::SlashEq => "/=",
            TokenKind::EqEq => "==",
            TokenKind::BangEq => "!=",
            TokenKind::Lt => "<",
            TokenKind::LtEq => "<=",
            TokenKind::Gt => ">",
            TokenKind::GtEq => ">=",
            TokenKind::AmpAmp => "&&",
            TokenKind::PipePipe => "||",
            TokenKind::Bang => "!",
            TokenKind::Amp => "&",
            TokenKind::Pipe => "|",
            TokenKind::Caret => "^",
            TokenKind::Tilde => "~",
            TokenKind::Shl => "<<",
            TokenKind::Shr => ">>",
            TokenKind::Eof => "EOF",
            TokenKind::Invalid => "invalid token",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    #[inline]
    pub const fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}

const _: () = assert!(std::mem::size_of::<Token>() <= 16);
