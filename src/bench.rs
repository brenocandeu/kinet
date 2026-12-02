//! Phase timing utilities for `--timings` and benchmarking.

#[derive(Copy, Clone, Debug, Default)]
pub struct PhaseTimings {
    pub lex_us: u128,
    pub parse_us: u128,
    pub sema_us: u128,
    pub codegen_us: u128,
    pub cc_us: u128,
}

impl PhaseTimings {
    pub fn total_frontend_us(&self) -> u128 {
        self.lex_us + self.parse_us + self.sema_us + self.codegen_us
    }

    pub fn format_line(&self, include_codegen: bool, include_cc: bool) -> String {
        let lex_ms = self.lex_us as f64 / 1000.0;
        let parse_ms = self.parse_us as f64 / 1000.0;
        let sema_ms = self.sema_us as f64 / 1000.0;
        let codegen_ms = self.codegen_us as f64 / 1000.0;
        let cc_ms = self.cc_us as f64 / 1000.0;

        let mut parts = vec![
            format!("lex: {lex_ms:.3}ms"),
            format!("parse: {parse_ms:.3}ms"),
            format!("sema: {sema_ms:.3}ms"),
        ];
        if include_codegen {
            parts.push(format!("codegen: {codegen_ms:.3}ms"));
        }
        let total_fe = if include_codegen {
            self.total_frontend_us()
        } else {
            self.lex_us + self.parse_us + self.sema_us
        } as f64
            / 1000.0;
        parts.push(format!("total_frontend: {total_fe:.3}ms"));
        if include_cc {
            parts.push(format!("cc: {cc_ms:.3}ms"));
        }
        parts.join(" | ")
    }
}
