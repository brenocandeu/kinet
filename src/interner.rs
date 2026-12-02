//! String interner backed by a single buffer and open-addressed hash table.

const EMPTY_SLOT: u32 = u32::MAX;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct SymbolId(pub u32);

pub struct Interner {
    buf: String,
    spans: Vec<(u32, u32)>,
    hashes: Vec<u64>,
    table: Vec<u32>,
}

impl Default for Interner {
    fn default() -> Self {
        Self::new()
    }
}

impl Interner {
    pub fn new() -> Self {
        Self::with_capacity(256)
    }

    pub fn with_capacity(cap: usize) -> Self {
        let table_len = cap.saturating_mul(2).next_power_of_two().max(16);
        Self {
            buf: String::with_capacity(cap.saturating_mul(8)),
            spans: Vec::with_capacity(cap),
            hashes: Vec::with_capacity(cap),
            table: vec![EMPTY_SLOT; table_len],
        }
    }

    #[inline]
    fn hash_str(s: &str) -> u64 {
        // FNV-1a 64-bit.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in s.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    fn grow_table(&mut self) {
        let new_len = self.table.len().saturating_mul(2).max(16);
        let mask = new_len - 1;
        let mut new_table = vec![EMPTY_SLOT; new_len];
        for (idx, &h) in self.hashes.iter().enumerate() {
            let mut slot = (h as usize) & mask;
            while new_table[slot] != EMPTY_SLOT {
                slot = (slot + 1) & mask;
            }
            new_table[slot] = idx as u32;
        }
        self.table = new_table;
    }

    pub fn intern(&mut self, s: &str) -> SymbolId {
        let h = Self::hash_str(s);
        let mut mask = self.table.len() - 1;
        let mut slot = (h as usize) & mask;
        loop {
            let entry = self.table[slot];
            if entry == EMPTY_SLOT {
                break;
            }
            if self.hashes[entry as usize] == h && self.resolve(SymbolId(entry)) == s {
                return SymbolId(entry);
            }
            slot = (slot + 1) & mask;
        }

        if (self.spans.len() + 1) * 10 >= self.table.len() * 7 {
            self.grow_table();
            mask = self.table.len() - 1;
            slot = (h as usize) & mask;
            while self.table[slot] != EMPTY_SLOT {
                slot = (slot + 1) & mask;
            }
        }

        let start = self.buf.len() as u32;
        self.buf.push_str(s);
        let len = s.len() as u32;
        let id = SymbolId(self.spans.len() as u32);
        self.spans.push((start, len));
        self.hashes.push(h);
        self.table[slot] = id.0;
        id
    }

    pub fn lookup(&self, s: &str) -> Option<SymbolId> {
        let h = Self::hash_str(s);
        let mask = self.table.len() - 1;
        let mut slot = (h as usize) & mask;
        loop {
            let entry = self.table[slot];
            if entry == EMPTY_SLOT {
                return None;
            }
            if self.hashes[entry as usize] == h && self.resolve(SymbolId(entry)) == s {
                return Some(SymbolId(entry));
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline]
    pub fn resolve(&self, id: SymbolId) -> &str {
        if let Some(&(start, len)) = self.spans.get(id.0 as usize) {
            let s = start as usize;
            let e = s + (len as usize);
            &self.buf[s..e]
        } else {
            ""
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
}
