//! End-to-end integration tests and 50k-line benchmark.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use kinetc::codegen_c::CodegenOptions;
use kinetc::driver::{compile_source_to_c, detect_c_compiler};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(prefix: &str, ext: &str) -> Self {
        let pid = std::process::id();
        let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("kinetc_qa_{prefix}_{pid}_{nanos}_{seq}.{ext}"));
        Self { path }
    }

    fn with_content(prefix: &str, ext: &str, content: &str) -> Self {
        let tf = Self::new(prefix, ext);
        std::fs::write(&tf.path, content)
            .unwrap_or_else(|e| panic!("failed to write temp file `{}`: {e}", tf.path.display()));
        tf
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn kinetc_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kinetc")
}

fn workspace_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn require_cc() -> String {
    detect_c_compiler().expect("a C99 compiler (clang, gcc, or cc) must be available for E2E tests")
}

/// Compiles `.kn` to C99 (`-std=c99 -Wall -Wextra -Werror`), runs the binary, and returns `(exit_code, stdout, stderr, c_code)`.
fn compile_strict_c99_and_run(name: &str, src: &str) -> (i32, String, String, String) {
    let opts = CodegenOptions {
        freestanding: false,
        emit_line_directives: true,
    };
    let res = compile_source_to_c(name, src, opts);
    assert!(
        !res.diags.has_errors(),
        "kinetc frontend errors for `{name}`:\n{}",
        res.diags.render_human(&res.sources, false)
    );
    let c_code = res
        .c_code
        .expect("compile_source_to_c must return C code when there are no errors");

    let cc = require_cc();
    let temp_c = TempFile::with_content(name, "c", &c_code);
    let exe_ext = if cfg!(windows) { "exe" } else { "out" };
    let temp_exe = TempFile::new(name, exe_ext);

    let cc_out = Command::new(&cc)
        .arg("-std=c99")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg(temp_c.path())
        .arg("-o")
        .arg(temp_exe.path())
        .output()
        .unwrap_or_else(|e| panic!("failed to invoke C compiler `{cc}`: {e}"));

    assert!(
        cc_out.status.success(),
        "C compiler `{cc}` failed with -std=c99 -Wall -Wextra -Werror for `{name}`:\nstdout:\n{}\nstderr:\n{}\n--- generated C ---\n{}",
        String::from_utf8_lossy(&cc_out.stdout),
        String::from_utf8_lossy(&cc_out.stderr),
        c_code
    );

    let run_out = Command::new(temp_exe.path())
        .output()
        .unwrap_or_else(|e| panic!("failed to execute `{}`: {e}", temp_exe.path().display()));

    let code = run_out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&run_out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run_out.stderr).into_owned();
    (code, stdout, stderr, c_code)
}

#[derive(Debug, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Array(Vec<JsonVal>),
    Object(BTreeMap<String, JsonVal>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(input: &'a str) -> Result<JsonVal, String> {
        let mut p = Self {
            bytes: input.as_bytes(),
            pos: 0,
        };
        p.skip_ws();
        let val = p.parse_value()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(format!("trailing JSON bytes at offset {}", p.pos));
        }
        Ok(val)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_literal(b"null", JsonVal::Null),
            Some(b't') => self.parse_literal(b"true", JsonVal::Bool(true)),
            Some(b'f') => self.parse_literal(b"false", JsonVal::Bool(false)),
            Some(b'"') => self.parse_string().map(JsonVal::Str),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            other => Err(format!(
                "unexpected JSON byte {:?} at offset {}",
                other.map(|b| b as char),
                self.pos
            )),
        }
    }

    fn parse_literal(&mut self, expected: &[u8], val: JsonVal) -> Result<JsonVal, String> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(val)
        } else {
            Err(format!("invalid JSON literal at offset {}", self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at offset {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    match self.peek() {
                        Some(b'"') => {
                            self.pos += 1;
                            out.push('"');
                        }
                        Some(b'\\') => {
                            self.pos += 1;
                            out.push('\\');
                        }
                        Some(b'/') => {
                            self.pos += 1;
                            out.push('/');
                        }
                        Some(b'b') => {
                            self.pos += 1;
                            out.push('\u{0008}');
                        }
                        Some(b'f') => {
                            self.pos += 1;
                            out.push('\u{000C}');
                        }
                        Some(b'n') => {
                            self.pos += 1;
                            out.push('\n');
                        }
                        Some(b'r') => {
                            self.pos += 1;
                            out.push('\r');
                        }
                        Some(b't') => {
                            self.pos += 1;
                            out.push('\t');
                        }
                        Some(b'u') => {
                            self.pos += 1;
                            let hex_bytes = self
                                .bytes
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| "truncated \\uXXXX escape".to_string())?;
                            let hex_str = std::str::from_utf8(hex_bytes)
                                .map_err(|_| "invalid UTF-8 in \\uXXXX".to_string())?;
                            let code = u32::from_str_radix(hex_str, 16)
                                .map_err(|_| format!("invalid hex escape \\u{hex_str}"))?;
                            self.pos += 4;
                            let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
                            out.push(ch);
                        }
                        _ => return Err(format!("invalid JSON escape at offset {}", self.pos)),
                    }
                }
                0x00..=0x1F => {
                    return Err(format!(
                        "unescaped control character 0x{b:02X} in JSON string at offset {}",
                        self.pos
                    ));
                }
                _ => {
                    let rest = std::str::from_utf8(&self.bytes[self.pos..])
                        .map_err(|_| "invalid UTF-8 in JSON string".to_string())?;
                    let ch = rest
                        .chars()
                        .next()
                        .ok_or_else(|| "unexpected EOF".to_string())?;
                    self.pos += ch.len_utf8();
                    out.push(ch);
                }
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 number".to_string())?;
        let n: f64 = raw
            .parse()
            .map_err(|_| format!("invalid JSON number `{raw}`"))?;
        Ok(JsonVal::Number(n))
    }

    fn parse_array(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' at offset {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at offset {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Object(map));
                }
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }
}

#[test]
fn e2e_01_hello_example_via_cli_run() {
    let hello = workspace_path("examples/hello.kn");
    let out = Command::new(kinetc_bin())
        .arg("run")
        .arg(&hello)
        .output()
        .expect("failed to invoke kinetc run");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "kinetc run failed:\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("Hello from Kinet!"),
        "expected stdout to contain 'Hello from Kinet!', got: {stdout:?}"
    );
}

#[test]
fn e2e_02_game_soa_arena_build_release_and_execute() {
    let example = workspace_path("examples/game_soa_arena.kn");
    let exe_ext = if cfg!(windows) { "exe" } else { "out" };
    let out_exe = TempFile::new("game_soa_release", exe_ext);

    let build = Command::new(kinetc_bin())
        .arg("build")
        .arg("--release")
        .arg(&example)
        .arg("-o")
        .arg(out_exe.path())
        .output()
        .expect("failed to invoke kinetc build --release");

    assert_eq!(
        build.status.code(),
        Some(0),
        "kinetc build --release failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let run = Command::new(out_exe.path())
        .output()
        .expect("failed to run built game_soa_arena binary");

    let stdout = String::from_utf8_lossy(&run.stdout);
    assert_eq!(
        run.status.code(),
        Some(0),
        "game_soa_arena binary exited non-zero: {:?}\nstdout: {stdout}",
        run.status.code()
    );
    assert!(
        stdout.contains("Inimigos=100000"),
        "expected 100,000 enemies in stdout, got: {stdout:?}"
    );
    assert!(
        stdout.contains("first=(0.160, 1.040, 99)"),
        "expected first enemy state in stdout, got: {stdout:?}"
    );
    assert!(
        stdout.contains("total_vida_k=9900"),
        "expected total_vida_k=9900 in stdout, got: {stdout:?}"
    );
}

#[test]
fn e2e_03_blink_baremetal_freestanding_emit_c_and_gcc_werror() {
    let example = workspace_path("examples/blink_baremetal.kn");
    let out_c = TempFile::new("blink_baremetal", "c");

    let build = Command::new(kinetc_bin())
        .arg("build")
        .arg("--freestanding")
        .arg("--emit-c")
        .arg(&example)
        .arg("-o")
        .arg(out_c.path())
        .output()
        .expect("failed to invoke kinetc build --freestanding --emit-c");

    assert_eq!(
        build.status.code(),
        Some(0),
        "kinetc build --freestanding --emit-c failed:\nstderr: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let c_code = std::fs::read_to_string(out_c.path())
        .expect("emitted C file must exist and be readable UTF-8");

    assert!(
        !c_code.contains("#include <stdlib.h>"),
        "freestanding C output must not include <stdlib.h>"
    );
    assert!(
        !c_code.contains("#include <stdio.h>"),
        "freestanding C output must not include <stdio.h>"
    );
    assert!(
        !c_code.contains("malloc"),
        "freestanding C output must not contain `malloc`"
    );
    assert!(
        !c_code.contains("free"),
        "freestanding C output must not contain `free`"
    );
    assert!(
        c_code.contains("volatile"),
        "blink_baremetal C output must contain `volatile`"
    );
    assert!(
        c_code.contains("packed"),
        "blink_baremetal C output must contain `packed`"
    );
    assert!(
        c_code.contains("#line "),
        "blink_baremetal C output must contain `#line` directives"
    );

    let cc = require_cc();
    let out_o = TempFile::new("blink_baremetal", "o");
    let cc_out = Command::new(&cc)
        .arg("-std=c99")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Werror")
        .arg("-ffreestanding")
        .arg("-c")
        .arg(out_c.path())
        .arg("-o")
        .arg(out_o.path())
        .output()
        .unwrap_or_else(|e| panic!("failed to invoke `{cc}`: {e}"));

    assert!(
        cc_out.status.success(),
        "freestanding C compile failed with `{cc} -std=c99 -Wall -Wextra -Werror -ffreestanding -c`:\nstderr:\n{}",
        String::from_utf8_lossy(&cc_out.stderr)
    );
}

#[test]
fn e2e_04_check_json_diagnostics_negative_cases() {
    let cases: [(&str, &str, &str); 4] = [
        (
            "e0401_escape",
            "E0401",
            r#"
fn leak() -> *i32 {
    arena tmp(1KB) {
        var p = tmp.alloc(i32);
        return p;
    }
}
fn main() -> i32 { return 0; }
"#,
        ),
        (
            "e0402_no_alloc",
            "E0402",
            r#"
fn helper_alloc() -> i32 {
    arena scratch(512B) {
        var p = scratch.alloc(i32);
        *p = 7;
        return *p;
    }
}
@no_alloc
fn hot_path() -> i32 {
    return helper_alloc();
}
fn main() -> i32 { return hot_path(); }
"#,
        ),
        (
            "e0403_max_mem",
            "E0403",
            r#"
@max_mem(1KB)
fn over_budget() -> i32 {
    arena big(4KB) {
        var p = big.alloc(i32);
        *p = 1;
        return *p;
    }
}
fn main() -> i32 { return over_budget(); }
"#,
        ),
        (
            "syntax_error",
            "E02",
            r#"
fn broken( -> i32 {
    var x = ;
    return "unterminated_quote_test
}
"#,
        ),
    ];

    for (label, expected_code_prefix, src) in cases {
        let tf = TempFile::with_content(label, "kn", src);
        let out = Command::new(kinetc_bin())
            .arg("check")
            .arg("--error-format=json")
            .arg(tf.path())
            .output()
            .expect("failed to invoke kinetc check --error-format=json");

        assert_ne!(
            out.status.code(),
            Some(0),
            "negative case `{label}` must exit non-zero"
        );

        let stderr = String::from_utf8_lossy(&out.stderr);
        let parsed = JsonParser::parse(stderr.trim()).unwrap_or_else(|e| {
            panic!("invalid JSON output for `{label}`: {e}\nraw stderr:\n{stderr}")
        });

        let JsonVal::Array(items) = parsed else {
            panic!("expected top-level JSON array for `{label}`, got: {parsed:?}");
        };
        assert!(
            !items.is_empty(),
            "expected at least one diagnostic in JSON array for `{label}`"
        );

        let mut matched_code = false;
        for item in &items {
            let JsonVal::Object(map) = item else {
                panic!("expected JSON object element for `{label}`, got: {item:?}");
            };
            for required_key in ["code", "severity", "file", "line", "col", "message", "hint"] {
                assert!(
                    map.contains_key(required_key),
                    "diagnostic object for `{label}` missing key `{required_key}`: {map:?}"
                );
            }
            if let Some(JsonVal::Str(code)) = map.get("code") {
                if code.starts_with(expected_code_prefix) {
                    matched_code = true;
                }
            }
        }
        assert!(
            matched_code,
            "expected diagnostic code starting with `{expected_code_prefix}` for `{label}`, got JSON:\n{stderr}"
        );
    }
}

#[test]
fn e2e_05_check_timings_output() {
    let example = workspace_path("examples/game_soa_arena.kn");
    let out = Command::new(kinetc_bin())
        .arg("check")
        .arg("--timings")
        .arg(&example)
        .output()
        .expect("failed to invoke kinetc check --timings");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "kinetc check --timings failed:\nstderr: {stderr}"
    );
    for needle in ["lex:", "parse:", "sema:", "total_frontend:"] {
        assert!(
            stderr.contains(needle),
            "expected `--timings` stderr to contain `{needle}`, got:\n{stderr}"
        );
    }
}

#[test]
fn e2e_06_mutual_recursion_fib_fact_bitwise_shifts_casts() {
    let src = r#"
extern "C" fn printf(fmt: *u8, ...) -> i32;

fn is_even(n: i32) -> bool {
    if (n == 0) {
        return true;
    }
    return is_odd(n - 1);
}

fn is_odd(n: i32) -> bool {
    if (n == 0) {
        return false;
    }
    return is_even(n - 1);
}

fn fib(n: i32) -> i32 {
    if (n <= 1) {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

fn fact(n: i64) -> i64 {
    if (n <= 1) {
        return 1;
    }
    return n * fact(n - 1);
}

fn main() -> i32 {
    var f10: i32 = fib(10);
    var fac6: i64 = fact(6);
    var ev: i32 = is_even(12) as i32;
    var od: i32 = is_odd(13) as i32;
    var ev_false: i32 = is_even(7) as i32;

    var a: u32 = 0x0F0F_00AA;
    var b: u32 = 0x00FF_0F55;
    var band: u32 = a & b;
    var bor: u32 = a | b;
    var bxor: u32 = a ^ b;
    var bnot: u32 = (~(0xFFFF_FF00 as u32)) & (0xFF as u32);
    var shl_v: u32 = (1 as u32) << (5 as u32);
    var shr_v: u32 = (128 as u32) >> (2 as u32);

    var pi_approx: f64 = 3.75;
    var trunc: i32 = pi_approx as i32;
    var b_from_int: bool = (trunc as bool);
    var byte_val: u8 = (0x12AB as u32) as u8;

    printf(
        "fib=%d fact=%lld even=%d odd=%d evf=%d band=%u bor=%u bxor=%u bnot=%u shl=%u shr=%u trunc=%d b=%d u8=%u\n",
        f10,
        fac6,
        ev,
        od,
        ev_false,
        band,
        bor,
        bxor,
        bnot,
        shl_v,
        shr_v,
        trunc,
        b_from_int as i32,
        byte_val as u32
    );
    return 0;
}
"#;

    let (code, stdout, _, _) = compile_strict_c99_and_run("mutual_rec_bitwise", src);
    assert_eq!(code, 0);
    assert_eq!(
        stdout.trim(),
        "fib=55 fact=720 even=1 odd=1 evf=0 band=983040 bor=268374015 bxor=267390975 bnot=255 shl=32 shr=32 trunc=3 b=1 u8=171"
    );
}

#[test]
fn e2e_07_regular_slices_single_object_alloc_ptr_field_null() {
    let src = r#"
extern "C" fn printf(fmt: *u8, ...) -> i32;

struct Node {
    x: i32;
    y: i32;
    next: *Node;
}

@no_alloc
fn sum_slice(nums: []i32) -> i32 {
    var acc: i32 = 0;
    for (var i: usize = 0; i < nums.len; i++) {
        acc += nums[i];
    }
    return acc;
}

fn main() -> i32 {
    var total: i32 = 0;
    var null_ok: i32 = 0;
    var non_null_ok: i32 = 0;
    var chain_sum: i32 = 0;

    arena pool(4KB) {
        var nums = pool.alloc(i32, 10);
        for (var i: usize = 0; i < nums.len; i++) {
            nums[i] = ((i as i32) + 1) * 3;
        }
        total = sum_slice(nums);

        var n1 = pool.alloc(Node);
        var n2 = pool.alloc(Node);
        var empty: *Node = null;
        if (empty == null) {
            null_ok = 1;
        }
        if (n1 != null && n2 != null) {
            non_null_ok = 1;
            n1.x = 10;
            n1.y = 20;
            n1.next = n2;
            n2.x = 30;
            n2.y = 40;
            n2.next = null;

            var cur: *Node = n1;
            while (cur != null) {
                chain_sum += cur.x + cur.y;
                cur = cur.next;
            }
        }
    }

    printf("total=%d null_ok=%d non_null=%d chain=%d\n", total, null_ok, non_null_ok, chain_sum);
    return 0;
}
"#;

    let (code, stdout, _, _) = compile_strict_c99_and_run("slices_ptr_null", src);
    assert_eq!(code, 0);
    assert_eq!(stdout.trim(), "total=165 null_ok=1 non_null=1 chain=100");
}

#[test]
fn e2e_08_nested_structs_struct_init_arrays_loops_compound_ops_escapes() {
    let src = r#"
extern "C" fn printf(fmt: *u8, ...) -> i32;

struct Vec2 {
    x: i32;
    y: i32;
}

struct Box2D {
    origin: Vec2;
    size: Vec2;
}

struct ArrayHolder {
    data: [4]i32;
}

fn make_box(ox: i32, oy: i32, w: i32, h: i32) -> Box2D {
    return Box2D {
        origin: Vec2 { x: ox, y: oy },
        size: Vec2 { x: w, y: h }
    };
}

fn box_area(b: Box2D) -> i32 {
    return b.size.x * b.size.y;
}

fn main() -> i32 {
    var b: Box2D = make_box(2, 3, 4, 5);
    b.origin = Vec2 { x: 10, y: 20 };
    var area_inline: i32 = box_area(Box2D {
        origin: Vec2 { x: 0, y: 0 },
        size: Vec2 { x: 6, y: 7 }
    });

    // All for-loop forms + while + if/else if/else + ++/-- + compound assignments
    var s1: i32 = 0;
    for (var i: i32 = 0; i < 5; i++) {
        s1 += i;
    }

    var j: i32 = 0;
    var s2: i32 = 0;
    for (; j < 4; ) {
        s2 += j * 2;
        j++;
    }

    var k: i32 = 0;
    var s3: i32 = 0;
    for (k = 0; k < 10; k += 2) {
        if (k == 0) {
            s3 += 1;
        } else if (k == 4) {
            s3 += 10;
        } else {
            s3 += k;
        }
    }

    var wv: i32 = 5;
    while (wv > 0) {
        wv--;
    }

    var acc: i32 = 10;
    acc += 5;
    acc -= 3;
    acc *= 4;
    acc /= 6;

    // Pointer deref & addr-of + unary ops + negative const/var
    const NEG_CONST: i32 = -12;
    var neg_var: i32 = -5;
    var p_neg: *i32 = &neg_var;
    *p_neg = *p_neg + NEG_CONST;
    var flag: bool = !false;
    var inv: i32 = (~0) + 1; // -1 + 1 == 0

    // Fixed array [4]i32 inside struct
    var arr_sum: i32 = 0;
    arena mem(1KB) {
        var holder = mem.alloc(ArrayHolder);
        holder.data[0] = 3;
        holder.data[1] = 6;
        holder.data[2] = 9;
        holder.data[3] = 12;
        for (var idx: usize = 0; idx < 4; idx++) {
            arr_sum += holder.data[idx];
        }
    }

    printf(
        "box=%d,%d,%d area=%d loops=%d,%d,%d,%d acc=%d neg=%d flag=%d inv=%d arr=%d esc=\"q\"\\t\t\n",
        b.origin.x,
        b.origin.y,
        box_area(b),
        area_inline,
        s1,
        s2,
        s3,
        wv,
        acc,
        neg_var,
        flag as i32,
        inv,
        arr_sum
    );
    return 0;
}
"#;

    let (code, stdout, _, _) = compile_strict_c99_and_run("nested_structs_loops", src);
    assert_eq!(code, 0);
    assert_eq!(
        stdout.replace("\r\n", "\n"),
        "box=10,20,20 area=42 loops=10,12,27,0 acc=8 neg=-17 flag=1 inv=0 arr=30 esc=\"q\"\\t\t\n"
    );
}

#[test]
fn e2e_09_arena_return_break_continue_stack_and_heap() {
    let src = r#"
extern "C" fn printf(fmt: *u8, ...) -> i32;

fn early_return_stack(v: i32) -> i32 {
    arena small(4KB) {
        var p = small.alloc(i32);
        *p = v * 2;
        if (*p > 10) {
            return *p + 1;
        }
        return *p;
    }
}

fn early_return_heap(v: i32) -> i32 {
    arena large(128KB) {
        var buf = large.alloc(i32, 1024);
        buf[0] = v;
        buf[1023] = v + 5;
        return buf[0] + buf[1023];
    }
}

fn loop_break_continue_arenas() -> i32 {
    var sum: i32 = 0;
    for (var i: i32 = 0; i < 10; i++) {
        arena iter_stack(2KB) {
            var p = iter_stack.alloc(i32);
            *p = i;
            if (i == 2) {
                continue;
            }
            arena iter_heap(128KB) {
                var q = iter_heap.alloc(i32, 16);
                q[0] = *p * 10;
                if (i == 5) {
                    break;
                }
                sum += q[0];
            }
        }
    }
    return sum;
}

fn sequential_same_name_arenas() -> i32 {
    var res: i32 = 0;
    arena tmp(2KB) {
        var a = tmp.alloc(i32);
        *a = 11;
        res += *a;
    }
    arena tmp(128KB) {
        var b = tmp.alloc(i32, 4);
        b[3] = 29;
        res += b[3];
    }
    return res;
}

fn main() -> i32 {
    var r1: i32 = early_return_stack(8);
    var r2: i32 = early_return_stack(3);
    var r3: i32 = early_return_heap(100);
    var r4: i32 = loop_break_continue_arenas();
    var r5: i32 = sequential_same_name_arenas();
    printf("r1=%d r2=%d r3=%d r4=%d r5=%d\n", r1, r2, r3, r4, r5);
    return 0;
}
"#;

    let (code, stdout, _, _) = compile_strict_c99_and_run("arena_control_flow", src);
    assert_eq!(code, 0);
    // loop: i=0 -> 0, i=1 -> 10, i=2 -> continue, i=3 -> 30, i=4 -> 40, i=5 -> break => sum = 80
    assert_eq!(stdout.trim(), "r1=17 r2=6 r3=205 r4=80 r5=40");
}

#[test]
fn e2e_10_soa_multi_field_no_alloc_and_computed_exit_code() {
    let src = r#"
soa struct Particle {
    x: f32;
    y: f32;
    vx: f32;
    vy: f32;
    tag: i32;
}

@no_alloc
fn step_particles(ps: []Particle, dt: f32) -> i32 {
    var checksum: i32 = 0;
    for (var i: usize = 0; i < ps.len; i++) {
        ps[i].x += ps[i].vx * dt;
        ps[i].y += ps[i].vy * dt;
        ps[i].tag += 1;
        checksum += ps[i].tag + (ps[i].x as i32) + (ps[i].y as i32);
    }
    return checksum;
}

fn main() -> i32 {
    var exit_val: i32 = 0;
    arena sim(16KB) {
        var ps = sim.alloc(Particle, 4);
        for (var i: usize = 0; i < ps.len; i++) {
            ps[i].x = (i as f32) * 2.0;
            ps[i].y = 1.0;
            ps[i].vx = 1.0;
            ps[i].vy = 2.0;
            ps[i].tag = i as i32;
        }
        // Whole-element read and write on SoA slice
        var copy0: Particle = ps[0];
        ps[3] = copy0;
        // After copy0 -> ps[3]:
        // i=0: x=0->1, y=1->3, tag=0->1 => 5
        // i=1: x=2->3, y=1->3, tag=1->2 => 8
        // i=2: x=4->5, y=1->3, tag=2->3 => 11
        // i=3: x=0->1, y=1->3, tag=0->1 => 5
        // total = 29; add 13 => 42
        exit_val = step_particles(ps, 1.0) + 13;
    }
    return exit_val;
}
"#;

    let (code, _, _, _) = compile_strict_c99_and_run("soa_multi_field_exit", src);
    assert_eq!(code, 42);
}

#[test]
fn e2e_11_edge_global_const_referencing_global_const() {
    let src = r#"
const BASE: usize = 512B;
const TOTAL: usize = BASE * 2;
const NEG: i32 = -15;
const DERIVED: i32 = NEG + 57;

@max_mem(2KB)
fn main() -> i32 {
    arena scratch(TOTAL) {
        var p = scratch.alloc(i32);
        *p = DERIVED;
        return *p;
    }
}
"#;

    let (code, _, _, c_code) = compile_strict_c99_and_run("edge_global_const_ref", src);
    assert_eq!(code, 42);
    // Strict C99 requires compile-time constant initializers for `static const`.
    assert!(
        c_code.contains("const size_t TOTAL = (size_t)1024u;"),
        "expected folded literal for TOTAL in generated C:\n{c_code}"
    );
    assert!(
        c_code.contains("const int32_t DERIVED = 42;"),
        "expected folded literal for DERIVED in generated C:\n{c_code}"
    );
}

#[test]
fn e2e_12_edge_fixed_array_len_property() {
    let src = r#"
struct FixedBuf {
    items: [4]i32;
}

fn main() -> i32 {
    arena a(1KB) {
        var b = a.alloc(FixedBuf);
        b.items[0] = 10;
        b.items[1] = 20;
        b.items[2] = 5;
        b.items[3] = 7;
        var sum: i32 = 0;
        for (var i: usize = 0; i < b.items.len; i++) {
            sum += b.items[i];
        }
        return sum;
    }
}
"#;

    let (code, _, _, _) = compile_strict_c99_and_run("edge_fixed_array_len", src);
    assert_eq!(code, 42);
}

#[test]
fn e2e_13_edge_nested_arenas_same_name_no_leak_or_double_destroy() {
    let src = r#"
fn nested_same_name() -> i32 {
    arena scratch(128KB) {
        var p1 = scratch.alloc(i32);
        *p1 = 20;
        arena scratch(128KB) {
            var p2 = scratch.alloc(i32);
            *p2 = 22;
            return *p1 + *p2;
        }
    }
}

fn main() -> i32 {
    return nested_same_name();
}
"#;

    let (code, _, _, c_code) = compile_strict_c99_and_run("edge_nested_same_arena", src);
    assert_eq!(code, 42);

    // Nested shadowed arenas must each destroy their own C variable on return.
    let destroy_lines: Vec<&str> = c_code
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("kinet_arena_destroy(&"))
        .collect();
    assert!(
        destroy_lines.len() >= 2,
        "expected at least 2 arena destroy calls in generated C:\n{c_code}"
    );
    assert_ne!(
        destroy_lines[0], destroy_lines[1],
        "BUG: nested arenas with the same Kinet name emit identical `kinet_arena_destroy` calls ({:?}), double-destroying the inner arena and leaking the outer heap arena!\n--- generated C ---\n{c_code}",
        destroy_lines
    );
}

#[test]
fn e2e_14_edge_soa_struct_with_fixed_array_field() {
    let src = r#"
soa struct Mesh {
    pos: [3]i32;
    id: i32;
}

fn main() -> i32 {
    arena a(4KB) {
        var ms = a.alloc(Mesh, 2);
        ms[0].pos[0] = 10;
        ms[0].pos[1] = 12;
        ms[0].pos[2] = 15;
        ms[0].id = 5;
        var copy: Mesh = ms[0];
        ms[1] = copy;
        return ms[1].pos[0] + ms[1].pos[1] + ms[1].pos[2] + ms[1].id;
    }
}
"#;

    let (code, _, _, _) = compile_strict_c99_and_run("edge_soa_fixed_array", src);
    assert_eq!(code, 42);
}

#[test]
fn e2e_15_edge_local_fixed_array_copy_from_struct() {
    let src = r#"
struct Vec4i {
    v: [4]i32;
}

fn main() -> i32 {
    arena a(1KB) {
        var s = a.alloc(Vec4i);
        s.v[0] = 1;
        s.v[1] = 2;
        s.v[2] = 3;
        s.v[3] = 36;
        var local_arr: [4]i32 = s.v;
        return local_arr[0] + local_arr[1] + local_arr[2] + local_arr[3];
    }
}
"#;

    let (code, _, _, _) = compile_strict_c99_and_run("edge_local_array_copy", src);
    assert_eq!(code, 42);
}

#[test]
fn e2e_17_regression_fixed_array_assignment_and_nested_arrays() {
    let src = r#"
struct Mat2x3 {
    m: [2][3]i32;
}

fn main() -> i32 {
    arena a(2KB) {
        var holder = a.alloc(Mat2x3);
        holder.m[0][0] = 1;
        holder.m[0][1] = 2;
        holder.m[0][2] = 3;
        holder.m[1][0] = 4;
        holder.m[1][1] = 12;
        holder.m[1][2] = 20;

        var copy1: [2][3]i32 = holder.m;
        var copy2: [2][3]i32 = copy1;
        // Modify copy1, then overwrite copy1 with copy2 via array assignment `arr1 = arr2;`
        copy1[0][0] = 999;
        copy1 = copy2;

        // Also assign back into struct field
        holder.m = copy1;

        var sum: i32 = 0;
        for (var r: usize = 0; r < holder.m.len; r++) {
            for (var c: usize = 0; c < holder.m[r].len; c++) {
                sum += holder.m[r][c];
            }
        }
        return sum;
    }
}
"#;

    let (code, _, _, _) = compile_strict_c99_and_run("regression_array_assign_nested", src);
    assert_eq!(code, 42);
}

#[test]
fn e2e_16_benchmark_50k_lines_speed() {
    let mut src = String::with_capacity(2_500_000);
    src.push_str("soa struct BenchEntity {\n    x: f32;\n    y: f32;\n    hp: i32;\n}\n\n");

    // Each generated function is 10 lines; 5,000 functions = 50,000+ lines.
    let fn_count = 5_000usize;
    for i in 0..fn_count {
        src.push_str(&format!(
            "@no_alloc\n\
             fn bench_fn_{i}(a: i32, b: i32) -> i32 {{\n\
             \x20   var x: i32 = a + b + {i};\n\
             \x20   var y: i32 = (x * 3) - (a ^ b);\n\
             \x20   if (y > 100) {{\n\
             \x20       y -= 17;\n\
             \x20   }} else {{\n\
             \x20       y += 13;\n\
             \x20   }}\n\
             \x20   return y;\n\
             }}\n"
        ));
    }
    src.push_str(
        "fn main() -> i32 {\n\
         \x20   arena pool(4KB) {\n\
         \x20       var e = pool.alloc(BenchEntity, 8);\n\
         \x20       e[0].hp = bench_fn_0(1, 2) + bench_fn_4999(3, 4);\n\
         \x20       return e[0].hp;\n\
         \x20   }\n\
         }\n",
    );

    let line_count = src.lines().count();
    assert!(
        line_count >= 50_000,
        "benchmark input must be >= 50,000 lines, got {line_count}"
    );

    let t0 = Instant::now();
    let res = compile_source_to_c(
        "bench_50k.kn",
        &src,
        CodegenOptions {
            freestanding: false,
            emit_line_directives: true,
        },
    );
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;

    assert!(
        !res.diags.has_errors(),
        "50k-line benchmark program produced errors:\n{}",
        res.diags.render_human(&res.sources, false)
    );
    let c_code = res.c_code.expect("50k-line benchmark must emit C code");
    assert!(c_code.len() > 500_000);

    let lines_per_sec = (line_count as f64) / (wall_ms / 1000.0).max(1e-6);
    eprintln!(
        "[bench 50k] lines={line_count} bytes={} | {} | wall={wall_ms:.2}ms ({lines_per_sec:.0} lines/s)",
        src.len(),
        res.timings.format_line(true, false)
    );
}
