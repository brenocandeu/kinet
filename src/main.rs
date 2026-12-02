fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = kinetc::driver::run_cli(&args);
    std::process::exit(code);
}
