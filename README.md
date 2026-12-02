# kinetc

Compiler for Kinet v0.1 written in Rust (`std` only, no external crates). Emits C99 with an embedded runtime (`kinet_rt.h`) and supports `--freestanding` builds without libc.

## Architecture

```text
source (.kn)
  -> source.rs      SourceMap with O(log N) byte-offset to line/column lookup
  -> interner.rs    Single-buffer string interner with open-addressed FNV-1a table
  -> lexer.rs       Zero-copy scanner over &[u8] producing compact Token spans
  -> parser.rs      Recursive descent + Pratt parser producing a flat u32-indexed AST
  -> sema.rs        Type checking, arena escape (E0401), @no_alloc (E0402), @max_mem (E0403), SoA
  -> codegen_c.rs   C99 emitter with embedded kinet_rt.h and #line directives
  -> driver.rs      CLI parser and C compiler invocation (clang / gcc / cc)
```

## Language Features (v0.1)

- **Scoped `arena` blocks**: Fixed-capacity linear allocator (`B`, `KB`, `MB`) with static escape analysis (`E0401`). Arenas `<= 64KB` (and all arenas in `--freestanding` mode) are stack-backed; larger arenas use a single heap allocation freed on block exit, `return`, `break`, or `continue`.
- **`soa struct`**: Slices of `soa struct` values lower to parallel field arrays (`KinetSoA_<Name>`) with 16-byte aligned allocations. `list[i].field` lowers to `list.field[i]`.
- **`@no_alloc`**: Transitive call-graph check forbidding direct or indirect allocation (`E0402`).
- **`@max_mem(size)`**: Static upper bound over parameters, locals, and arenas declared in a function (`E0403`).
- **Low-level & C interop**: `extern "C"` declarations (including variadics), `@packed` structs, `*volatile T` pointers, fixed-width primitives (`i8`..`i64`, `u8`..`u64`, `f32`, `f64`, `usize`, `bool`, `void`), and `--freestanding` object compilation (`-ffreestanding -c`).

## CLI Usage

```sh
kinetc build <file.kn> [-o <path>] [--release] [--freestanding] [--emit-c] [--timings] [--error-format=human|json]
kinetc run <file.kn> [--release] [--timings] [--error-format=human|json]
kinetc check <file.kn> [--timings] [--error-format=human|json]
kinetc --help | --version
```

### Flags

- `-o, --output <path>`: Output path for the executable, object file, or emitted `.c` file.
- `--release`: Passes `-O3` to the C compiler.
- `--freestanding`: Omits `<stdlib.h>`/`<string.h>` and compiles with `-ffreestanding -c`.
- `--emit-c`: Writes generated C99 without invoking a C compiler.
- `--timings`: Prints per-phase timings (`lex`, `parse`, `sema`, `codegen`, `total_frontend`, `cc`) to `stderr`.
- `--error-format=human|json`: Selects terminal diagnostics or a JSON array.

### Environment Variables

- `KINET_CC`: Overrides C compiler detection (default order: `clang`, `gcc`, `cc`).
- `NO_COLOR`: Disables ANSI colors in terminal diagnostics.

## Building and Testing

Requires Rust (Edition 2021) and a C99 compiler (`clang`, `gcc`, or `cc`) for `build` and `run`.

```sh
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## Examples

- `examples/hello.kn` — Minimal C FFI (`printf`).
- `examples/game_soa_arena.kn` — 100,000-entity loop using `soa struct`, `arena(2MB)`, and `@no_alloc`.
- `examples/blink_baremetal.kn` — Bare-metal MMIO GPIO using `@packed`, `*volatile u32`, `@max_mem`, and `--freestanding`.
- `examples/syntax_showcase.kn` — Overview of v0.1 syntax and type constructs.
