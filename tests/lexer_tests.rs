use kinetc::diagnostics::DiagnosticBag;
use kinetc::interner::{Interner, SymbolId};
use kinetc::lexer::{
    lex, parse_float_literal, parse_int_literal, parse_mem_size_literal, unescape_char_literal,
    unescape_string_literal,
};
use kinetc::source::{FileId, LineCol, SourceMap, Span};
use kinetc::token::{Token, TokenKind};

fn lex_kinds(src: &str) -> (Vec<TokenKind>, DiagnosticBag) {
    let mut diags = DiagnosticBag::new();
    let tokens = lex(FileId(0), src, &mut diags);
    let kinds = tokens.into_iter().map(|t| t.kind).collect();
    (kinds, diags)
}

fn lex_with_slices(src: &str) -> (Vec<(TokenKind, &str)>, DiagnosticBag) {
    let mut diags = DiagnosticBag::new();
    let tokens = lex(FileId(0), src, &mut diags);
    let pairs = tokens
        .into_iter()
        .map(|t| {
            let start = t.span.start as usize;
            let end = t.span.end() as usize;
            (t.kind, &src[start..end])
        })
        .collect();
    (pairs, diags)
}

#[test]
fn test_empty_and_whitespace_only() {
    let mut diags = DiagnosticBag::new();
    let tokens = lex(FileId(0), "", &mut diags);
    assert!(!diags.has_errors());
    assert_eq!(tokens, vec![Token::new(TokenKind::Eof, Span::new(0, 0))]);

    let ws = "  \t\r\n  \n\t ";
    let tokens = lex(FileId(0), ws, &mut diags);
    assert!(!diags.has_errors());
    assert_eq!(
        tokens,
        vec![Token::new(TokenKind::Eof, Span::new(ws.len() as u32, 0))]
    );
}

#[test]
fn test_all_keywords() {
    let src = "fn var const struct soa arena if else for while break continue return import extern as volatile true false null";
    let (kinds, diags) = lex_kinds(src);
    assert!(!diags.has_errors());
    assert_eq!(
        kinds,
        vec![
            TokenKind::KwFn,
            TokenKind::KwVar,
            TokenKind::KwConst,
            TokenKind::KwStruct,
            TokenKind::KwSoa,
            TokenKind::KwArena,
            TokenKind::KwIf,
            TokenKind::KwElse,
            TokenKind::KwFor,
            TokenKind::KwWhile,
            TokenKind::KwBreak,
            TokenKind::KwContinue,
            TokenKind::KwReturn,
            TokenKind::KwImport,
            TokenKind::KwExtern,
            TokenKind::KwAs,
            TokenKind::KwVolatile,
            TokenKind::KwTrue,
            TokenKind::KwFalse,
            TokenKind::KwNull,
            TokenKind::Eof,
        ]
    );
}

#[test]
fn test_all_primitive_types() {
    let src = "i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 bool void usize";
    let (kinds, diags) = lex_kinds(src);
    assert!(!diags.has_errors());
    let expected = vec![
        TokenKind::TyI8,
        TokenKind::TyI16,
        TokenKind::TyI32,
        TokenKind::TyI64,
        TokenKind::TyU8,
        TokenKind::TyU16,
        TokenKind::TyU32,
        TokenKind::TyU64,
        TokenKind::TyF32,
        TokenKind::TyF64,
        TokenKind::TyBool,
        TokenKind::TyVoid,
        TokenKind::TyUsize,
        TokenKind::Eof,
    ];
    assert_eq!(kinds, expected);
    for &k in &expected[..expected.len() - 1] {
        assert!(k.is_prim_type());
    }
    assert!(!TokenKind::KwFn.is_prim_type());
    assert!(!TokenKind::Ident.is_prim_type());
}

#[test]
fn test_identifiers_and_keyword_prefixes() {
    let src = "_ _foo foo_123 fn_name var1 i32x truex null_ptr SOA ARENA";
    let (pairs, diags) = lex_with_slices(src);
    assert!(!diags.has_errors());
    assert_eq!(
        pairs,
        vec![
            (TokenKind::Ident, "_"),
            (TokenKind::Ident, "_foo"),
            (TokenKind::Ident, "foo_123"),
            (TokenKind::Ident, "fn_name"),
            (TokenKind::Ident, "var1"),
            (TokenKind::Ident, "i32x"),
            (TokenKind::Ident, "truex"),
            (TokenKind::Ident, "null_ptr"),
            (TokenKind::Ident, "SOA"),
            (TokenKind::Ident, "ARENA"),
            (TokenKind::Eof, ""),
        ]
    );
}

#[test]
fn test_all_punctuation_and_operators() {
    let src = "( ) { } [ ] ; , : . ... @ -> + - * / % ++ -- = += -= *= /= == != < <= > >= && || ! & | ^ ~ << >>";
    let (kinds, diags) = lex_kinds(src);
    assert!(!diags.has_errors());
    assert_eq!(
        kinds,
        vec![
            TokenKind::LParen,
            TokenKind::RParen,
            TokenKind::LBrace,
            TokenKind::RBrace,
            TokenKind::LBracket,
            TokenKind::RBracket,
            TokenKind::Semi,
            TokenKind::Comma,
            TokenKind::Colon,
            TokenKind::Dot,
            TokenKind::DotDotDot,
            TokenKind::At,
            TokenKind::Arrow,
            TokenKind::Plus,
            TokenKind::Minus,
            TokenKind::Star,
            TokenKind::Slash,
            TokenKind::Percent,
            TokenKind::PlusPlus,
            TokenKind::MinusMinus,
            TokenKind::Eq,
            TokenKind::PlusEq,
            TokenKind::MinusEq,
            TokenKind::StarEq,
            TokenKind::SlashEq,
            TokenKind::EqEq,
            TokenKind::BangEq,
            TokenKind::Lt,
            TokenKind::LtEq,
            TokenKind::Gt,
            TokenKind::GtEq,
            TokenKind::AmpAmp,
            TokenKind::PipePipe,
            TokenKind::Bang,
            TokenKind::Amp,
            TokenKind::Pipe,
            TokenKind::Caret,
            TokenKind::Tilde,
            TokenKind::Shl,
            TokenKind::Shr,
            TokenKind::Eof,
        ]
    );
}

#[test]
fn test_adjacent_operators_maximal_munch() {
    let src = "a+++b--c->d<<=>>=&&||!=!=";
    let (kinds, diags) = lex_kinds(src);
    assert!(!diags.has_errors());
    assert_eq!(
        kinds,
        vec![
            TokenKind::Ident,
            TokenKind::PlusPlus,
            TokenKind::Plus,
            TokenKind::Ident,
            TokenKind::MinusMinus,
            TokenKind::Ident,
            TokenKind::Arrow,
            TokenKind::Ident,
            TokenKind::Shl,
            TokenKind::Eq,
            TokenKind::Shr,
            TokenKind::Eq,
            TokenKind::AmpAmp,
            TokenKind::PipePipe,
            TokenKind::BangEq,
            TokenKind::BangEq,
            TokenKind::Eof,
        ]
    );
}

#[test]
fn test_dot_dotdot_dotdotdot_and_member_after_int() {
    let src = ". .. ... .... 10.foo 10..20 10...";
    let (pairs, diags) = lex_with_slices(src);
    assert!(!diags.has_errors());
    assert_eq!(
        pairs,
        vec![
            (TokenKind::Dot, "."),
            (TokenKind::Dot, "."),
            (TokenKind::Dot, "."),
            (TokenKind::DotDotDot, "..."),
            (TokenKind::DotDotDot, "..."),
            (TokenKind::Dot, "."),
            (TokenKind::IntLit, "10"),
            (TokenKind::Dot, "."),
            (TokenKind::Ident, "foo"),
            (TokenKind::IntLit, "10"),
            (TokenKind::Dot, "."),
            (TokenKind::Dot, "."),
            (TokenKind::IntLit, "20"),
            (TokenKind::IntLit, "10"),
            (TokenKind::DotDotDot, "..."),
            (TokenKind::Eof, ""),
        ]
    );
}

#[test]
fn test_line_comments() {
    let src = "var x = 1; // comment with utf-8: olá 🚀\r\nvar y = 2; // trailing comment at eof";
    let (pairs, diags) = lex_with_slices(src);
    assert!(!diags.has_errors());
    assert_eq!(
        pairs,
        vec![
            (TokenKind::KwVar, "var"),
            (TokenKind::Ident, "x"),
            (TokenKind::Eq, "="),
            (TokenKind::IntLit, "1"),
            (TokenKind::Semi, ";"),
            (TokenKind::KwVar, "var"),
            (TokenKind::Ident, "y"),
            (TokenKind::Eq, "="),
            (TokenKind::IntLit, "2"),
            (TokenKind::Semi, ";"),
            (TokenKind::Eof, ""),
        ]
    );
}

#[test]
fn test_nested_block_comments() {
    let src = "a /* outer /* inner /* deep */ still inner */ still outer */ b /* simple */ c";
    let (pairs, diags) = lex_with_slices(src);
    assert!(!diags.has_errors());
    assert_eq!(
        pairs,
        vec![
            (TokenKind::Ident, "a"),
            (TokenKind::Ident, "b"),
            (TokenKind::Ident, "c"),
            (TokenKind::Eof, ""),
        ]
    );
}

#[test]
fn test_unterminated_block_comments_e0101() {
    for src in [
        "var x = 1; /* unterminated",
        "/* outer /* inner */ still open",
        "/*/",
    ] {
        let (_, diags) = lex_kinds(src);
        assert!(diags.has_errors(), "expected error for `{src}`");
        assert!(
            diags.has_code("E0101"),
            "expected E0101 for `{src}`, got {:?}",
            diags.items()
        );
    }
}

#[test]
fn test_decimal_hex_binary_literals() {
    let src = "0 42 1_000_000 0xFF 0Xdead_BEEF 0b1010_0101 0B11 0x10B";
    let (pairs, diags) = lex_with_slices(src);
    assert!(!diags.has_errors());
    assert_eq!(
        pairs,
        vec![
            (TokenKind::IntLit, "0"),
            (TokenKind::IntLit, "42"),
            (TokenKind::IntLit, "1_000_000"),
            (TokenKind::IntLit, "0xFF"),
            (TokenKind::IntLit, "0Xdead_BEEF"),
            (TokenKind::IntLit, "0b1010_0101"),
            (TokenKind::IntLit, "0B11"),
            (TokenKind::IntLit, "0x10B"),
            (TokenKind::Eof, ""),
        ]
    );
}

#[test]
fn test_invalid_hex_and_binary_literals_e0104() {
    for src in ["0x", "0X_", "0x;", "0b", "0B_", "0b102"] {
        let (_, diags) = lex_kinds(src);
        assert!(diags.has_errors(), "expected error for `{src}`");
        assert!(
            diags.has_code("E0104"),
            "expected E0104 for `{src}`, got {:?}",
            diags.items()
        );
    }
}

#[test]
fn test_float_literals_and_exponents() {
    let src = "3.14 0.016 1_000.5_25 1.5e10 2.0E-5 3.0e+2";
    let (pairs, diags) = lex_with_slices(src);
    assert!(!diags.has_errors());
    assert_eq!(
        pairs,
        vec![
            (TokenKind::FloatLit, "3.14"),
            (TokenKind::FloatLit, "0.016"),
            (TokenKind::FloatLit, "1_000.5_25"),
            (TokenKind::FloatLit, "1.5e10"),
            (TokenKind::FloatLit, "2.0E-5"),
            (TokenKind::FloatLit, "3.0e+2"),
            (TokenKind::Eof, ""),
        ]
    );

    let (_, err_diags) = lex_kinds("1.5e+");
    assert!(err_diags.has_code("E0104"));
}

#[test]
fn test_mem_size_literals_and_suffix_boundaries() {
    let src = "512B 4KB 2MB 1_024KB 4B; 4KB) 4KB_foo 4KB2 4kb 10MBx";
    let (pairs, diags) = lex_with_slices(src);
    assert!(!diags.has_errors());
    assert_eq!(
        pairs,
        vec![
            (TokenKind::MemSizeLit, "512B"),
            (TokenKind::MemSizeLit, "4KB"),
            (TokenKind::MemSizeLit, "2MB"),
            (TokenKind::MemSizeLit, "1_024KB"),
            (TokenKind::MemSizeLit, "4B"),
            (TokenKind::Semi, ";"),
            (TokenKind::MemSizeLit, "4KB"),
            (TokenKind::RParen, ")"),
            (TokenKind::IntLit, "4"),
            (TokenKind::Ident, "KB_foo"),
            (TokenKind::IntLit, "4"),
            (TokenKind::Ident, "KB2"),
            (TokenKind::IntLit, "4"),
            (TokenKind::Ident, "kb"),
            (TokenKind::IntLit, "10"),
            (TokenKind::Ident, "MBx"),
            (TokenKind::Eof, ""),
        ]
    );
}

#[test]
fn test_string_literals_and_valid_escapes() {
    let src = r#""" "hello" "a\nb\tc\rd\\e\"f\0" "olá 🚀""#;
    let (pairs, diags) = lex_with_slices(src);
    assert!(!diags.has_errors());
    assert_eq!(
        pairs,
        vec![
            (TokenKind::StringLit, r#""""#),
            (TokenKind::StringLit, r#""hello""#),
            (TokenKind::StringLit, r#""a\nb\tc\rd\\e\"f\0""#),
            (TokenKind::StringLit, r#""olá 🚀""#),
            (TokenKind::Eof, ""),
        ]
    );
}

#[test]
fn test_string_literal_errors_e0102() {
    let (_, d1) = lex_kinds("\"unterminated");
    assert!(d1.has_code("E0102"));

    let (kinds, d2) = lex_kinds("\"line1\nvar x = 1;");
    assert!(d2.has_code("E0102"));
    assert_eq!(
        kinds,
        vec![
            TokenKind::StringLit,
            TokenKind::KwVar,
            TokenKind::Ident,
            TokenKind::Eq,
            TokenKind::IntLit,
            TokenKind::Semi,
            TokenKind::Eof,
        ]
    );

    let (_, d3) = lex_kinds(r#""bad \q escape""#);
    assert!(d3.has_code("E0102"));

    let (_, d4) = lex_kinds("\"abc\\");
    assert!(d4.has_code("E0102"));
}

#[test]
fn test_char_literals_valid() {
    let src = r#"'a' '0' ' ' '\n' '\t' '\r' '\\' '\'' '\0'"#;
    let (pairs, diags) = lex_with_slices(src);
    assert!(!diags.has_errors());
    assert_eq!(
        pairs,
        vec![
            (TokenKind::CharLit, "'a'"),
            (TokenKind::CharLit, "'0'"),
            (TokenKind::CharLit, "' '"),
            (TokenKind::CharLit, r"'\n'"),
            (TokenKind::CharLit, r"'\t'"),
            (TokenKind::CharLit, r"'\r'"),
            (TokenKind::CharLit, r"'\\'"),
            (TokenKind::CharLit, r"'\''"),
            (TokenKind::CharLit, r"'\0'"),
            (TokenKind::Eof, ""),
        ]
    );
}

#[test]
fn test_char_literal_errors_e0103() {
    for src in ["''", "'a", "'", "'ab'", r"'\z'", "'é'", "'\\\n"] {
        let (_, diags) = lex_kinds(src);
        assert!(diags.has_errors(), "expected error for `{src}`");
        assert!(
            diags.has_code("E0103"),
            "expected E0103 for `{src}`, got {:?}",
            diags.items()
        );
    }
}

#[test]
fn test_unexpected_ascii_and_utf8_bytes_e0105() {
    let src = "var $ # ? ` é 🚀 x";
    let (pairs, diags) = lex_with_slices(src);
    assert_eq!(diags.error_count(), 6);
    assert!(diags.has_code("E0105"));
    assert_eq!(
        pairs,
        vec![
            (TokenKind::KwVar, "var"),
            (TokenKind::Invalid, "$"),
            (TokenKind::Invalid, "#"),
            (TokenKind::Invalid, "?"),
            (TokenKind::Invalid, "`"),
            (TokenKind::Invalid, "é"),
            (TokenKind::Invalid, "🚀"),
            (TokenKind::Ident, "x"),
            (TokenKind::Eof, ""),
        ]
    );
}

#[test]
fn test_parse_int_literal() {
    assert_eq!(parse_int_literal("0"), Ok(0));
    assert_eq!(parse_int_literal("42"), Ok(42));
    assert_eq!(parse_int_literal("1_000_000"), Ok(1_000_000));
    assert_eq!(parse_int_literal("0xFF_00"), Ok(0xFF00));
    assert_eq!(parse_int_literal("0Xdead_BEEF"), Ok(0xDEAD_BEEF));
    assert_eq!(parse_int_literal("0b1010_0101"), Ok(0b1010_0101));
    assert_eq!(parse_int_literal("0B1111"), Ok(15));
    assert_eq!(parse_int_literal("18446744073709551615"), Ok(u64::MAX));
    assert_eq!(parse_int_literal("0xFFFF_FFFF_FFFF_FFFF"), Ok(u64::MAX));

    assert!(parse_int_literal("").is_err());
    assert!(parse_int_literal("0x").is_err());
    assert!(parse_int_literal("0b_").is_err());
    assert!(parse_int_literal("0b102").is_err());
    assert!(parse_int_literal("12a").is_err());
    assert!(parse_int_literal("18446744073709551616").is_err()); // u64::MAX + 1
}

#[test]
fn test_parse_mem_size_literal() {
    assert_eq!(parse_mem_size_literal("0B"), Ok(0));
    assert_eq!(parse_mem_size_literal("512B"), Ok(512));
    assert_eq!(parse_mem_size_literal("4KB"), Ok(4 * 1024));
    assert_eq!(parse_mem_size_literal("2MB"), Ok(2 * 1024 * 1024));
    assert_eq!(parse_mem_size_literal("1_024KB"), Ok(1024 * 1024));

    assert!(parse_mem_size_literal("").is_err());
    assert!(parse_mem_size_literal("KB").is_err());
    assert!(parse_mem_size_literal("4GB").is_err());
    assert!(parse_mem_size_literal("0x10B").is_err());
    assert!(parse_mem_size_literal("18446744073709551615KB").is_err());
    assert!(parse_mem_size_literal("18446744073709551615MB").is_err());
}

#[test]
fn test_parse_float_literal() {
    assert!((parse_float_literal("3.14").unwrap_or(0.0) - (314.0 / 100.0)).abs() < 1e-12);
    assert!((parse_float_literal("0.016").unwrap_or(0.0) - 0.016).abs() < 1e-12);
    assert!((parse_float_literal("1_000.25").unwrap_or(0.0) - 1000.25).abs() < 1e-12);
    assert!((parse_float_literal("1.5e-3").unwrap_or(0.0) - 0.0015).abs() < 1e-12);
    assert!((parse_float_literal("2.5E+2").unwrap_or(0.0) - 250.0).abs() < 1e-12);

    assert!(parse_float_literal("").is_err());
    assert!(parse_float_literal("NaN").is_err());
    assert!(parse_float_literal("inf").is_err());
    assert!(parse_float_literal("1.2.3").is_err());
    assert!(parse_float_literal("1e400").is_err());
}

#[test]
fn test_unescape_string_literal() {
    assert_eq!(unescape_string_literal(r#""""#), Ok(String::new()));
    assert_eq!(
        unescape_string_literal(r#""hello\nworld\t!\r\\\"\0""#),
        Ok("hello\nworld\t!\r\\\"\0".to_string())
    );
    assert_eq!(
        unescape_string_literal(r#""olá 🚀""#),
        Ok("olá 🚀".to_string())
    );

    assert!(unescape_string_literal("no_quotes").is_err());
    assert!(unescape_string_literal(r#""missing_end"#).is_err());
    assert!(unescape_string_literal(r#""\q""#).is_err());
    assert_eq!(
        unescape_string_literal(r#""abc\"""#),
        Ok("abc\"".to_string())
    );
    assert!(unescape_string_literal("\"abc\\\"").is_err());
    assert!(unescape_string_literal("\"abc\\").is_err());
}

#[test]
fn test_unescape_char_literal() {
    assert_eq!(unescape_char_literal("'a'"), Ok(b'a'));
    assert_eq!(unescape_char_literal("'Z'"), Ok(b'Z'));
    assert_eq!(unescape_char_literal(r"'\n'"), Ok(b'\n'));
    assert_eq!(unescape_char_literal(r"'\t'"), Ok(b'\t'));
    assert_eq!(unescape_char_literal(r"'\r'"), Ok(b'\r'));
    assert_eq!(unescape_char_literal(r"'\\'"), Ok(b'\\'));
    assert_eq!(unescape_char_literal(r"'\''"), Ok(b'\''));
    assert_eq!(unescape_char_literal(r"'\0'"), Ok(b'\0'));

    assert!(unescape_char_literal("''").is_err());
    assert!(unescape_char_literal("'ab'").is_err());
    assert!(unescape_char_literal("'é'").is_err());
    assert!(unescape_char_literal(r"'\x'").is_err());
    assert!(unescape_char_literal("'").is_err());
    assert!(unescape_char_literal("a").is_err());
}

#[test]
fn test_zero_copy_token_size_and_source_slice() {
    assert!(std::mem::size_of::<Token>() <= 16);
    assert_eq!(std::mem::size_of::<TokenKind>(), 1);

    let mut sm = SourceMap::new();
    let src = "fn main() -> i32 { return 42; }";
    let fid = sm.add_file("main.kn", src.to_string());
    let mut diags = DiagnosticBag::new();
    let tokens = lex(fid, src, &mut diags);
    assert!(!diags.has_errors());

    assert_eq!(sm.slice(fid, tokens[0].span), "fn");
    assert_eq!(sm.slice(fid, tokens[1].span), "main");
    assert_eq!(sm.slice(fid, tokens[4].span), "->");
    assert_eq!(sm.slice(fid, tokens[5].span), "i32");
    assert_eq!(sm.slice(fid, tokens[8].span), "42");
}

#[test]
fn test_source_map_o_log_n_line_col() {
    let mut sm = SourceMap::new();
    let src = "line one\nline two\r\nline three";
    let fid = sm.add_file("test.kn", src.to_string());

    let file = sm.get(fid).expect("file must exist");
    assert_eq!(file.line_count(), 3);
    assert_eq!(sm.line_text(fid, 1), "line one");
    assert_eq!(sm.line_text(fid, 2), "line two");
    assert_eq!(sm.line_text(fid, 3), "line three");
    assert_eq!(sm.line_text(fid, 0), "");
    assert_eq!(sm.line_text(fid, 99), "");

    assert_eq!(sm.line_col(fid, 0), LineCol { line: 1, col: 1 });
    assert_eq!(sm.line_col(fid, 4), LineCol { line: 1, col: 5 });
    assert_eq!(sm.line_col(fid, 9), LineCol { line: 2, col: 1 });
    assert_eq!(sm.line_col(fid, 19), LineCol { line: 3, col: 1 });
    assert_eq!(sm.line_col(fid, 1000), LineCol { line: 3, col: 11 });

    let merged = Span::new(5, 3).merge(Span::new(10, 4));
    assert_eq!(merged, Span::new(5, 9));
}

#[test]
fn test_interner_dedup_lookup_and_stress() {
    let mut interner = Interner::new();
    assert!(interner.is_empty());
    assert_eq!(interner.lookup("foo"), None);

    let a1 = interner.intern("foo");
    let a2 = interner.intern("foo");
    let b = interner.intern("bar");
    let empty = interner.intern("");

    assert_eq!(a1, a2);
    assert_ne!(a1, b);
    assert_eq!(interner.len(), 3);
    assert_eq!(interner.lookup("foo"), Some(a1));
    assert_eq!(interner.lookup("bar"), Some(b));
    assert_eq!(interner.lookup("baz"), None);
    assert_eq!(interner.resolve(a1), "foo");
    assert_eq!(interner.resolve(b), "bar");
    assert_eq!(interner.resolve(empty), "");
    assert_eq!(interner.resolve(SymbolId(999_999)), "");

    for i in 0..1000 {
        let name = format!("sym_{i}");
        let id1 = interner.intern(&name);
        let id2 = interner.intern(&name);
        assert_eq!(id1, id2);
        assert_eq!(interner.resolve(id1), name);
    }
    assert_eq!(interner.len(), 1003);
}

#[test]
fn test_realistic_kinet_program_lexing() {
    let src = r#"
import std.io;

extern fn printf(fmt: *u8, ...) -> i32;

soa struct Particle {
    x: f32,
    y: f32,
}

/* Main entry /* nested comment */ */
fn main() -> i32 {
    arena frame = 4KB;
    var count: usize = 1_000;
    var dt: f32 = 0.016;
    var ch: u8 = '\n';
    var volatile reg: u32 = 0xFF00_00FF;
    count += 1;
    count++;
    printf("dt=%f\n", dt);
    return 0;
}
"#;
    let mut sm = SourceMap::new();
    let fid = sm.add_file("particles.kn", src.to_string());
    let mut diags = DiagnosticBag::new();
    let tokens = lex(fid, src, &mut diags);

    assert!(!diags.has_errors(), "unexpected diags: {:?}", diags.items());
    assert_eq!(tokens.last().map(|t| t.kind), Some(TokenKind::Eof));
    assert!(tokens.iter().any(|t| t.kind == TokenKind::KwSoa));
    assert!(tokens.iter().any(|t| t.kind == TokenKind::KwArena));
    assert!(tokens.iter().any(|t| t.kind == TokenKind::MemSizeLit));
    assert!(tokens.iter().any(|t| t.kind == TokenKind::DotDotDot));
    assert!(tokens.iter().any(|t| t.kind == TokenKind::KwVolatile));
}

#[test]
fn test_arbitrary_utf8_and_edge_cases_never_panic() {
    let tricky_inputs = [
        "\0\0\0",
        "\"\\é\" '\\é' /* é /* 🚀 */",
        "////////////////////",
        "/*/*/*/*/*/*/*/*/*",
        "\"\"\"\"\"\"\"\"",
        "''''''''''",
        "0x0x0b0B1.2.3.4e+e-e",
        "123KBMBB0B0KB0MB",
        "日本語 identifiers 🚀🔥✨",
        "'\\\r\n' \"\\\r\n\" /* \r\n */",
    ];

    for input in tricky_inputs {
        let mut diags = DiagnosticBag::new();
        let tokens = lex(FileId(0), input, &mut diags);
        assert_eq!(tokens.last().map(|t| t.kind), Some(TokenKind::Eof));
    }
}
