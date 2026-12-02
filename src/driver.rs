//! Compiler driver orchestrating: read -> lex -> parse -> sema -> codegen -> C compiler.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::bench::PhaseTimings;
use crate::codegen_c::{self, CodegenOptions};
use crate::diagnostics::{DiagnosticBag, ErrorFormat};
use crate::interner::Interner;
use crate::lexer;
use crate::parser;
use crate::sema;
use crate::source::SourceMap;

const VERSION: &str = env!("CARGO_PKG_VERSION");
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct BuildOptions {
    pub input: PathBuf,
    pub output: Option<PathBuf>,
    pub release: bool,
    pub freestanding: bool,
    pub emit_c: bool,
    pub timings: bool,
    pub error_format: ErrorFormat,
}

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub input: PathBuf,
    pub release: bool,
    pub timings: bool,
    pub error_format: ErrorFormat,
}

#[derive(Clone, Debug)]
pub struct CheckOptions {
    pub input: PathBuf,
    pub timings: bool,
    pub error_format: ErrorFormat,
}

#[derive(Clone, Debug)]
pub enum Command {
    Build(BuildOptions),
    Run(RunOptions),
    Check(CheckOptions),
}

pub struct FrontendResult {
    pub sources: SourceMap,
    pub diags: DiagnosticBag,
    pub timings: PhaseTimings,
    pub c_code: Option<String>,
}

enum CliAction {
    Command(Command),
    Help,
    Version,
}

struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn run_frontend(name: &str, src: String, codegen_opts: Option<CodegenOptions>) -> FrontendResult {
    let interner_cap = (src.len() / 32).max(256);
    let mut sources = SourceMap::new();
    let file_id = sources.add_file(name, src);
    let src_ref = sources.get(file_id).map(|f| f.src.as_str()).unwrap_or("");
    let mut diags = DiagnosticBag::new();
    let mut interner = Interner::with_capacity(interner_cap);
    let mut timings = PhaseTimings::default();

    let t_lex = Instant::now();
    let tokens = lexer::lex(file_id, src_ref, &mut diags);
    timings.lex_us = t_lex.elapsed().as_micros();

    let t_parse = Instant::now();
    let ast = parser::parse(file_id, src_ref, &tokens, &mut interner, &mut diags);
    timings.parse_us = t_parse.elapsed().as_micros();

    let t_sema = Instant::now();
    let sema_result = sema::analyze(&ast, &interner, &mut diags);
    timings.sema_us = t_sema.elapsed().as_micros();

    let c_code = if let Some(opts) = codegen_opts {
        if !diags.has_errors() {
            let t_codegen = Instant::now();
            let generated = codegen_c::generate_c(&ast, &sema_result, &interner, &sources, opts);
            timings.codegen_us = t_codegen.elapsed().as_micros();
            Some(generated)
        } else {
            None
        }
    } else {
        None
    };

    FrontendResult {
        sources,
        diags,
        timings,
        c_code,
    }
}

pub fn check_source(name: &str, src: &str) -> FrontendResult {
    run_frontend(name, src.to_string(), None)
}

pub fn compile_source_to_c(name: &str, src: &str, opts: CodegenOptions) -> FrontendResult {
    run_frontend(name, src.to_string(), Some(opts))
}

pub fn detect_c_compiler() -> Option<String> {
    if let Ok(env_cc) = std::env::var("KINET_CC") {
        let trimmed = env_cc.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    for candidate in ["clang", "gcc", "cc"] {
        let status = ProcessCommand::new(candidate)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Ok(s) = status {
            if s.success() {
                return Some(candidate.to_string());
            }
        }
    }

    None
}

pub fn run_cli(args: &[String]) -> i32 {
    let action = match parse_cli(args) {
        Ok(action) => action,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };

    match action {
        CliAction::Help => {
            print_help();
            0
        }
        CliAction::Version => {
            println!("kinetc {VERSION}");
            0
        }
        CliAction::Command(Command::Check(opts)) => exec_check(&opts),
        CliAction::Command(Command::Build(opts)) => exec_build(&opts),
        CliAction::Command(Command::Run(opts)) => exec_run(&opts),
    }
}

fn parse_cli(args: &[String]) -> Result<CliAction, String> {
    let Some(first) = args.first() else {
        return Err(
            "missing subcommand (expected `build`, `run`, or `check`). Use `--help` for usage."
                .to_string(),
        );
    };

    match first.as_str() {
        "-h" | "--help" | "help" => Ok(CliAction::Help),
        "-V" | "--version" | "version" => Ok(CliAction::Version),
        "build" => parse_build_args(&args[1..]),
        "run" => parse_run_args(&args[1..]),
        "check" => parse_check_args(&args[1..]),
        other => Err(format!(
            "unknown command `{other}` (expected `build`, `run`, or `check`). Use `--help` for usage."
        )),
    }
}

fn parse_error_format(value: &str) -> Result<ErrorFormat, String> {
    match value {
        "human" => Ok(ErrorFormat::Human),
        "json" => Ok(ErrorFormat::Json),
        other => Err(format!(
            "invalid value `{other}` for `--error-format` (expected `human` or `json`)"
        )),
    }
}

fn parse_build_args(args: &[String]) -> Result<CliAction, String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut release = false;
    let mut freestanding = false;
    let mut emit_c = false;
    let mut timings = false;
    let mut error_format = ErrorFormat::Human;
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if positional_only {
            if input.is_some() {
                return Err(format!("unexpected extra input file `{arg}`"));
            }
            input = Some(PathBuf::from(arg));
            i += 1;
            continue;
        }

        if arg == "--" {
            positional_only = true;
            i += 1;
            continue;
        }

        if arg == "-h" || arg == "--help" {
            return Ok(CliAction::Help);
        } else if arg == "--release" {
            release = true;
        } else if arg == "--freestanding" {
            freestanding = true;
        } else if arg == "--emit-c" {
            emit_c = true;
        } else if arg == "--timings" {
            timings = true;
        } else if arg == "-o" || arg == "--output" {
            i += 1;
            let Some(val) = args.get(i) else {
                return Err(format!("missing output path after `{arg}`"));
            };
            if val.is_empty() {
                return Err(format!("output path after `{arg}` cannot be empty"));
            }
            output = Some(PathBuf::from(val));
        } else if let Some(val) = arg
            .strip_prefix("--output=")
            .or_else(|| arg.strip_prefix("-o="))
        {
            if val.is_empty() {
                return Err("output path cannot be empty".to_string());
            }
            output = Some(PathBuf::from(val));
        } else if arg == "--error-format" {
            i += 1;
            let Some(val) = args.get(i) else {
                return Err(
                    "missing value after `--error-format` (expected `human` or `json`)".to_string(),
                );
            };
            error_format = parse_error_format(val)?;
        } else if let Some(val) = arg.strip_prefix("--error-format=") {
            error_format = parse_error_format(val)?;
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag `{arg}` for `build`"));
        } else {
            if input.is_some() {
                return Err(format!("unexpected extra input file `{arg}`"));
            }
            input = Some(PathBuf::from(arg));
        }

        i += 1;
    }

    let Some(input) = input else {
        return Err(
            "missing input file for `build`. Usage: kinetc build <file.kn> [options]".to_string(),
        );
    };

    Ok(CliAction::Command(Command::Build(BuildOptions {
        input,
        output,
        release,
        freestanding,
        emit_c,
        timings,
        error_format,
    })))
}

fn parse_run_args(args: &[String]) -> Result<CliAction, String> {
    let mut input: Option<PathBuf> = None;
    let mut release = false;
    let mut timings = false;
    let mut error_format = ErrorFormat::Human;
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if positional_only {
            if input.is_some() {
                return Err(format!("unexpected extra input file `{arg}`"));
            }
            input = Some(PathBuf::from(arg));
            i += 1;
            continue;
        }

        if arg == "--" {
            positional_only = true;
            i += 1;
            continue;
        }

        if arg == "-h" || arg == "--help" {
            return Ok(CliAction::Help);
        } else if arg == "--release" {
            release = true;
        } else if arg == "--timings" {
            timings = true;
        } else if arg == "--error-format" {
            i += 1;
            let Some(val) = args.get(i) else {
                return Err(
                    "missing value after `--error-format` (expected `human` or `json`)".to_string(),
                );
            };
            error_format = parse_error_format(val)?;
        } else if let Some(val) = arg.strip_prefix("--error-format=") {
            error_format = parse_error_format(val)?;
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag `{arg}` for `run`"));
        } else {
            if input.is_some() {
                return Err(format!("unexpected extra input file `{arg}`"));
            }
            input = Some(PathBuf::from(arg));
        }

        i += 1;
    }

    let Some(input) = input else {
        return Err(
            "missing input file for `run`. Usage: kinetc run <file.kn> [options]".to_string(),
        );
    };

    Ok(CliAction::Command(Command::Run(RunOptions {
        input,
        release,
        timings,
        error_format,
    })))
}

fn parse_check_args(args: &[String]) -> Result<CliAction, String> {
    let mut input: Option<PathBuf> = None;
    let mut timings = false;
    let mut error_format = ErrorFormat::Human;
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if positional_only {
            if input.is_some() {
                return Err(format!("unexpected extra input file `{arg}`"));
            }
            input = Some(PathBuf::from(arg));
            i += 1;
            continue;
        }

        if arg == "--" {
            positional_only = true;
            i += 1;
            continue;
        }

        if arg == "-h" || arg == "--help" {
            return Ok(CliAction::Help);
        } else if arg == "--timings" {
            timings = true;
        } else if arg == "--error-format" {
            i += 1;
            let Some(val) = args.get(i) else {
                return Err(
                    "missing value after `--error-format` (expected `human` or `json`)".to_string(),
                );
            };
            error_format = parse_error_format(val)?;
        } else if let Some(val) = arg.strip_prefix("--error-format=") {
            error_format = parse_error_format(val)?;
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag `{arg}` for `check`"));
        } else {
            if input.is_some() {
                return Err(format!("unexpected extra input file `{arg}`"));
            }
            input = Some(PathBuf::from(arg));
        }

        i += 1;
    }

    let Some(input) = input else {
        return Err(
            "missing input file for `check`. Usage: kinetc check <file.kn> [options]".to_string(),
        );
    };

    Ok(CliAction::Command(Command::Check(CheckOptions {
        input,
        timings,
        error_format,
    })))
}

fn read_input_file(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("failed to read `{}`: {e}", path.display()))
}

fn use_stderr_color() -> bool {
    std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn emit_diagnostics(res: &FrontendResult, format: ErrorFormat, always_emit_json: bool) {
    match format {
        ErrorFormat::Human => {
            if !res.diags.is_empty() {
                let rendered =
                    res.diags
                        .render(&res.sources, ErrorFormat::Human, use_stderr_color());
                eprint!("{rendered}");
            }
        }
        ErrorFormat::Json => {
            if always_emit_json || !res.diags.is_empty() {
                let rendered = res.diags.render(&res.sources, ErrorFormat::Json, false);
                eprintln!("{rendered}");
            }
        }
    }
}

fn unique_temp_path(prefix: &str, ext: &str) -> PathBuf {
    let pid = std::process::id();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("{prefix}_{pid}_{nanos}_{seq}.{ext}"))
}

fn default_output_path(input: &Path, emit_c: bool, freestanding: bool) -> PathBuf {
    if input.file_stem().is_none() {
        return if emit_c {
            PathBuf::from("out.c")
        } else if freestanding {
            PathBuf::from("out.o")
        } else if cfg!(windows) {
            PathBuf::from("out.exe")
        } else {
            PathBuf::from("out")
        };
    }

    if emit_c {
        input.with_extension("c")
    } else if freestanding {
        input.with_extension("o")
    } else if cfg!(windows) {
        input.with_extension("exe")
    } else if input.extension().is_some() {
        input.with_extension("")
    } else {
        let mut os = input.as_os_str().to_os_string();
        os.push(".out");
        PathBuf::from(os)
    }
}

fn exec_check(opts: &CheckOptions) -> i32 {
    let src = match read_input_file(&opts.input) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };

    let display_name = opts.input.to_string_lossy();
    let res = run_frontend(&display_name, src, None);
    emit_diagnostics(&res, opts.error_format, true);

    if opts.timings {
        eprintln!("[timings] {}", res.timings.format_line(false, false));
    }

    if res.diags.has_errors() {
        1
    } else {
        0
    }
}

fn exec_build(opts: &BuildOptions) -> i32 {
    let src = match read_input_file(&opts.input) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };

    let display_name = opts.input.to_string_lossy();
    let codegen_opts = CodegenOptions {
        freestanding: opts.freestanding,
        emit_line_directives: true,
    };
    let mut res = run_frontend(&display_name, src, Some(codegen_opts));
    emit_diagnostics(&res, opts.error_format, false);

    if res.diags.has_errors() {
        if opts.timings {
            eprintln!("[timings] {}", res.timings.format_line(false, false));
        }
        return 1;
    }

    let Some(c_code) = res.c_code.as_deref() else {
        eprintln!("error: internal driver error: code generation produced no output");
        return 1;
    };

    let out_path = opts
        .output
        .clone()
        .unwrap_or_else(|| default_output_path(&opts.input, opts.emit_c, opts.freestanding));

    if opts.emit_c {
        if let Err(e) = std::fs::write(&out_path, c_code) {
            eprintln!("error: failed to write `{}`: {e}", out_path.display());
            return 1;
        }
        if opts.timings {
            eprintln!("[timings] {}", res.timings.format_line(true, false));
        }
        return 0;
    }

    let Some(cc) = detect_c_compiler() else {
        eprintln!("error: no C compiler found (checked `KINET_CC`, `clang`, `gcc`, `cc`)");
        return 1;
    };

    let temp_c = TempFileGuard::new(unique_temp_path("kinetc_build", "c"));
    if let Err(e) = std::fs::write(temp_c.path(), c_code) {
        eprintln!(
            "error: failed to write temporary C file `{}`: {e}",
            temp_c.path().display()
        );
        return 1;
    }

    let mut cmd = ProcessCommand::new(&cc);
    cmd.arg("-std=c99").arg("-Wall").arg("-Wextra");
    if opts.release {
        cmd.arg("-O3");
    }
    if opts.freestanding {
        cmd.arg("-ffreestanding").arg("-c");
    }
    cmd.arg(temp_c.path()).arg("-o").arg(&out_path);

    let t_cc = Instant::now();
    let status_res = cmd.status();
    res.timings.cc_us = t_cc.elapsed().as_micros();

    drop(temp_c);

    match status_res {
        Ok(status) => {
            if opts.timings {
                eprintln!("[timings] {}", res.timings.format_line(true, true));
            }
            status
                .code()
                .unwrap_or(if status.success() { 0 } else { 1 })
        }
        Err(e) => {
            eprintln!("error: failed to invoke C compiler `{cc}`: {e}");
            1
        }
    }
}

fn exec_run(opts: &RunOptions) -> i32 {
    let src = match read_input_file(&opts.input) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };

    let display_name = opts.input.to_string_lossy();
    let codegen_opts = CodegenOptions {
        freestanding: false,
        emit_line_directives: true,
    };
    let mut res = run_frontend(&display_name, src, Some(codegen_opts));
    emit_diagnostics(&res, opts.error_format, false);

    if res.diags.has_errors() {
        if opts.timings {
            eprintln!("[timings] {}", res.timings.format_line(false, false));
        }
        return 1;
    }

    let Some(c_code) = res.c_code.as_deref() else {
        eprintln!("error: internal driver error: code generation produced no output");
        return 1;
    };

    let Some(cc) = detect_c_compiler() else {
        eprintln!("error: no C compiler found (checked `KINET_CC`, `clang`, `gcc`, `cc`)");
        return 1;
    };

    let temp_c = TempFileGuard::new(unique_temp_path("kinetc_run", "c"));
    let exe_ext = if cfg!(windows) { "exe" } else { "out" };
    let temp_exe = TempFileGuard::new(unique_temp_path("kinetc_run", exe_ext));

    if let Err(e) = std::fs::write(temp_c.path(), c_code) {
        eprintln!(
            "error: failed to write temporary C file `{}`: {e}",
            temp_c.path().display()
        );
        return 1;
    }

    let mut cc_cmd = ProcessCommand::new(&cc);
    cc_cmd.arg("-std=c99").arg("-Wall").arg("-Wextra");
    if opts.release {
        cc_cmd.arg("-O3");
    }
    cc_cmd.arg(temp_c.path()).arg("-o").arg(temp_exe.path());

    let t_cc = Instant::now();
    let cc_status = cc_cmd.status();
    res.timings.cc_us = t_cc.elapsed().as_micros();

    drop(temp_c);

    match cc_status {
        Ok(status) if status.success() => {}
        Ok(status) => {
            if opts.timings {
                eprintln!("[timings] {}", res.timings.format_line(true, true));
            }
            return status.code().unwrap_or(1);
        }
        Err(e) => {
            eprintln!("error: failed to invoke C compiler `{cc}`: {e}");
            return 1;
        }
    }

    let run_status = ProcessCommand::new(temp_exe.path())
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();

    drop(temp_exe);

    if opts.timings {
        eprintln!("[timings] {}", res.timings.format_line(true, true));
    }

    match run_status {
        Ok(status) => status
            .code()
            .unwrap_or(if status.success() { 0 } else { 1 }),
        Err(e) => {
            eprintln!("error: failed to execute compiled binary: {e}");
            1
        }
    }
}

fn print_help() {
    println!(
        "kinetc {VERSION} — Kinet v0.1 Data-Oriented systems compiler

USAGE:
    kinetc <COMMAND> [OPTIONS]

COMMANDS:
    build <file.kn>    Compile a Kinet source file to a native binary, object, or C99 source
    run <file.kn>      Compile and execute a Kinet source file
    check <file.kn>    Run lex, parse, and semantic analysis without codegen

OPTIONS (build):
    -o, --output <path>            Output file path
    --release                      Enable C compiler optimizations (-O3)
    --freestanding                 Emit freestanding C99 runtime and compile object (-ffreestanding -c)
    --emit-c                       Write generated C99 code and skip invoking the C compiler
    --timings                      Print per-phase compilation timings to stderr
    --error-format <human|json>    Diagnostic output format (default: human)

OPTIONS (run):
    --release                      Enable C compiler optimizations (-O3)
    --timings                      Print per-phase compilation timings to stderr
    --error-format <human|json>    Diagnostic output format (default: human)

OPTIONS (check):
    --timings                      Print per-phase compilation timings to stderr
    --error-format <human|json>    Diagnostic output format (default: human)

GLOBAL OPTIONS:
    -h, --help                     Print this help message
    -V, --version                  Print compiler version

ENVIRONMENT:
    KINET_CC                       Override the C compiler executable (default probe: clang, gcc, cc)
    NO_COLOR                       Disable ANSI colors in human diagnostics"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_args(slice: &[&str]) -> Vec<String> {
        slice.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parse_help_and_version() {
        assert!(matches!(
            parse_cli(&to_args(&["--help"])),
            Ok(CliAction::Help)
        ));
        assert!(matches!(parse_cli(&to_args(&["-h"])), Ok(CliAction::Help)));
        assert!(matches!(
            parse_cli(&to_args(&["--version"])),
            Ok(CliAction::Version)
        ));
        assert!(matches!(
            parse_cli(&to_args(&["-V"])),
            Ok(CliAction::Version)
        ));
    }

    #[test]
    fn parse_build_all_flags() {
        let args = to_args(&[
            "build",
            "app.kn",
            "-o",
            "app.out",
            "--release",
            "--freestanding",
            "--emit-c",
            "--timings",
            "--error-format=json",
        ]);
        let parsed = parse_cli(&args);
        let Ok(CliAction::Command(Command::Build(opts))) = parsed else {
            panic!("expected Build command");
        };
        assert_eq!(opts.input, PathBuf::from("app.kn"));
        assert_eq!(opts.output, Some(PathBuf::from("app.out")));
        assert!(opts.release);
        assert!(opts.freestanding);
        assert!(opts.emit_c);
        assert!(opts.timings);
        assert_eq!(opts.error_format, ErrorFormat::Json);
    }

    #[test]
    fn parse_error_format_two_args_and_run_check() {
        let run_args = to_args(&[
            "run",
            "--release",
            "--error-format",
            "json",
            "--timings",
            "demo.kn",
        ]);
        let Ok(CliAction::Command(Command::Run(run_opts))) = parse_cli(&run_args) else {
            panic!("expected Run command");
        };
        assert_eq!(run_opts.input, PathBuf::from("demo.kn"));
        assert!(run_opts.release);
        assert!(run_opts.timings);
        assert_eq!(run_opts.error_format, ErrorFormat::Json);

        let check_args = to_args(&["check", "demo.kn", "--error-format", "human", "--timings"]);
        let Ok(CliAction::Command(Command::Check(check_opts))) = parse_cli(&check_args) else {
            panic!("expected Check command");
        };
        assert_eq!(check_opts.input, PathBuf::from("demo.kn"));
        assert!(check_opts.timings);
        assert_eq!(check_opts.error_format, ErrorFormat::Human);
    }

    #[test]
    fn parse_invalid_cli_never_panics() {
        assert_eq!(run_cli(&[]), 1);
        assert_eq!(run_cli(&to_args(&["bogus"])), 1);
        assert_eq!(run_cli(&to_args(&["build"])), 1);
        assert_eq!(run_cli(&to_args(&["build", "a.kn", "b.kn"])), 1);
        assert_eq!(run_cli(&to_args(&["build", "a.kn", "-o"])), 1);
        assert_eq!(run_cli(&to_args(&["build", "a.kn", "--unknown"])), 1);
        assert_eq!(
            run_cli(&to_args(&["check", "a.kn", "--error-format=xml"])),
            1
        );
        assert_eq!(run_cli(&to_args(&["check", "a.kn", "--error-format"])), 1);
        assert_eq!(run_cli(&to_args(&["run"])), 1);
        assert_eq!(
            run_cli(&to_args(&["check", "definitely_missing_file_xyz_12345.kn"])),
            1
        );
    }

    #[test]
    fn help_and_version_exit_zero() {
        assert_eq!(run_cli(&to_args(&["--help"])), 0);
        assert_eq!(run_cli(&to_args(&["-h"])), 0);
        assert_eq!(run_cli(&to_args(&["--version"])), 0);
        assert_eq!(run_cli(&to_args(&["-V"])), 0);
    }

    #[test]
    fn unique_temp_paths_never_collide() {
        let p1 = unique_temp_path("kinetc_test", "c");
        let p2 = unique_temp_path("kinetc_test", "c");
        assert_ne!(p1, p2);
    }
}
