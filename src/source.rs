//! SourceMap: manages source files and O(log N) byte-offset to line/column lookup.

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct FileId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub start: u32,
    pub len: u32,
}

impl Span {
    #[inline]
    pub const fn new(start: u32, len: u32) -> Self {
        Self { start, len }
    }

    #[inline]
    pub const fn dummy() -> Self {
        Self { start: 0, len: 0 }
    }

    #[inline]
    pub const fn end(self) -> u32 {
        self.start.saturating_add(self.len)
    }

    #[inline]
    pub fn merge(self, other: Span) -> Span {
        let start = self.start.min(other.start);
        let end = self.end().max(other.end());
        Span {
            start,
            len: end.saturating_sub(start),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LineCol {
    /// 1-based line number.
    pub line: u32,
    /// 1-based byte column.
    pub col: u32,
}

pub struct SourceFile {
    pub id: FileId,
    pub name: String,
    pub src: String,
    line_starts: Vec<u32>,
}

impl SourceFile {
    pub fn new(id: FileId, name: String, src: String) -> Self {
        let mut line_starts = Vec::with_capacity((src.len() / 32).max(16));
        line_starts.push(0);
        for (i, &b) in src.as_bytes().iter().enumerate() {
            if b == b'\n' && i < u32::MAX as usize {
                line_starts.push((i + 1) as u32);
            }
        }
        Self {
            id,
            name,
            src,
            line_starts,
        }
    }

    pub fn line_col(&self, offset: u32) -> LineCol {
        let clamped = offset.min(self.src.len().min(u32::MAX as usize) as u32);
        let idx = match self.line_starts.binary_search(&clamped) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let line_start = self.line_starts[idx];
        LineCol {
            line: (idx as u32) + 1,
            col: clamped.saturating_sub(line_start) + 1,
        }
    }

    pub fn line_count(&self) -> u32 {
        self.line_starts.len() as u32
    }

    pub fn line_text(&self, line: u32) -> &str {
        if line == 0 {
            return "";
        }
        let idx = (line - 1) as usize;
        let Some(&start) = self.line_starts.get(idx) else {
            return "";
        };
        let start = start as usize;
        let end = self
            .line_starts
            .get(idx + 1)
            .map(|&e| e as usize)
            .unwrap_or(self.src.len());
        let slice = self.src.get(start..end).unwrap_or("");
        slice.trim_end_matches(['\r', '\n'])
    }

    pub fn slice(&self, span: Span) -> &str {
        let start = (span.start as usize).min(self.src.len());
        let end = (span.end() as usize).min(self.src.len());
        if start <= end && self.src.is_char_boundary(start) && self.src.is_char_boundary(end) {
            &self.src[start..end]
        } else {
            ""
        }
    }
}

#[derive(Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn new() -> Self {
        Self { files: Vec::new() }
    }

    pub fn add_file(&mut self, name: impl Into<String>, src: String) -> FileId {
        let id = FileId(self.files.len() as u32);
        self.files.push(SourceFile::new(id, name.into(), src));
        id
    }

    pub fn get(&self, id: FileId) -> Option<&SourceFile> {
        self.files.get(id.0 as usize)
    }

    pub fn line_col(&self, id: FileId, offset: u32) -> LineCol {
        self.get(id)
            .map(|f| f.line_col(offset))
            .unwrap_or(LineCol { line: 1, col: 1 })
    }

    pub fn slice(&self, id: FileId, span: Span) -> &str {
        self.get(id).map(|f| f.slice(span)).unwrap_or("")
    }

    pub fn line_text(&self, id: FileId, line: u32) -> &str {
        self.get(id).map(|f| f.line_text(line)).unwrap_or("")
    }

    pub fn file_name(&self, id: FileId) -> &str {
        self.get(id).map(|f| f.name.as_str()).unwrap_or("<unknown>")
    }
}
