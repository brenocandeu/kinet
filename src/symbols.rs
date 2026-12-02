//! Symbol table and lexical scope management.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::ast::{ItemId, StmtId};
use crate::interner::SymbolId;
use crate::source::Span;
use crate::types::TypeId;

#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ (b as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0 ^ (i as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<IdHasher>>;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct VarId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct FnId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct ArenaId(pub u32);

#[derive(Clone, Debug)]
pub struct VarInfo {
    pub id: VarId,
    pub name: SymbolId,
    pub ty: TypeId,
    pub is_const: bool,
    pub is_param: bool,
    pub scope_depth: u32,
    pub arena_origin: Option<ArenaId>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct FnInfo {
    pub id: FnId,
    pub name: SymbolId,
    pub item_id: ItemId,
    pub is_extern: bool,
    pub is_variadic: bool,
    pub abi: Option<SymbolId>,
    pub params: Vec<(SymbolId, TypeId)>,
    pub ret_type: TypeId,
    pub no_alloc: bool,
    pub no_alloc_span: Option<Span>,
    pub max_mem: Option<(u64, Span)>,
    pub allocates_directly: bool,
    pub alloc_span: Option<Span>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ArenaInfo {
    pub id: ArenaId,
    pub name: SymbolId,
    pub size_bytes: u64,
    pub scope_depth: u32,
    pub stmt_id: StmtId,
    pub span: Span,
}

#[derive(Default, Debug)]
struct Scope {
    vars: FastMap<SymbolId, VarId>,
    arenas: FastMap<SymbolId, ArenaId>,
}

#[derive(Default, Debug)]
pub struct ScopeStack {
    scopes: Vec<Scope>,
    free_scopes: Vec<Scope>,
    pub vars: Vec<VarInfo>,
    pub arenas: Vec<ArenaInfo>,
}

impl ScopeStack {
    pub fn new() -> Self {
        let mut scopes = Vec::with_capacity(8);
        scopes.push(Scope::default());
        Self {
            scopes,
            free_scopes: Vec::with_capacity(8),
            vars: Vec::with_capacity(64),
            arenas: Vec::with_capacity(8),
        }
    }

    pub fn depth(&self) -> u32 {
        self.scopes.len().saturating_sub(1) as u32
    }

    pub fn enter_scope(&mut self) {
        let scope = self.free_scopes.pop().unwrap_or_default();
        self.scopes.push(scope);
    }

    pub fn exit_scope(&mut self) {
        if self.scopes.len() > 1 {
            if let Some(mut scope) = self.scopes.pop() {
                scope.vars.clear();
                scope.arenas.clear();
                self.free_scopes.push(scope);
            }
        }
    }

    pub fn define_var(
        &mut self,
        name: SymbolId,
        ty: TypeId,
        is_const: bool,
        is_param: bool,
        arena_origin: Option<ArenaId>,
        span: Span,
    ) -> Result<VarId, VarId> {
        let depth = self.depth();
        if let Some(scope) = self.scopes.last() {
            if let Some(&existing) = scope.vars.get(&name) {
                return Err(existing);
            }
        }
        let id = VarId(self.vars.len() as u32);
        self.vars.push(VarInfo {
            id,
            name,
            ty,
            is_const,
            is_param,
            scope_depth: depth,
            arena_origin,
            span,
        });
        if let Some(scope) = self.scopes.last_mut() {
            scope.vars.insert(name, id);
        }
        Ok(id)
    }

    pub fn lookup_var(&self, name: SymbolId) -> Option<&VarInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(&id) = scope.vars.get(&name) {
                return self.vars.get(id.0 as usize);
            }
        }
        None
    }

    pub fn lookup_var_mut(&mut self, name: SymbolId) -> Option<&mut VarInfo> {
        let mut found = None;
        for scope in self.scopes.iter().rev() {
            if let Some(&id) = scope.vars.get(&name) {
                found = Some(id);
                break;
            }
        }
        found.and_then(|id| self.vars.get_mut(id.0 as usize))
    }

    pub fn define_arena(
        &mut self,
        name: SymbolId,
        size_bytes: u64,
        stmt_id: StmtId,
        span: Span,
    ) -> Result<ArenaId, ArenaId> {
        let depth = self.depth();
        if let Some(scope) = self.scopes.last() {
            if let Some(&existing) = scope.arenas.get(&name) {
                return Err(existing);
            }
        }
        let id = ArenaId(self.arenas.len() as u32);
        self.arenas.push(ArenaInfo {
            id,
            name,
            size_bytes,
            scope_depth: depth,
            stmt_id,
            span,
        });
        if let Some(scope) = self.scopes.last_mut() {
            scope.arenas.insert(name, id);
        }
        Ok(id)
    }

    pub fn lookup_arena(&self, name: SymbolId) -> Option<&ArenaInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(&id) = scope.arenas.get(&name) {
                return self.arenas.get(id.0 as usize);
            }
        }
        None
    }

    pub fn arena_info(&self, id: ArenaId) -> Option<&ArenaInfo> {
        self.arenas.get(id.0 as usize)
    }
}
