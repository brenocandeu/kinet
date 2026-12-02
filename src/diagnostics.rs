//! Diagnostic collection and rendering (terminal and JSON).

use std::fmt::Write;

use crate::source::{FileId, SourceMap, Span};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ErrorFormat {
    Human,
    Json,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub file_id: FileId,
    pub span: Span,
    pub message: String,
    pub hint: Option<String>,
}

#[derive(Default, Debug, Clone)]
pub struct DiagnosticBag {
    items: Vec<Diagnostic>,
}

impl DiagnosticBag {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn push(&mut self, diag: Diagnostic) {
        self.items.push(diag);
    }

    pub fn error(
        &mut self,
        code: &'static str,
        file_id: FileId,
        span: Span,
        message: impl Into<String>,
        hint: Option<String>,
    ) {
        self.items.push(Diagnostic {
            code,
            severity: Severity::Error,
            file_id,
            span,
            message: message.into(),
            hint,
        });
    }

    pub fn warning(
        &mut self,
        code: &'static str,
        file_id: FileId,
        span: Span,
        message: impl Into<String>,
        hint: Option<String>,
    ) {
        self.items.push(Diagnostic {
            code,
            severity: Severity::Warning,
            file_id,
            span,
            message: message.into(),
            hint,
        });
    }

    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Error)
    }

    pub fn error_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    pub fn items(&self) -> &[Diagnostic] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn has_code(&self, code: &str) -> bool {
        self.items.iter().any(|d| d.code == code)
    }

    pub fn render(&self, sources: &SourceMap, format: ErrorFormat, color: bool) -> String {
        match format {
            ErrorFormat::Human => self.render_human(sources, color),
            ErrorFormat::Json => self.render_json(sources),
        }
    }

    pub fn render_human(&self, sources: &SourceMap, color: bool) -> String {
        let mut out = String::with_capacity(self.items.len() * 128);
        for d in &self.items {
            let lc = sources.line_col(d.file_id, d.span.start);
            let file = sources.file_name(d.file_id);
            let line_text = sources.line_text(d.file_id, lc.line);

            let (sev_start, bold, blue, cyan, reset) = if color {
                let sc = match d.severity {
                    Severity::Error => "\x1b[1;31m",
                    Severity::Warning => "\x1b[1;33m",
                };
                (sc, "\x1b[1m", "\x1b[34m", "\x1b[36m", "\x1b[0m")
            } else {
                ("", "", "", "", "")
            };

            let _ = writeln!(
                out,
                "{sev_start}{}[{}]{reset}{bold}: {}{reset}",
                d.severity.as_str(),
                d.code,
                d.message
            );
            let _ = writeln!(out, "  {blue}-->{reset} {}:{}:{}", file, lc.line, lc.col);
            if !line_text.is_empty() {
                let pad_len = decimal_digits(lc.line);
                out.push(' ');
                push_repeat(&mut out, ' ', pad_len);
                let _ = writeln!(out, " {blue}|{reset}");
                let _ = writeln!(out, " {blue}{} |{reset} {line_text}", lc.line);
                let col_offset = (lc.col.saturating_sub(1) as usize).min(line_text.len());
                let caret_len = (d.span.len as usize)
                    .max(1)
                    .min(line_text.len().saturating_sub(col_offset).max(1));
                out.push(' ');
                push_repeat(&mut out, ' ', pad_len);
                let _ = write!(out, " {blue}|{reset} ");
                push_repeat(&mut out, ' ', col_offset);
                out.push_str(sev_start);
                push_repeat(&mut out, '^', caret_len);
                let _ = writeln!(out, "{reset}");
            }
            if let Some(hint) = &d.hint {
                let _ = writeln!(out, "  {cyan}= hint:{reset} {hint}");
            }
            out.push('\n');
        }
        out
    }

    pub fn render_json(&self, sources: &SourceMap) -> String {
        let mut out = String::with_capacity(self.items.len() * 128 + 4);
        out.push('[');
        for (idx, d) in self.items.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let lc = sources.line_col(d.file_id, d.span.start);
            let file = sources.file_name(d.file_id);
            out.push_str("{\"code\":\"");
            json_escape(&mut out, d.code);
            out.push_str("\",\"severity\":\"");
            out.push_str(d.severity.as_str());
            out.push_str("\",\"file\":\"");
            json_escape(&mut out, file);
            let _ = write!(
                out,
                "\",\"line\":{},\"col\":{},\"message\":\"",
                lc.line, lc.col
            );
            json_escape(&mut out, &d.message);
            out.push_str("\",\"hint\":");
            match &d.hint {
                Some(h) => {
                    out.push('"');
                    json_escape(&mut out, h);
                    out.push('"');
                }
                None => out.push_str("null"),
            }
            out.push('}');
        }
        out.push(']');
        out
    }
}

#[inline]
fn decimal_digits(mut n: u32) -> usize {
    let mut digits = 1;
    while n >= 10 {
        n /= 10;
        digits += 1;
    }
    digits
}

#[inline]
fn push_repeat(out: &mut String, ch: char, count: usize) {
    for _ in 0..count {
        out.push(ch);
    }
}

fn json_escape(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}
