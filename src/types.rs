//! Type system and interned TypeTable.

use std::collections::HashMap;

use crate::ast::PrimType;
use crate::interner::{Interner, SymbolId};
use crate::source::Span;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct TypeId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct StructId(pub u32);

impl TypeId {
    pub const ERROR: TypeId = TypeId(0);
    pub const VOID: TypeId = TypeId(1);
    pub const BOOL: TypeId = TypeId(2);
    pub const I8: TypeId = TypeId(3);
    pub const I16: TypeId = TypeId(4);
    pub const I32: TypeId = TypeId(5);
    pub const I64: TypeId = TypeId(6);
    pub const U8: TypeId = TypeId(7);
    pub const U16: TypeId = TypeId(8);
    pub const U32: TypeId = TypeId(9);
    pub const U64: TypeId = TypeId(10);
    pub const F32: TypeId = TypeId(11);
    pub const F64: TypeId = TypeId(12);
    pub const USIZE: TypeId = TypeId(13);
    pub const NULL: TypeId = TypeId(14);
    pub const ARENA: TypeId = TypeId(15);
    /// String literal type (`*u8` / C `const char*`).
    pub const PTR_U8: TypeId = TypeId(16);
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TypeKind {
    Error,
    Prim(PrimType),
    Null,
    Arena,
    Pointer {
        is_volatile: bool,
        inner: TypeId,
    },
    Slice {
        inner: TypeId,
    },
    Array {
        len: u64,
        inner: TypeId,
    },
    Struct(StructId),
    Fn {
        params: Vec<TypeId>,
        ret: TypeId,
        is_variadic: bool,
    },
}

#[derive(Clone, Debug)]
pub struct StructFieldInfo {
    pub name: SymbolId,
    pub ty: TypeId,
    pub offset: u64,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct StructInfo {
    pub id: StructId,
    pub name: SymbolId,
    pub is_soa: bool,
    pub is_packed: bool,
    pub fields: Vec<StructFieldInfo>,
    pub size: u64,
    pub align: u64,
    pub span: Span,
}

#[derive(Debug)]
pub struct TypeTable {
    kinds: Vec<TypeKind>,
    intern_map: HashMap<TypeKind, TypeId>,
    structs: Vec<StructInfo>,
    struct_by_name: HashMap<SymbolId, StructId>,
}

impl Default for TypeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeTable {
    pub fn new() -> Self {
        let mut tt = Self {
            kinds: Vec::with_capacity(64),
            intern_map: HashMap::with_capacity(64),
            structs: Vec::new(),
            struct_by_name: HashMap::new(),
        };
        let builtins = [
            TypeKind::Error,
            TypeKind::Prim(PrimType::Void),
            TypeKind::Prim(PrimType::Bool),
            TypeKind::Prim(PrimType::I8),
            TypeKind::Prim(PrimType::I16),
            TypeKind::Prim(PrimType::I32),
            TypeKind::Prim(PrimType::I64),
            TypeKind::Prim(PrimType::U8),
            TypeKind::Prim(PrimType::U16),
            TypeKind::Prim(PrimType::U32),
            TypeKind::Prim(PrimType::U64),
            TypeKind::Prim(PrimType::F32),
            TypeKind::Prim(PrimType::F64),
            TypeKind::Prim(PrimType::Usize),
            TypeKind::Null,
            TypeKind::Arena,
            TypeKind::Pointer {
                is_volatile: false,
                inner: TypeId::U8,
            },
        ];
        for kind in builtins {
            let id = TypeId(tt.kinds.len() as u32);
            tt.intern_map.insert(kind.clone(), id);
            tt.kinds.push(kind);
        }
        tt
    }

    pub fn intern(&mut self, kind: TypeKind) -> TypeId {
        if let Some(&id) = self.intern_map.get(&kind) {
            return id;
        }
        let id = TypeId(self.kinds.len() as u32);
        self.intern_map.insert(kind.clone(), id);
        self.kinds.push(kind);
        id
    }

    #[inline]
    pub fn lookup(&self, kind: &TypeKind) -> Option<TypeId> {
        self.intern_map.get(kind).copied()
    }

    pub fn prim(&self, p: PrimType) -> TypeId {
        match p {
            PrimType::Void => TypeId::VOID,
            PrimType::Bool => TypeId::BOOL,
            PrimType::I8 => TypeId::I8,
            PrimType::I16 => TypeId::I16,
            PrimType::I32 => TypeId::I32,
            PrimType::I64 => TypeId::I64,
            PrimType::U8 => TypeId::U8,
            PrimType::U16 => TypeId::U16,
            PrimType::U32 => TypeId::U32,
            PrimType::U64 => TypeId::U64,
            PrimType::F32 => TypeId::F32,
            PrimType::F64 => TypeId::F64,
            PrimType::Usize => TypeId::USIZE,
        }
    }

    pub fn make_ptr(&mut self, inner: TypeId, is_volatile: bool) -> TypeId {
        self.intern(TypeKind::Pointer { is_volatile, inner })
    }

    pub fn make_slice(&mut self, inner: TypeId) -> TypeId {
        self.intern(TypeKind::Slice { inner })
    }

    pub fn make_array(&mut self, inner: TypeId, len: u64) -> TypeId {
        self.intern(TypeKind::Array { len, inner })
    }

    pub fn register_struct(
        &mut self,
        name: SymbolId,
        is_soa: bool,
        is_packed: bool,
        span: Span,
    ) -> Option<(StructId, TypeId)> {
        if self.struct_by_name.contains_key(&name) {
            return None;
        }
        let sid = StructId(self.structs.len() as u32);
        self.structs.push(StructInfo {
            id: sid,
            name,
            is_soa,
            is_packed,
            fields: Vec::new(),
            size: 0,
            align: 1,
            span,
        });
        self.struct_by_name.insert(name, sid);
        let tid = self.intern(TypeKind::Struct(sid));
        Some((sid, tid))
    }

    pub fn set_struct_fields(&mut self, sid: StructId, fields: Vec<(SymbolId, TypeId, Span)>) {
        let is_packed = self.structs[sid.0 as usize].is_packed;
        let mut offset = 0u64;
        let mut max_align = 1u64;
        let mut built = Vec::with_capacity(fields.len());

        for (name, ty, span) in fields {
            let fsize = self.size_of(ty);
            let falign = if is_packed {
                1
            } else {
                self.align_of(ty).max(1)
            };
            offset = align_up(offset, falign);
            built.push(StructFieldInfo {
                name,
                ty,
                offset,
                span,
            });
            offset = offset.saturating_add(fsize);
            if falign > max_align {
                max_align = falign;
            }
        }
        let total_size = if is_packed {
            offset
        } else {
            align_up(offset, max_align)
        };
        let info = &mut self.structs[sid.0 as usize];
        info.fields = built;
        info.size = total_size;
        info.align = max_align;
    }

    #[inline]
    pub fn kind(&self, id: TypeId) -> &TypeKind {
        self.kinds.get(id.0 as usize).unwrap_or(&TypeKind::Error)
    }

    #[inline]
    pub fn get_struct(&self, id: StructId) -> &StructInfo {
        &self.structs[id.0 as usize]
    }

    #[inline]
    pub fn structs(&self) -> &[StructInfo] {
        &self.structs
    }

    pub fn lookup_struct(&self, name: SymbolId) -> Option<StructId> {
        self.struct_by_name.get(&name).copied()
    }

    pub fn lookup_struct_type(&self, name: SymbolId) -> Option<TypeId> {
        let sid = self.lookup_struct(name)?;
        self.intern_map.get(&TypeKind::Struct(sid)).copied()
    }

    pub fn is_soa_slice(&self, ty: TypeId) -> Option<StructId> {
        if let TypeKind::Slice { inner } = self.kind(ty) {
            if let TypeKind::Struct(sid) = self.kind(*inner) {
                if self.get_struct(*sid).is_soa {
                    return Some(*sid);
                }
            }
        }
        None
    }

    pub fn is_integer(&self, ty: TypeId) -> bool {
        matches!(
            self.kind(ty),
            TypeKind::Prim(
                PrimType::I8
                    | PrimType::I16
                    | PrimType::I32
                    | PrimType::I64
                    | PrimType::U8
                    | PrimType::U16
                    | PrimType::U32
                    | PrimType::U64
                    | PrimType::Usize
            )
        )
    }

    pub fn is_float(&self, ty: TypeId) -> bool {
        matches!(self.kind(ty), TypeKind::Prim(PrimType::F32 | PrimType::F64))
    }

    pub fn is_numeric(&self, ty: TypeId) -> bool {
        self.is_integer(ty) || self.is_float(ty)
    }

    pub fn is_pointer(&self, ty: TypeId) -> bool {
        matches!(self.kind(ty), TypeKind::Pointer { .. })
    }

    pub fn is_slice(&self, ty: TypeId) -> bool {
        matches!(self.kind(ty), TypeKind::Slice { .. })
    }

    pub fn size_of(&self, ty: TypeId) -> u64 {
        match self.kind(ty) {
            TypeKind::Error | TypeKind::Prim(PrimType::Void) => 0,
            TypeKind::Prim(PrimType::Bool | PrimType::I8 | PrimType::U8) => 1,
            TypeKind::Prim(PrimType::I16 | PrimType::U16) => 2,
            TypeKind::Prim(PrimType::I32 | PrimType::U32 | PrimType::F32) => 4,
            TypeKind::Prim(PrimType::I64 | PrimType::U64 | PrimType::F64 | PrimType::Usize) => 8,
            TypeKind::Null | TypeKind::Pointer { .. } => 8,
            TypeKind::Arena => 24,
            TypeKind::Slice { inner } => {
                if let TypeKind::Struct(sid) = self.kind(*inner) {
                    let s = self.get_struct(*sid);
                    if s.is_soa {
                        // len (8 bytes) + one pointer per field (8 bytes each)
                        return 8 + (s.fields.len() as u64) * 8;
                    }
                }
                16 // ptr + len
            }
            TypeKind::Array { len, inner } => len.saturating_mul(self.size_of(*inner)),
            TypeKind::Struct(sid) => self.get_struct(*sid).size,
            TypeKind::Fn { .. } => 8,
        }
    }

    pub fn align_of(&self, ty: TypeId) -> u64 {
        match self.kind(ty) {
            TypeKind::Error | TypeKind::Prim(PrimType::Void) => 1,
            TypeKind::Prim(PrimType::Bool | PrimType::I8 | PrimType::U8) => 1,
            TypeKind::Prim(PrimType::I16 | PrimType::U16) => 2,
            TypeKind::Prim(PrimType::I32 | PrimType::U32 | PrimType::F32) => 4,
            TypeKind::Prim(PrimType::I64 | PrimType::U64 | PrimType::F64 | PrimType::Usize) => 8,
            TypeKind::Null
            | TypeKind::Pointer { .. }
            | TypeKind::Arena
            | TypeKind::Slice { .. }
            | TypeKind::Fn { .. } => 8,
            TypeKind::Array { inner, .. } => self.align_of(*inner),
            TypeKind::Struct(sid) => self.get_struct(*sid).align,
        }
    }

    pub fn format_type(&self, ty: TypeId, interner: &Interner) -> String {
        match self.kind(ty) {
            TypeKind::Error => "<error>".to_string(),
            TypeKind::Prim(p) => p.as_str().to_string(),
            TypeKind::Null => "null".to_string(),
            TypeKind::Arena => "arena".to_string(),
            TypeKind::Pointer { is_volatile, inner } => {
                if *is_volatile {
                    format!("*volatile {}", self.format_type(*inner, interner))
                } else {
                    format!("*{}", self.format_type(*inner, interner))
                }
            }
            TypeKind::Slice { inner } => format!("[]{}", self.format_type(*inner, interner)),
            TypeKind::Array { len, inner } => {
                format!("[{len}]{}", self.format_type(*inner, interner))
            }
            TypeKind::Struct(sid) => interner.resolve(self.get_struct(*sid).name).to_string(),
            TypeKind::Fn { .. } => "fn(...)".to_string(),
        }
    }
}

#[inline]
fn align_up(value: u64, align: u64) -> u64 {
    if align <= 1 {
        return value;
    }
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value.saturating_add(align - rem)
    }
}
