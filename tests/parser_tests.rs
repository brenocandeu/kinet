use kinetc::ast::{Ast, ExprKind, ItemKind, StmtKind, TypeNodeKind};
use kinetc::diagnostics::DiagnosticBag;
use kinetc::interner::Interner;
use kinetc::lexer;
use kinetc::parser;
use kinetc::source::{FileId, Span};
use kinetc::token::{Token, TokenKind};

fn parse_src(src: &str) -> (Ast, Interner, DiagnosticBag) {
    let mut diags = DiagnosticBag::new();
    let mut interner = Interner::new();
    let tokens = lexer::lex(FileId(0), src, &mut diags);
    let ast = parser::parse(FileId(0), src, &tokens, &mut interner, &mut diags);
    (ast, interner, diags)
}

fn parse_ok_dump(src: &str) -> String {
    let (ast, interner, diags) = parse_src(src);
    assert!(
        !diags.has_errors(),
        "unexpected diagnostics for `{src}`: {:?}",
        diags.items()
    );
    ast.dump(&interner)
}

#[test]
fn test_empty_program() {
    let (ast, interner, diags) = parse_src("");
    assert!(!diags.has_errors());
    assert!(ast.top_items.is_empty());
    assert_eq!(ast.dump(&interner), "");
}

#[test]
fn test_import_item() {
    let dump = parse_ok_dump(r#"import "std/io.kn";"#);
    assert_eq!(dump, "(import \"std/io.kn\")\n");
}

#[test]
fn test_extern_fn_simple_and_void_return() {
    let src = r#"
        extern "C" fn puts(s: *u8) -> i32;
        extern "C" fn exit(code: i32);
    "#;
    let dump = parse_ok_dump(src);
    assert_eq!(
        dump,
        "(extern \"C\" fn puts (s: *u8) -> i32)\n(extern \"C\" fn exit (code: i32))\n"
    );
}

#[test]
fn test_extern_fn_variadic() {
    let src = r#"
        extern "C" fn printf(fmt: *u8, ...) -> i32;
        extern "C" fn raw_varargs(...);
    "#;
    let (ast, interner, diags) = parse_src(src);
    assert!(!diags.has_errors(), "{:?}", diags.items());
    assert_eq!(ast.top_items.len(), 2);

    match &ast.item(ast.top_items[0]).kind {
        ItemKind::ExternFn { is_variadic, .. } => assert!(*is_variadic),
        other => panic!("expected ExternFn, got {other:?}"),
    }
    assert_eq!(
        ast.dump(&interner),
        "(extern \"C\" fn printf (fmt: *u8, ...) -> i32)\n(extern \"C\" fn raw_varargs (...))\n"
    );
}

#[test]
fn test_const_item_typed_and_inferred() {
    let src = r#"
        const MAX_ENTITIES: usize = 1024;
        const PI = 3.14;
    "#;
    let dump = parse_ok_dump(src);
    assert_eq!(dump, "(const MAX_ENTITIES: usize 1024)\n(const PI 3.14)\n");
}

#[test]
fn test_struct_regular_and_empty() {
    let src = r#"
        struct Empty {}
        struct Point {
            x: f32;
            y: f32;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(struct Empty
)
(struct Point
  (field x f32)
  (field y f32)
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_soa_struct_with_attributes() {
    let src = r#"
        @packed
        soa struct Particle {
            x: f32;
            y: f32;
            vx: f32;
            vy: f32;
        }
    "#;
    let (ast, interner, diags) = parse_src(src);
    assert!(!diags.has_errors(), "{:?}", diags.items());
    match &ast.item(ast.top_items[0]).kind {
        ItemKind::Struct {
            is_soa,
            attrs,
            fields,
            ..
        } => {
            assert!(*is_soa);
            assert_eq!(attrs.len, 1);
            assert_eq!(fields.len, 4);
        }
        other => panic!("expected Struct, got {other:?}"),
    }
    let expected = "\
(@packed soa struct Particle
  (field x f32)
  (field y f32)
  (field vx f32)
  (field vy f32)
)
";
    assert_eq!(ast.dump(&interner), expected);
}

#[test]
fn test_fn_with_multiple_attributes() {
    let src = r#"
        @no_alloc
        @max_mem(4KB)
        fn tick(dt: f32, count: usize) -> void {
            return;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(@no_alloc @max_mem(4096B) fn tick (dt: f32, count: usize) -> void
  (block
    (return)
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_all_primitive_types() {
    let src = r#"
        struct AllPrims {
            a: i8;
            b: i16;
            c: i32;
            d: i64;
            e: u8;
            f: u16;
            g: u32;
            h: u64;
            i: f32;
            j: f64;
            k: bool;
            l: void;
            m: usize;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(struct AllPrims
  (field a i8)
  (field b i16)
  (field c i32)
  (field d i64)
  (field e u8)
  (field f u16)
  (field g u32)
  (field h u64)
  (field i f32)
  (field j f64)
  (field k bool)
  (field l void)
  (field m usize)
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_compound_types_pointers_slices_arrays() {
    let src = r#"
        struct Hardware {
            reg: *volatile u32;
            buf: *u8;
            pp: **i32;
            slice: []f32;
            fixed: [16]u8;
            regs: [4]*volatile u32;
            named_ptr: *[]Point;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(struct Hardware
  (field reg *volatile u32)
  (field buf *u8)
  (field pp **i32)
  (field slice []f32)
  (field fixed [16]u8)
  (field regs [4]*volatile u32)
  (field named_ptr *[]Point)
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_local_var_and_const_decls() {
    let src = r#"
        fn main() {
            var x: i32 = 10;
            var y = 20;
            const Z: u64 = 30;
            const W = 40;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn main ()
  (block
    (var x: i32 10)
    (var y 20)
    (const Z: u64 30)
    (const W 40)
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_arena_stmt_and_arena_alloc_single_and_count() {
    let src = r#"
        fn simulate() {
            arena scratch(64KB) {
                var p = scratch.alloc(Particle);
                var buf = scratch.alloc(f32, 1024);
                var regs = scratch.alloc(*volatile u32, 8);
            }
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn simulate ()
  (block
    (arena scratch 65536B
      (block
        (var p (arena-alloc scratch Particle))
        (var buf (arena-alloc scratch f32 1024))
        (var regs (arena-alloc scratch *volatile u32 8))
      )
    )
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_field_named_alloc_without_parens_is_normal_field() {
    let src = r#"
        fn f() {
            var x = obj.alloc;
            var y = obj.alloc(u8);
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn f ()
  (block
    (var x (field obj alloc))
    (var y (arena-alloc obj u8))
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_if_else_if_else_chain() {
    let src = r#"
        fn classify(n: i32) -> i32 {
            if (n < 0) {
                return -1;
            } else if (n == 0) {
                return 0;
            } else {
                return 1;
            }
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn classify (n: i32) -> i32
  (block
    (if (< n 0)
      (block
        (return (unary- 1))
      )
      (if (== n 0)
        (block
          (return 0)
        )
        (block
          (return 1)
        )
      )
    )
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_while_break_continue_return() {
    let src = r#"
        fn loop_test(n: i32) -> i32 {
            var i: i32 = 0;
            while (i < n) {
                i++;
                if (i == 3) {
                    continue;
                }
                if (i == 7) {
                    break;
                }
            }
            return i;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn loop_test (n: i32) -> i32
  (block
    (var i: i32 0)
    (while (< i n)
      (block
        (expr (post++ i))
        (if (== i 3)
          (block
            (continue)
          )
        )
        (if (== i 7)
          (block
            (break)
          )
        )
      )
    )
    (return i)
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_for_loop_all_forms() {
    let src = r#"
        fn loops() {
            for (var i: i32 = 0; i < 10; i++) {
                work(i);
            }
            for (j = 0; j < 5; j += 1) {
                work(j);
            }
            for (; cond; ) {
                break;
            }
            for (;;) {
                break;
            }
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn loops ()
  (block
    (for
      (var i: i32 0)
      (cond (< i 10))
      (step (post++ i))
      (block
        (expr (call work i))
      )
    )
    (for
      (expr (= j 0))
      (cond (< j 5))
      (step (+= j 1))
      (block
        (expr (call work j))
      )
    )
    (for
      (cond cond)
      (block
        (break)
      )
    )
    (for
      (block
        (break)
      )
    )
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_precedence_arithmetic_and_bitwise_golden() {
    let src = r#"
        fn prec() {
            var a = 1 + 2 * 3 - 4 / 2 % 3;
            var b = x | y ^ z & w;
            var c = a == b && c != d || e;
            var d = a < b << 1 + 2;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn prec ()
  (block
    (var a (- (+ 1 (* 2 3)) (% (/ 4 2) 3)))
    (var b (| x (^ y (& z w))))
    (var c (|| (&& (== a b) (!= c d)) e))
    (var d (< a (<< b (+ 1 2))))
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_precedence_assignment_right_associative_golden() {
    let src = r#"
        fn assign_prec() {
            a = b = c || d && e;
            x += y -= z *= w /= 2;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn assign_prec ()
  (block
    (expr (= a (= b (|| c (&& d e)))))
    (expr (+= x (-= y (*= z (/= w 2)))))
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_precedence_unary_cast_and_postfix_golden() {
    let src = r#"
        fn cast_unary() {
            var a = -x as f64;
            var b = a + b as i64;
            var c = a as i32 as f64;
            var d = *arr[i]++;
            var e = &s.field;
            var f = !flag && ~mask != 0;
            var g = (0x4000_0000 as *volatile u32);
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn cast_unary ()
  (block
    (var a (as (unary- x) f64))
    (var b (+ a (as b i64)))
    (var c (as (as a i32) f64))
    (var d (unary* (post++ (index arr i))))
    (var e (unary& (field s field)))
    (var f (&& (unary! flag) (!= (unary~ mask) 0)))
    (var g (as 1073741824 *volatile u32))
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_postfix_chaining_calls_indexes_fields() {
    let src = r#"
        fn chain() {
            var v = a.b[0](1, 2).c[k]--;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn chain ()
  (block
    (var v (post-- (index (field (call (index (field a b) 0) 1 2) c) k)))
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_struct_init_empty_simple_and_nested_contiguous() {
    let src = r#"
        fn make() {
            var e = Empty {};
            var p = Vec2 { x: 1.0, y: 2.0, };
            var o = Outer {
                inner: Inner { a: 1, b: 2 },
                second: Inner { a: 3, b: 4 },
                tail: 5
            };
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn make ()
  (block
    (var e (struct-init Empty))
    (var p (struct-init Vec2 (x 1) (y 2)))
    (var o (struct-init Outer (inner (struct-init Inner (a 1) (b 2))) (second (struct-init Inner (a 3) (b 4))) (tail 5)))
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_nested_blocks_and_nested_calls_contiguous_ranges() {
    let src = r#"
        fn nested() {
            {
                a();
                {
                    b(1, 2);
                    c(3);
                }
                d();
            }
            var r = f(g(1, 2), h(3, i(4, 5), 6), 7);
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn nested ()
  (block
    (block
      (expr (call a))
      (block
        (expr (call b 1 2))
        (expr (call c 3))
      )
      (expr (call d))
    )
    (var r (call f (call g 1 2) (call h 3 (call i 4 5) 6) 7))
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_all_literals() {
    let src = r#"
        fn lits() {
            var dec = 1_000;
            var hex = 0xFF_00;
            var bin = 0b1010_0101;
            var flt = 0.5;
            var mem1 = 512B;
            var mem2 = 4KB;
            var mem3 = 2MB;
            var s = "hello\n";
            var c = 'a';
            var t = true;
            var f = false;
            var n = null;
        }
    "#;
    let dump = parse_ok_dump(src);
    let expected = "\
(fn lits ()
  (block
    (var dec 1000)
    (var hex 65280)
    (var bin 165)
    (var flt 0.5)
    (var mem1 512B)
    (var mem2 4096B)
    (var mem3 2097152B)
    (var s \"hello\\n\")
    (var c 'a')
    (var t true)
    (var f false)
    (var n null)
  )
)
";
    assert_eq!(dump, expected);
}

#[test]
fn test_struct_init_does_not_eat_unrelated_blocks() {
    let src = r#"
        fn f(flag: bool) {
            if (flag) {
                var x = 1;
            }
            while (flag) {
                break;
            }
        }
    "#;
    let dump = parse_ok_dump(src);
    assert!(dump.contains("(if flag"));
    assert!(dump.contains("(while flag"));

    // `Ident { var y = 2; }` must not parse as StructInit because `{` is not followed by `}` or `Ident :`.
    let bad = "fn g() { var x = Foo { var y = 2; }; }";
    let (_ast, _interner, diags) = parse_src(bad);
    assert!(diags.has_errors());
}

#[test]
fn test_error_recovery_missing_semicolons() {
    let src = r#"
        fn recover() {
            var a = 1
            var b = 2;
            return a + b
        }
    "#;
    let (ast, interner, diags) = parse_src(src);
    assert!(diags.has_code("E0202"), "{:?}", diags.items());
    let dump = ast.dump(&interner);
    assert!(dump.contains("(var a 1)"), "dump was:\n{dump}");
    assert!(dump.contains("(var b 2)"), "dump was:\n{dump}");
    assert!(dump.contains("(return (+ a b))"), "dump was:\n{dump}");
}

#[test]
fn test_error_recovery_garbage_between_valid_top_level_items() {
    let src = r#"
        fn first() -> i32 { return 1; }
        123 + + garbage ??? ;
        fn second() -> i32 { return 2; }
    "#;
    let (ast, interner, diags) = parse_src(src);
    assert!(diags.has_code("E0201"), "{:?}", diags.items());
    assert_eq!(ast.top_items.len(), 2);
    let dump = ast.dump(&interner);
    assert!(dump.contains("(fn first () -> i32"));
    assert!(dump.contains("(fn second () -> i32"));
}

#[test]
fn test_error_recovery_unclosed_block_before_next_fn() {
    let src = r#"
        fn broken() {
            var x = 1;
        fn healthy() -> i32 {
            return 42;
        }
    "#;
    let (ast, interner, diags) = parse_src(src);
    assert!(diags.has_code("E0202"), "{:?}", diags.items());
    assert_eq!(ast.top_items.len(), 2);
    let dump = ast.dump(&interner);
    assert!(dump.contains("(fn broken ()"));
    assert!(dump.contains("(fn healthy () -> i32"));
    assert!(dump.contains("(return 42)"));
}

#[test]
fn test_error_recovery_invalid_type_and_expr() {
    let src = r#"
        fn bad() {
            var a: + = 1;
            var b: [foo]u8 = 0;
            var c = ;
        }
    "#;
    let (ast, _interner, diags) = parse_src(src);
    assert!(diags.has_code("E0204"), "{:?}", diags.items());
    assert!(diags.has_code("E0203"), "{:?}", diags.items());
    assert_eq!(ast.top_items.len(), 1);
    assert!(ast
        .types
        .iter()
        .any(|t| matches!(t.kind, TypeNodeKind::Error)));
    assert!(ast.exprs.iter().any(|e| matches!(e.kind, ExprKind::Error)));
}

#[test]
fn test_error_recovery_invalid_literal_emits_e0205() {
    // Synthetic token stream bypasses lexer checks to trigger parser's E0205 path.
    let src = "const BIG = 999999999999999999999999999999999999;";
    let tokens = vec![
        Token::new(TokenKind::KwConst, Span::new(0, 5)),
        Token::new(TokenKind::Ident, Span::new(6, 3)),
        Token::new(TokenKind::Eq, Span::new(10, 1)),
        Token::new(TokenKind::IntLit, Span::new(12, 36)),
        Token::new(TokenKind::Semi, Span::new(48, 1)),
        Token::new(TokenKind::Eof, Span::new(49, 0)),
    ];
    let mut interner = Interner::new();
    let mut diags = DiagnosticBag::new();
    let ast = parser::parse(FileId(0), src, &tokens, &mut interner, &mut diags);

    assert!(diags.has_code("E0205"), "{:?}", diags.items());
    assert_eq!(ast.top_items.len(), 1);
    assert!(ast.exprs.iter().any(|e| matches!(e.kind, ExprKind::Error)));
}

#[test]
fn test_error_recovery_struct_field_comma_and_attributes_misplaced() {
    let src = r#"
        @no_alloc
        import "x.kn";
        struct S {
            a: i32,
            b: f32;
        }
    "#;
    let (ast, interner, diags) = parse_src(src);
    assert!(diags.has_code("E0201"), "{:?}", diags.items());
    assert!(diags.has_code("E0202"), "{:?}", diags.items());
    let dump = ast.dump(&interner);
    assert!(dump.contains("(import \"x.kn\")"), "dump:\n{dump}");
    assert!(dump.contains("(field a i32)"), "dump:\n{dump}");
    assert!(dump.contains("(field b f32)"), "dump:\n{dump}");
}

#[test]
fn test_zero_panics_on_truncated_prefixes_and_pathological_inputs() {
    let sample = r#"
        import "std.kn";
        extern "C" fn printf(fmt: *u8, ...) -> i32;
        @packed soa struct Particle { x: f32; y: f32; }
        @no_alloc @max_mem(4KB)
        fn main() -> i32 {
            arena scratch(64KB) {
                var p = scratch.alloc(Particle, 16);
                for (var i: i32 = 0; i < 16; i++) {
                    p[i] = Particle { x: i as f32, y: 0.0 };
                }
            }
            return 0;
        }
    "#;

    let mut lex_diags = DiagnosticBag::new();
    let all_tokens = lexer::lex(FileId(0), sample, &mut lex_diags);
    for len in 0..=all_tokens.len() {
        let slice = &all_tokens[..len];
        let mut interner = Interner::new();
        let mut diags = DiagnosticBag::new();
        let _ast = parser::parse(FileId(0), sample, slice, &mut interner, &mut diags);
    }

    let deep_parens = format!(
        "fn f() {{ var x = {}1{}; }}",
        "(".repeat(400),
        ")".repeat(400)
    );
    let (_ast, _interner, diags) = parse_src(&deep_parens);
    assert!(diags.has_errors());

    let deep_blocks = format!("fn f() {}{}", "{".repeat(400), "}".repeat(400));
    let (_ast, _interner, diags) = parse_src(&deep_blocks);
    assert!(diags.has_errors());

    let invalid_tokens = vec![Token::new(TokenKind::Invalid, Span::new(0, 1)); 32];
    let mut interner = Interner::new();
    let mut diags = DiagnosticBag::new();
    let ast = parser::parse(FileId(0), "?", &invalid_tokens, &mut interner, &mut diags);
    assert!(diags.has_errors());
    assert!(ast.top_items.is_empty());

    let (ast, _interner, diags) = parse_src("fn f() { ; ; }");
    assert!(diags.has_code("E0201"));
    assert!(ast.stmts.iter().any(|s| matches!(s.kind, StmtKind::Error)));
}
