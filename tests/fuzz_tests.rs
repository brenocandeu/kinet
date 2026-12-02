//! Deterministic fuzzing suite ensuring zero panics across all compiler phases.

use std::path::PathBuf;

use kinetc::codegen_c::{self, CodegenOptions};
use kinetc::diagnostics::DiagnosticBag;
use kinetc::driver::{check_source, compile_source_to_c};
use kinetc::interner::Interner;
use kinetc::lexer;
use kinetc::parser;
use kinetc::sema;
use kinetc::source::SourceMap;

/// Deterministic xorshift64 PRNG.
struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }
}

/// Exercises `check_source`, `compile_source_to_c`, and direct `generate_c` (even on error ASTs).
fn run_full_pipeline_no_panic(label: &str, src: &str) {
    let chk = check_source(label, src);
    let _human = chk.diags.render_human(&chk.sources, false);
    let _human_color = chk.diags.render_human(&chk.sources, true);
    let _json = chk.diags.render_json(&chk.sources);

    let _hosted = compile_source_to_c(
        label,
        src,
        CodegenOptions {
            freestanding: false,
            emit_line_directives: true,
        },
    );
    let _freestanding = compile_source_to_c(
        label,
        src,
        CodegenOptions {
            freestanding: true,
            emit_line_directives: true,
        },
    );

    let mut sources = SourceMap::new();
    let file_id = sources.add_file(label, src.to_string());
    let mut diags = DiagnosticBag::new();
    let mut interner = Interner::new();
    let tokens = lexer::lex(file_id, src, &mut diags);
    let ast = parser::parse(file_id, src, &tokens, &mut interner, &mut diags);
    let sema_res = sema::analyze(&ast, &interner, &mut diags);
    let _c_hosted = codegen_c::generate_c(
        &ast,
        &sema_res,
        &interner,
        &sources,
        CodegenOptions {
            freestanding: false,
            emit_line_directives: true,
        },
    );
    let _c_free = codegen_c::generate_c(
        &ast,
        &sema_res,
        &interner,
        &sources,
        CodegenOptions {
            freestanding: true,
            emit_line_directives: false,
        },
    );
}

#[test]
fn fuzz_01_500_random_ascii_and_utf8_streams() {
    let mut rng = XorShift64::new(0xC0DE_CAFE_1234_5678);
    let utf8_pool: &[char] = &[
        '\0',
        '\t',
        '\n',
        '\r',
        ' ',
        '!',
        '"',
        '#',
        '$',
        '%',
        '&',
        '\'',
        '(',
        ')',
        '*',
        '+',
        ',',
        '-',
        '.',
        '/',
        '0',
        '1',
        '9',
        ':',
        ';',
        '<',
        '=',
        '>',
        '?',
        '@',
        'A',
        'B',
        'K',
        'M',
        'Z',
        '[',
        '\\',
        ']',
        '^',
        '_',
        '`',
        'a',
        'b',
        'f',
        'n',
        'x',
        'z',
        '{',
        '|',
        '}',
        '~',
        '\u{007F}',
        '\u{00E9}',  // é
        '\u{03B1}',  // α
        '\u{4E2D}',  // 中
        '\u{1F680}', // 🚀
    ];

    let mut cases_run = 0usize;
    for case_idx in 0..500usize {
        let len = rng.next_usize(256);
        let mut s = String::with_capacity(len * 2);
        for _ in 0..len {
            if rng.next_usize(4) == 0 {
                let b = (rng.next_u64() & 0x7F) as u8;
                s.push(b as char);
            } else {
                let ch = utf8_pool[rng.next_usize(utf8_pool.len())];
                s.push(ch);
            }
        }
        run_full_pipeline_no_panic(&format!("fuzz_ascii_utf8_{case_idx}.kn"), &s);
        cases_run += 1;
    }
    assert_eq!(cases_run, 500);
}

#[test]
fn fuzz_02_500_random_valid_token_streams() {
    let mut rng = XorShift64::new(0xFEED_FACE_8765_4321);
    let token_pool: &[&str] = &[
        "fn",
        "struct",
        "soa",
        "arena",
        "var",
        "const",
        "extern",
        "\"C\"",
        "import",
        "if",
        "else",
        "while",
        "for",
        "return",
        "break",
        "continue",
        "as",
        "volatile",
        "true",
        "false",
        "null",
        "i8",
        "i16",
        "i32",
        "i64",
        "u8",
        "u16",
        "u32",
        "u64",
        "f32",
        "f64",
        "bool",
        "void",
        "usize",
        "@no_alloc",
        "@max_mem",
        "@packed",
        "@unknown",
        "@",
        "main",
        "foo",
        "bar",
        "x",
        "y",
        "p",
        "s",
        "a",
        "alloc",
        ".alloc(",
        ".len",
        ".ptr",
        "0",
        "1",
        "42",
        "0xFF",
        "0b1010",
        "3.14",
        "1.5e-2",
        "16B",
        "4KB",
        "2MB",
        "0B",
        "\"hi\\n\"",
        "'a'",
        "(",
        ")",
        "{",
        "}",
        "[",
        "]",
        ";",
        ",",
        ":",
        ".",
        "...",
        "+",
        "-",
        "*",
        "/",
        "%",
        "=",
        "==",
        "!=",
        "<",
        "<=",
        ">",
        ">=",
        "&&",
        "||",
        "&",
        "|",
        "^",
        "~",
        "<<",
        ">>",
        "++",
        "--",
        "+=",
        "-=",
        "*=",
        "/=",
        "->",
        "!",
        "// comment\n",
        "/* block */",
    ];

    let mut cases_run = 0usize;
    for case_idx in 0..500usize {
        let count = 1 + rng.next_usize(80);
        let mut s = String::with_capacity(count * 6);
        for i in 0..count {
            if i > 0 && rng.next_usize(5) != 0 {
                s.push(' ');
            }
            let tok = token_pool[rng.next_usize(token_pool.len())];
            s.push_str(tok);
            if rng.next_usize(12) == 0 {
                s.push('\n');
            }
        }
        run_full_pipeline_no_panic(&format!("fuzz_tokens_{case_idx}.kn"), &s);
        cases_run += 1;
    }
    assert_eq!(cases_run, 500);
}

#[test]
fn fuzz_03_550_mutation_and_truncation_of_real_programs() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let hello = std::fs::read_to_string(manifest.join("examples/hello.kn"))
        .expect("read examples/hello.kn");
    let game = std::fs::read_to_string(manifest.join("examples/game_soa_arena.kn"))
        .expect("read examples/game_soa_arena.kn");
    let blink = std::fs::read_to_string(manifest.join("examples/blink_baremetal.kn"))
        .expect("read examples/blink_baremetal.kn");
    let complex_snippet = r#"
@packed
struct Header { tag: u32; flags: [4]u8; }
soa struct Agent { x: f32; y: f32; hp: i32; }
const CAP: usize = 4KB;
@no_alloc
@max_mem(2KB)
fn step(a: []Agent, h: *volatile Header) -> i32 {
    var acc: i32 = -1;
    for (var i: usize = 0; i < a.len; i++) {
        a[i].x += 1.5;
        acc += a[i].hp;
    }
    h.tag = h.tag ^ 0xFF;
    return acc;
}
fn main() -> i32 {
    arena pool(CAP) {
        var arr = pool.alloc(Agent, 16);
        var hdr = pool.alloc(Header);
        return step(arr, hdr as *volatile Header);
    }
}
"#
    .to_string();

    let corpora = [&hello, &game, &blink, &complex_snippet];
    let mut cases_run = 0usize;

    for (ci, corpus) in corpora.iter().enumerate() {
        let boundaries: Vec<usize> = corpus
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(corpus.len()))
            .collect();
        let step = (boundaries.len() / 25).max(1);
        for (local_count, &b) in boundaries.iter().step_by(step).enumerate() {
            if local_count >= 25 {
                break;
            }
            let prefix = &corpus[..b];
            run_full_pipeline_no_panic(&format!("fuzz_trunc_pre_{ci}_{b}.kn"), prefix);
            cases_run += 1;

            let suffix = &corpus[b..];
            run_full_pipeline_no_panic(&format!("fuzz_trunc_suf_{ci}_{b}.kn"), suffix);
            cases_run += 1;
        }
    }

    let mut rng = XorShift64::new(0xDEAD_BEEF_1337_9001);
    let inject_pieces: &[&str] = &[
        "",
        "{",
        "}",
        "(",
        ")",
        "[",
        "]",
        ";",
        "\"",
        "'",
        "/*",
        "*/",
        "@",
        "arena",
        "soa",
        "99999999999999999999999999MB",
        "\\",
        "\0",
        "->",
        "as",
        "*volatile ",
    ];

    for mut_idx in 0..360usize {
        let base = corpora[mut_idx % corpora.len()];
        let mut bytes: Vec<u8> = base.as_bytes().to_vec();
        let num_ops = 1 + rng.next_usize(6);

        for _ in 0..num_ops {
            if bytes.is_empty() {
                break;
            }
            match rng.next_usize(4) {
                0 => {
                    let start = rng.next_usize(bytes.len());
                    let del_len =
                        1 + rng.next_usize(bytes.len().saturating_sub(start).clamp(1, 16));
                    let end = (start + del_len).min(bytes.len());
                    bytes.drain(start..end);
                }
                1 => {
                    let pos = rng.next_usize(bytes.len() + 1);
                    let piece = inject_pieces[rng.next_usize(inject_pieces.len())].as_bytes();
                    bytes.splice(pos..pos, piece.iter().copied());
                }
                2 => {
                    let pos = rng.next_usize(bytes.len());
                    bytes[pos] = (rng.next_u64() & 0x7F) as u8;
                }
                _ => {
                    let start = rng.next_usize(bytes.len());
                    let span_len =
                        1 + rng.next_usize(bytes.len().saturating_sub(start).clamp(1, 24));
                    let end = (start + span_len).min(bytes.len());
                    let chunk = bytes[start..end].to_vec();
                    let dst = rng.next_usize(bytes.len() + 1);
                    bytes.splice(dst..dst, chunk);
                }
            }
        }

        let mutated = String::from_utf8_lossy(&bytes).into_owned();
        run_full_pipeline_no_panic(&format!("fuzz_mut_{mut_idx}.kn"), &mutated);
        cases_run += 1;
    }

    assert!(
        cases_run >= 550,
        "expected >= 550 mutation/truncation cases, ran {cases_run}"
    );
}

#[test]
fn fuzz_04_adversarial_pathological_inputs() {
    let deep_parens_500 = format!(
        "fn main() -> i32 {{ return {}1{}; }}",
        "(".repeat(500),
        ")".repeat(500)
    );
    let deep_blocks_500 = format!(
        "fn main() -> i32 {{ {} return 0; {} }}",
        "{".repeat(500),
        "}".repeat(500)
    );
    let deep_ptr_types_500 = format!("fn f(x: {}i32) -> void {{}}", "*".repeat(500));
    let deep_slice_types_500 = format!("fn f(x: {}i32) -> void {{}}", "[]".repeat(500));
    let deep_if_400 = format!(
        "fn main() -> i32 {{ {} return 1; {} return 0; }}",
        "if (true) { ".repeat(400),
        "} ".repeat(400)
    );
    let deep_arena_300 = format!(
        "fn main() -> i32 {{ {} return 0; {} }}",
        "arena a(16B) { ".repeat(300),
        "} ".repeat(300)
    );
    let deep_block_comments = "/* ".repeat(1000);
    let long_ident = format!("fn {}() -> i32 {{ return 0; }}", "a".repeat(10_000));
    let null_bytes_everywhere = "fn\0 main(\0) -> \0i32 {\0 var x\0 = \0\"a\0b\"; \0return 0;\0}";

    let adversarial: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("whitespace_only", "   \t\r\n  \n\t ".to_string()),
        ("line_comment_only", "// just a comment without newline".to_string()),
        ("deep_parens_500", deep_parens_500),
        ("deep_blocks_500", deep_blocks_500),
        ("deep_ptr_types_500", deep_ptr_types_500),
        ("deep_slice_types_500", deep_slice_types_500),
        ("deep_if_400", deep_if_400),
        ("deep_arena_300", deep_arena_300),
        ("deep_unclosed_block_comments", deep_block_comments),
        ("unclosed_string", "fn main() -> i32 { var s = \"hello".to_string()),
        ("trailing_backslash_string", "fn main() -> i32 { var s = \"hello\\".to_string()),
        ("invalid_escapes_string", "fn main() -> i32 { var s = \"\\q\\x\\z\\u\"; return 0; }".to_string()),
        ("unclosed_char", "fn main() -> i32 { var c = 'a".to_string()),
        ("empty_char", "fn main() -> i32 { var c = ''; return 0; }".to_string()),
        ("huge_memsize", "fn main() -> i32 { arena a(99999999999999999999999999999999MB) { return 0; } }".to_string()),
        ("huge_int", "const X: i64 = 99999999999999999999999999999999999999;".to_string()),
        ("huge_hex", "const X: u64 = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFF;".to_string()),
        ("bad_bin_and_hex", "const A = 0b234; const B = 0x; const C = 1.2e+;".to_string()),
        ("huge_float_exp", "const F: f64 = 1.0e999999;".to_string()),
        ("long_ident_10k", long_ident),
        ("null_bytes_everywhere", null_bytes_everywhere.to_string()),
        ("recursive_struct_cycle", "struct A { b: B; } struct B { a: A; } fn main() -> i32 { return 0; }".to_string()),
        ("const_cycle", "const A: i32 = B; const B: i32 = A; fn main() -> i32 { return A; }".to_string()),
        ("zero_array_and_void_array", "struct S { a: [0]void; b: []void; } fn main() -> i32 { return 0; }".to_string()),
        ("c_keyword_identifiers", "struct int { float: i32; double: i32; } fn switch(case: i32) -> i32 { var default: i32 = case; return default; } fn main() -> i32 { var goto: int = int { float: 1, double: 2 }; return switch(goto.float + goto.double); }".to_string()),
        ("duplicate_everything", "struct S { x: i32; x: i32; } struct S { y: i32; } const C: i32 = 1; const C: i32 = 2; fn f(a: i32, a: i32) -> i32 { var v = 1; var v = 2; return a + v; } fn f() -> void {}".to_string()),
        ("deep_unary", format!("fn main() -> i32 {{ return {}1; }}", "-".repeat(400))),
        ("deep_postfix", format!("fn main() -> i32 {{ var x = 1; return x{}; }}", ".a[0]()".repeat(150))),
    ];

    for (name, src) in &adversarial {
        run_full_pipeline_no_panic(&format!("adversarial_{name}.kn"), src);
    }
}

#[test]
fn fuzz_05_adversarial_deep_parens_2000_no_stack_overflow() {
    let deep_parens_2000 = format!(
        "fn main() -> i32 {{ return {}1{}; }}",
        "(".repeat(2000),
        ")".repeat(2000)
    );
    run_full_pipeline_no_panic("adversarial_deep_parens_2000.kn", &deep_parens_2000);

    let deep_postfix_1000 = format!(
        "fn main() -> i32 {{ var x = 1; return x{}; }}",
        ".a[0]()".repeat(1000)
    );
    run_full_pipeline_no_panic("adversarial_deep_postfix_1000.kn", &deep_postfix_1000);

    let deep_binary_2000 = format!("fn main() -> i32 {{ return 1{}; }}", " + 1".repeat(2000));
    run_full_pipeline_no_panic("adversarial_deep_binary_2000.kn", &deep_binary_2000);

    let deep_else_if_1000 = format!(
        "fn main() -> i32 {{ if (false) {{ return 0; }} {} else {{ return 1; }} }}",
        "else if (false) { return 0; } ".repeat(1000)
    );
    run_full_pipeline_no_panic("adversarial_deep_else_if_1000.kn", &deep_else_if_1000);
}

#[test]
fn fuzz_06_synthetic_deep_ast_sema_and_codegen_no_stack_overflow() {
    use kinetc::ast::{Ast, Expr, ExprKind, IdRange, Item, ItemKind, Stmt, StmtKind, UnaryOp};
    use kinetc::source::Span;

    let mut sources = SourceMap::new();
    let file_id = sources.add_file("synthetic_deep.kn", String::new());
    let mut interner = Interner::new();
    let mut ast = Ast::with_capacity(file_id, 2048);

    // Bypass parser guards to test sema and codegen depth limits directly.
    let mut expr = ast.alloc_expr(Expr {
        kind: ExprKind::IntLit(1),
        span: Span::dummy(),
    });
    for _ in 0..1500 {
        expr = ast.alloc_expr(Expr {
            kind: ExprKind::Unary {
                op: UnaryOp::Neg,
                operand: expr,
            },
            span: Span::dummy(),
        });
    }

    let mut stmt = ast.alloc_stmt(Stmt {
        kind: StmtKind::Return { value: Some(expr) },
        span: Span::dummy(),
    });
    for _ in 0..1500 {
        let start = ast.extra_stmts.len() as u32;
        ast.extra_stmts.push(stmt);
        stmt = ast.alloc_stmt(Stmt {
            kind: StmtKind::Block {
                stmts: IdRange::new(start, 1),
            },
            span: Span::dummy(),
        });
    }

    let main_sym = interner.intern("main");
    let fn_item = ast.alloc_item(Item {
        kind: ItemKind::Fn {
            attrs: IdRange::empty(),
            name: main_sym,
            params: IdRange::empty(),
            ret_type: None,
            body: stmt,
        },
        span: Span::dummy(),
    });
    ast.top_items.push(fn_item);

    let mut diags = DiagnosticBag::new();
    let sema_res = sema::analyze(&ast, &interner, &mut diags);
    assert!(diags.has_errors(), "expected sema depth guard diagnostic");
    let _c_code = codegen_c::generate_c(
        &ast,
        &sema_res,
        &interner,
        &sources,
        CodegenOptions {
            freestanding: false,
            emit_line_directives: false,
        },
    );
}
