//! Semantic analysis: type checking, local inference, arena escape (E0401),
//! transitive `@no_alloc` (E0402), `@max_mem` budget (E0403), and `soa struct`.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::ast::{
    AssignOp, Ast, Attribute, BinOp, Expr, ExprId, ExprKind, IdRange, Item, ItemId, ItemKind,
    PostfixOp, Stmt, StmtId, StmtKind, TypeNode, TypeNodeId, TypeNodeKind, UnaryOp,
};
use crate::diagnostics::DiagnosticBag;
use crate::interner::{Interner, SymbolId};
use crate::source::{FileId, Span};
use crate::symbols::{ArenaId, FnId, FnInfo, ScopeStack};
use crate::types::{StructId, TypeId, TypeKind, TypeTable};

const MAX_SEMA_DEPTH: u32 = 256;

#[derive(Clone, Debug)]
pub enum ConstValue {
    Int(i128),
    Float(f64),
    Bool(bool),
    MemSize(u64),
}

#[derive(Debug)]
pub struct SemaResult {
    pub types: TypeTable,
    pub fns: Vec<FnInfo>,
    pub fn_by_name: HashMap<SymbolId, FnId>,
    /// Type for every `ExprId` (indexed by `expr_id.0`).
    pub expr_types: Vec<TypeId>,
    /// Arena origin (if any) for every `ExprId` (indexed by `expr_id.0`).
    pub expr_arena_origin: Vec<Option<ArenaId>>,
    /// Resolved type for `VarDecl` / `ConstDecl` statements (indexed by `stmt_id.0`).
    pub stmt_var_types: Vec<TypeId>,
    /// Resolved capacity in bytes for `StmtKind::Arena` (indexed by `stmt_id.0`).
    pub stmt_arena_sizes: Vec<u64>,
    /// Constant values for top-level / local constants.
    pub const_values: HashMap<SymbolId, ConstValue>,
    /// Static memory usage (bytes) computed per `FnId`.
    pub fn_mem_usage: Vec<u64>,
    /// All SoA structs used as slices/allocations.
    pub soa_slices_used: Vec<StructId>,
}

impl SemaResult {
    pub fn empty(ast: &Ast) -> Self {
        let est_fns = ast.top_items.len().max(8);
        Self {
            types: TypeTable::new(),
            fns: Vec::with_capacity(est_fns),
            fn_by_name: HashMap::with_capacity(est_fns),
            expr_types: vec![TypeId::ERROR; ast.exprs.len()],
            expr_arena_origin: vec![None; ast.exprs.len()],
            stmt_var_types: vec![TypeId::ERROR; ast.stmts.len()],
            stmt_arena_sizes: vec![0; ast.stmts.len()],
            const_values: HashMap::new(),
            fn_mem_usage: Vec::new(),
            soa_slices_used: Vec::new(),
        }
    }

    #[inline]
    pub fn expr_type(&self, id: ExprId) -> TypeId {
        self.expr_types
            .get(id.0 as usize)
            .copied()
            .unwrap_or(TypeId::ERROR)
    }

    #[inline]
    pub fn stmt_var_type(&self, id: StmtId) -> TypeId {
        self.stmt_var_types
            .get(id.0 as usize)
            .copied()
            .unwrap_or(TypeId::ERROR)
    }

    #[inline]
    pub fn stmt_arena_size(&self, id: StmtId) -> u64 {
        self.stmt_arena_sizes
            .get(id.0 as usize)
            .copied()
            .unwrap_or(0)
    }
}

pub fn analyze(ast: &Ast, interner: &Interner, diags: &mut DiagnosticBag) -> SemaResult {
    let mut analyzer = Analyzer::new(ast, interner, diags);
    analyzer.run();
    analyzer.res
}

struct Analyzer<'a> {
    ast: &'a Ast,
    interner: &'a Interner,
    diags: &'a mut DiagnosticBag,
    file_id: FileId,
    res: SemaResult,
    scopes: ScopeStack,
    /// Scoped const values so locals don't clobber globals.
    const_scopes: Vec<HashMap<SymbolId, ConstValue>>,
    /// Directed call graph: `call_graph[caller] = [(callee, call_span), ...]`.
    call_graph: Vec<Vec<(FnId, Span)>>,
    /// Cached interned function `TypeId` per `FnId` (avoids per-call Vec allocation).
    fn_type_cache: Vec<Option<TypeId>>,
    current_fn: Option<FnId>,
    loop_depth: u32,
    depth: u32,
    depth_error_emitted: bool,
}

impl<'a> Analyzer<'a> {
    fn new(ast: &'a Ast, interner: &'a Interner, diags: &'a mut DiagnosticBag) -> Self {
        Self {
            ast,
            interner,
            diags,
            file_id: ast.file_id,
            res: SemaResult::empty(ast),
            scopes: ScopeStack::new(),
            const_scopes: vec![HashMap::new()],
            call_graph: Vec::new(),
            fn_type_cache: Vec::new(),
            current_fn: None,
            loop_depth: 0,
            depth: 0,
            depth_error_emitted: false,
        }
    }

    fn emit_depth_error(&mut self, span: Span) {
        if !self.depth_error_emitted {
            self.depth_error_emitted = true;
            self.diags.error(
                "E0316",
                self.file_id,
                span,
                "maximum semantic nesting depth exceeded",
                None,
            );
        }
    }

    #[inline]
    fn get_item(&self, id: ItemId) -> Option<&'a Item> {
        self.ast.items.get(id.0 as usize)
    }

    #[inline]
    fn get_stmt(&self, id: StmtId) -> Option<&'a Stmt> {
        self.ast.stmts.get(id.0 as usize)
    }

    #[inline]
    fn get_expr(&self, id: ExprId) -> Option<&'a Expr> {
        self.ast.exprs.get(id.0 as usize)
    }

    #[inline]
    fn get_type_node(&self, id: TypeNodeId) -> Option<&'a TypeNode> {
        self.ast.types.get(id.0 as usize)
    }

    #[inline]
    fn slice_range<T>(slice: &'a [T], range: IdRange) -> &'a [T] {
        slice.get(range.as_usize_range()).unwrap_or(&[])
    }

    #[inline]
    fn set_expr_info(&mut self, id: ExprId, ty: TypeId, origin: Option<ArenaId>) {
        if let Some(slot) = self.res.expr_types.get_mut(id.0 as usize) {
            *slot = ty;
        }
        if let Some(slot) = self.res.expr_arena_origin.get_mut(id.0 as usize) {
            *slot = origin;
        }
    }

    #[inline]
    fn set_stmt_var_type(&mut self, id: StmtId, ty: TypeId) {
        if let Some(slot) = self.res.stmt_var_types.get_mut(id.0 as usize) {
            *slot = ty;
        }
    }

    #[inline]
    fn set_stmt_arena_size(&mut self, id: StmtId, size: u64) {
        if let Some(slot) = self.res.stmt_arena_sizes.get_mut(id.0 as usize) {
            *slot = size;
        }
    }

    #[inline]
    fn sym_name(&self, sym: SymbolId) -> &'a str {
        self.interner.resolve(sym)
    }

    #[inline]
    fn fmt_type(&self, ty: TypeId) -> String {
        self.res.types.format_type(ty, self.interner)
    }

    fn enter_scope(&mut self) {
        self.scopes.enter_scope();
        self.const_scopes.push(HashMap::new());
    }

    fn exit_scope(&mut self) {
        self.scopes.exit_scope();
        if self.const_scopes.len() > 1 {
            self.const_scopes.pop();
        }
    }

    fn lookup_const(&self, sym: SymbolId) -> Option<&ConstValue> {
        for scope in self.const_scopes.iter().rev() {
            if let Some(val) = scope.get(&sym) {
                return Some(val);
            }
        }
        None
    }

    fn define_const_value(&mut self, sym: SymbolId, val: ConstValue, is_global: bool) {
        if let Some(scope) = self.const_scopes.last_mut() {
            scope.insert(sym, val.clone());
        }
        if is_global || !self.res.const_values.contains_key(&sym) {
            self.res.const_values.insert(sym, val);
        }
    }

    fn record_soa_slice_if_applicable(&mut self, ty: TypeId) {
        if let Some(sid) = self.res.types.is_soa_slice(ty) {
            if !self.res.soa_slices_used.contains(&sid) {
                self.res.soa_slices_used.push(sid);
            }
        }
    }

    fn add_fn_mem_usage(&mut self, bytes: u64) {
        if let Some(fn_id) = self.current_fn {
            if let Some(slot) = self.res.fn_mem_usage.get_mut(fn_id.0 as usize) {
                *slot = slot.saturating_add(bytes);
            }
        }
    }

    fn mark_current_fn_allocates(&mut self, span: Span) {
        if let Some(fn_id) = self.current_fn {
            if let Some(info) = self.res.fns.get_mut(fn_id.0 as usize) {
                info.allocates_directly = true;
                if info.alloc_span.is_none() {
                    info.alloc_span = Some(span);
                }
            }
        }
    }

    fn deeper_arena(&self, a: Option<ArenaId>, b: Option<ArenaId>) -> Option<ArenaId> {
        match (a, b) {
            (None, x) | (x, None) => x,
            (Some(aid), Some(bid)) => {
                let da = self
                    .scopes
                    .arena_info(aid)
                    .map(|i| i.scope_depth)
                    .unwrap_or(0);
                let db = self
                    .scopes
                    .arena_info(bid)
                    .map(|i| i.scope_depth)
                    .unwrap_or(0);
                if db >= da {
                    Some(bid)
                } else {
                    Some(aid)
                }
            }
        }
    }

    fn run(&mut self) {
        self.pass1_declarations();
        self.pass2_function_bodies();
        self.pass3_verify_no_alloc();
        self.pass4_verify_max_mem();
    }

    fn pass1_declarations(&mut self) {
        let mut struct_items: Vec<(ItemId, StructId)> = Vec::new();
        for &item_id in &self.ast.top_items {
            let Some(item) = self.get_item(item_id) else {
                continue;
            };
            if let ItemKind::Struct {
                attrs,
                is_soa,
                name,
                ..
            } = item.kind
            {
                let mut is_packed = false;
                for attr in Self::slice_range(&self.ast.attrs, attrs) {
                    let aname = self.sym_name(attr.name);
                    if aname == "packed" {
                        if !attr.args.is_empty() {
                            self.diags.error(
                                "E0315",
                                self.file_id,
                                attr.span,
                                "@packed does not accept arguments",
                                None,
                            );
                        }
                        is_packed = true;
                    } else {
                        self.diags.warning(
                            "W0301",
                            self.file_id,
                            attr.span,
                            format!("unknown attribute '@{aname}' on struct"),
                            None,
                        );
                    }
                }
                match self
                    .res
                    .types
                    .register_struct(name, is_soa, is_packed, item.span)
                {
                    Some((sid, _)) => struct_items.push((item_id, sid)),
                    None => {
                        let sname = self.sym_name(name);
                        self.diags.error(
                            "E0302",
                            self.file_id,
                            item.span,
                            format!("duplicate struct definition '{sname}'"),
                            None,
                        );
                    }
                }
            }
        }

        let mut resolved_fields: HashMap<StructId, Vec<(SymbolId, TypeId, Span)>> = HashMap::new();
        for &(item_id, sid) in &struct_items {
            let Some(item) = self.get_item(item_id) else {
                continue;
            };
            let ItemKind::Struct {
                is_soa,
                name,
                fields,
                ..
            } = item.kind
            else {
                continue;
            };
            let mut seen = HashSet::new();
            let mut list = Vec::new();
            let sname = self.sym_name(name);
            for field in Self::slice_range(&self.ast.fields, fields) {
                let fname = self.sym_name(field.name);
                if !seen.insert(field.name) {
                    self.diags.error(
                        "E0302",
                        self.file_id,
                        field.span,
                        format!("duplicate field '{fname}' in struct '{sname}'"),
                        None,
                    );
                    continue;
                }
                let mut fty = self.resolve_type_node(field.ty);
                if fty == TypeId::VOID {
                    self.diags.error(
                        "E0313",
                        self.file_id,
                        field.span,
                        format!(
                            "field '{fname}' in {}struct '{sname}' cannot have type 'void'",
                            if is_soa { "soa " } else { "" }
                        ),
                        None,
                    );
                    fty = TypeId::ERROR;
                }
                list.push((field.name, fty, field.span));
            }
            resolved_fields.insert(sid, list);
        }

        // Topological sort for struct layout; back-edges mark infinite-size value cycles.
        let struct_count = self.res.types.structs().len();
        let mut state: Vec<u8> = vec![0; struct_count]; // 0 = unvisited, 1 = visiting, 2 = done
        let mut topo_order: Vec<StructId> = Vec::with_capacity(struct_count);
        let mut cyclic_edges: HashSet<(StructId, usize)> = HashSet::new();

        for idx in 0..struct_count {
            let sid = StructId(idx as u32);
            if state[idx] == 0 {
                self.dfs_struct_deps(
                    sid,
                    &resolved_fields,
                    &mut state,
                    &mut topo_order,
                    &mut cyclic_edges,
                );
            }
        }

        for (sid, field_idx) in cyclic_edges {
            if let Some(fields) = resolved_fields.get_mut(&sid) {
                if let Some((fname_sym, fty, fspan)) = fields.get_mut(field_idx) {
                    let sname = self.sym_name(self.res.types.get_struct(sid).name);
                    let fname = self.sym_name(*fname_sym);
                    self.diags.error(
                        "E0313",
                        self.file_id,
                        *fspan,
                        format!(
                            "recursive field '{fname}' in struct '{sname}' creates an infinite-size type"
                        ),
                        Some("use a pointer or slice for recursive struct references".to_string()),
                    );
                    *fty = TypeId::ERROR;
                }
            }
        }

        for sid in topo_order {
            if let Some(fields) = resolved_fields.remove(&sid) {
                self.res.types.set_struct_fields(sid, fields);
            }
        }

        for &item_id in &self.ast.top_items {
            let Some(item) = self.get_item(item_id) else {
                continue;
            };
            if let ItemKind::Const { name, ty, value } = item.kind {
                let annot_ty = ty.map(|tn| self.resolve_type_node(tn));
                let (val_ty, _) = self.check_expr(value, annot_ty);
                let final_ty = match annot_ty {
                    Some(at) => {
                        if !self.types_compatible(at, val_ty, value) {
                            let cname = self.sym_name(name);
                            self.diags.error(
                                "E0303",
                                self.file_id,
                                item.span,
                                format!(
                                    "type mismatch in constant '{cname}': expected '{}', found '{}'",
                                    self.fmt_type(at),
                                    self.fmt_type(val_ty)
                                ),
                                None,
                            );
                        }
                        at
                    }
                    None => {
                        if val_ty == TypeId::VOID || val_ty == TypeId::NULL {
                            let cname = self.sym_name(name);
                            self.diags.error(
                                "E0303",
                                self.file_id,
                                item.span,
                                format!("cannot infer constant type for '{cname}'"),
                                None,
                            );
                            TypeId::ERROR
                        } else {
                            val_ty
                        }
                    }
                };

                if let Some(cv) = self.eval_const_expr(value) {
                    self.define_const_value(name, cv, true);
                } else if val_ty != TypeId::ERROR {
                    let cname = self.sym_name(name);
                    self.diags.error(
                        "E0309",
                        self.file_id,
                        item.span,
                        format!("constant '{cname}' initializer must be a compile-time constant"),
                        None,
                    );
                }

                if self
                    .scopes
                    .define_var(name, final_ty, true, false, None, item.span)
                    .is_err()
                {
                    let cname = self.sym_name(name);
                    self.diags.error(
                        "E0302",
                        self.file_id,
                        item.span,
                        format!("duplicate top-level constant '{cname}'"),
                        None,
                    );
                }
            }
        }

        for &item_id in &self.ast.top_items {
            let Some(item) = self.get_item(item_id) else {
                continue;
            };
            match item.kind {
                ItemKind::ExternFn {
                    abi,
                    name,
                    params,
                    ret_type,
                    is_variadic,
                } => {
                    let resolved_params = self.resolve_fn_params(name, params);
                    let ret_ty = ret_type
                        .map(|rt| self.resolve_type_node(rt))
                        .unwrap_or(TypeId::VOID);
                    self.record_soa_slice_if_applicable(ret_ty);

                    if self.res.fn_by_name.contains_key(&name) {
                        let fname = self.sym_name(name);
                        self.diags.error(
                            "E0302",
                            self.file_id,
                            item.span,
                            format!("duplicate function definition '{fname}'"),
                            None,
                        );
                        continue;
                    }

                    let fn_id = FnId(self.res.fns.len() as u32);
                    self.res.fns.push(FnInfo {
                        id: fn_id,
                        name,
                        item_id,
                        is_extern: true,
                        is_variadic,
                        abi: Some(abi),
                        params: resolved_params,
                        ret_type: ret_ty,
                        no_alloc: false,
                        no_alloc_span: None,
                        max_mem: None,
                        allocates_directly: false,
                        alloc_span: None,
                        span: item.span,
                    });
                    self.res.fn_by_name.insert(name, fn_id);
                }
                ItemKind::Fn {
                    attrs,
                    name,
                    params,
                    ret_type,
                    ..
                } => {
                    let (no_alloc, no_alloc_span, max_mem) = self.parse_fn_attrs(attrs);
                    let resolved_params = self.resolve_fn_params(name, params);
                    let ret_ty = ret_type
                        .map(|rt| self.resolve_type_node(rt))
                        .unwrap_or(TypeId::VOID);
                    self.record_soa_slice_if_applicable(ret_ty);

                    if self.res.fn_by_name.contains_key(&name) {
                        let fname = self.sym_name(name);
                        self.diags.error(
                            "E0302",
                            self.file_id,
                            item.span,
                            format!("duplicate function definition '{fname}'"),
                            None,
                        );
                        continue;
                    }

                    let fn_id = FnId(self.res.fns.len() as u32);
                    self.res.fns.push(FnInfo {
                        id: fn_id,
                        name,
                        item_id,
                        is_extern: false,
                        is_variadic: false,
                        abi: None,
                        params: resolved_params,
                        ret_type: ret_ty,
                        no_alloc,
                        no_alloc_span,
                        max_mem,
                        allocates_directly: false,
                        alloc_span: None,
                        span: item.span,
                    });
                    self.res.fn_by_name.insert(name, fn_id);
                }
                ItemKind::Import { .. } | ItemKind::Struct { .. } | ItemKind::Const { .. } => {}
            }
        }

        let fn_count = self.res.fns.len();
        self.call_graph = vec![Vec::new(); fn_count];
        self.fn_type_cache = vec![None; fn_count];
        self.res.fn_mem_usage = vec![0; fn_count];
    }

    fn dfs_struct_deps(
        &self,
        sid: StructId,
        resolved_fields: &HashMap<StructId, Vec<(SymbolId, TypeId, Span)>>,
        state: &mut [u8],
        topo_order: &mut Vec<StructId>,
        cyclic_edges: &mut HashSet<(StructId, usize)>,
    ) {
        let idx = sid.0 as usize;
        if idx >= state.len() {
            return;
        }
        state[idx] = 1;

        if let Some(fields) = resolved_fields.get(&sid) {
            for (field_idx, &(_, fty, _)) in fields.iter().enumerate() {
                if let Some(dep_sid) = self.value_struct_dependency(fty) {
                    let dep_idx = dep_sid.0 as usize;
                    if dep_idx < state.len() {
                        match state[dep_idx] {
                            0 => self.dfs_struct_deps(
                                dep_sid,
                                resolved_fields,
                                state,
                                topo_order,
                                cyclic_edges,
                            ),
                            1 => {
                                cyclic_edges.insert((sid, field_idx));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        state[idx] = 2;
        topo_order.push(sid);
    }

    /// Returns the struct ID that `ty` depends on by value (directly or through arrays).
    fn value_struct_dependency(&self, ty: TypeId) -> Option<StructId> {
        let mut cur = ty;
        let mut guard = 0usize;
        while guard < 64 {
            guard += 1;
            match self.res.types.kind(cur) {
                TypeKind::Struct(sid) => return Some(*sid),
                TypeKind::Array { inner, .. } => cur = *inner,
                _ => return None,
            }
        }
        None
    }

    fn resolve_fn_params(&mut self, fn_name: SymbolId, params: IdRange) -> Vec<(SymbolId, TypeId)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let fname = self.sym_name(fn_name);
        for p in Self::slice_range(&self.ast.params, params) {
            if !seen.insert(p.name) {
                let pname = self.sym_name(p.name);
                self.diags.error(
                    "E0302",
                    self.file_id,
                    p.span,
                    format!("duplicate parameter '{pname}' in function '{fname}'"),
                    None,
                );
            }
            let pty = self.resolve_type_node(p.ty);
            if pty == TypeId::VOID {
                let pname = self.sym_name(p.name);
                self.diags.error(
                    "E0303",
                    self.file_id,
                    p.span,
                    format!("parameter '{pname}' in function '{fname}' cannot have type 'void'"),
                    None,
                );
            }
            self.record_soa_slice_if_applicable(pty);
            out.push((p.name, pty));
        }
        out
    }

    fn parse_fn_attrs(&mut self, attrs: IdRange) -> (bool, Option<Span>, Option<(u64, Span)>) {
        let mut no_alloc = false;
        let mut no_alloc_span = None;
        let mut max_mem = None;

        for attr in Self::slice_range(&self.ast.attrs, attrs) {
            self.parse_single_fn_attr(attr, &mut no_alloc, &mut no_alloc_span, &mut max_mem);
        }
        (no_alloc, no_alloc_span, max_mem)
    }

    fn parse_single_fn_attr(
        &mut self,
        attr: &'a Attribute,
        no_alloc: &mut bool,
        no_alloc_span: &mut Option<Span>,
        max_mem: &mut Option<(u64, Span)>,
    ) {
        let aname = self.sym_name(attr.name);
        let args = Self::slice_range(&self.ast.extra_exprs, attr.args);
        match aname {
            "no_alloc" => {
                if !args.is_empty() {
                    self.diags.error(
                        "E0315",
                        self.file_id,
                        attr.span,
                        "@no_alloc does not accept arguments",
                        None,
                    );
                }
                *no_alloc = true;
                *no_alloc_span = Some(attr.span);
            }
            "max_mem" => {
                if args.len() != 1 {
                    self.diags.error(
                        "E0315",
                        self.file_id,
                        attr.span,
                        format!(
                            "@max_mem expects exactly 1 byte-size argument, found {}",
                            args.len()
                        ),
                        Some("example: @max_mem(4KB)".to_string()),
                    );
                    return;
                }
                let arg_expr = args[0];
                let _ = self.check_expr(arg_expr, Some(TypeId::USIZE));
                match self.eval_const_bytes(arg_expr) {
                    Some(bytes) => {
                        *max_mem = Some((bytes, attr.span));
                    }
                    None => {
                        self.diags.error(
                            "E0315",
                            self.file_id,
                            attr.span,
                            "@max_mem argument must be a non-negative constant byte size",
                            Some("example: @max_mem(4KB) or @max_mem(4096)".to_string()),
                        );
                    }
                }
            }
            "max_time" => {
                for &arg in args {
                    let _ = self.check_expr(arg, None);
                }
            }
            _ => {
                for &arg in args {
                    let _ = self.check_expr(arg, None);
                }
                self.diags.warning(
                    "W0301",
                    self.file_id,
                    attr.span,
                    format!("unknown attribute '@{aname}' on function"),
                    None,
                );
            }
        }
    }

    fn pass2_function_bodies(&mut self) {
        let fn_count = self.res.fns.len();
        for fn_idx in 0..fn_count {
            let (is_extern, item_id, fn_id) = match self.res.fns.get(fn_idx) {
                Some(f) => (f.is_extern, f.item_id, f.id),
                None => continue,
            };
            if is_extern {
                continue;
            }
            let Some(item) = self.get_item(item_id) else {
                continue;
            };
            let ItemKind::Fn { params, body, .. } = item.kind else {
                continue;
            };

            self.current_fn = Some(fn_id);
            self.loop_depth = 0;
            self.enter_scope();

            let ast_params = Self::slice_range(&self.ast.params, params);
            let param_count = self
                .res
                .fns
                .get(fn_idx)
                .map(|f| f.params.len())
                .unwrap_or(0);

            for i in 0..param_count {
                let Some(&(pname, pty)) = self.res.fns.get(fn_idx).and_then(|f| f.params.get(i))
                else {
                    continue;
                };
                let pspan = ast_params.get(i).map(|p| p.span).unwrap_or(item.span);
                let sz = self.res.types.size_of(pty);
                self.add_fn_mem_usage(sz);
                // Pass 1d already diagnosed duplicate params.
                let _ = self.scopes.define_var(pname, pty, false, true, None, pspan);
            }

            // Run top-level block directly inside the function scope so redeclaring a param is caught.
            if let Some(stmt) = self.get_stmt(body) {
                if let StmtKind::Block { stmts } = stmt.kind {
                    for &s in Self::slice_range(&self.ast.extra_stmts, stmts) {
                        self.check_stmt(s);
                    }
                } else {
                    self.check_stmt(body);
                }
            }

            self.exit_scope();
            self.current_fn = None;
        }
    }

    fn check_stmt(&mut self, stmt_id: StmtId) {
        let Some(stmt) = self.get_stmt(stmt_id) else {
            return;
        };
        if self.depth >= MAX_SEMA_DEPTH {
            self.emit_depth_error(stmt.span);
            return;
        }
        self.depth += 1;
        self.check_stmt_inner(stmt_id);
        self.depth -= 1;
    }

    fn check_stmt_inner(&mut self, stmt_id: StmtId) {
        let Some(stmt) = self.get_stmt(stmt_id) else {
            return;
        };
        let span = stmt.span;
        match stmt.kind {
            StmtKind::Block { stmts } => {
                self.enter_scope();
                for &s in Self::slice_range(&self.ast.extra_stmts, stmts) {
                    self.check_stmt(s);
                }
                self.exit_scope();
            }
            StmtKind::VarDecl { name, ty, init } => {
                self.check_local_decl(stmt_id, name, ty, init, false, span);
            }
            StmtKind::ConstDecl { name, ty, init } => {
                self.check_local_decl(stmt_id, name, ty, init, true, span);
            }
            StmtKind::Arena { name, size, body } => {
                let (size_ty, _) = self.check_expr(size, Some(TypeId::USIZE));
                let arena_bytes = match self.eval_const_bytes(size) {
                    Some(b) if b > 0 => b,
                    _ => {
                        if size_ty != TypeId::ERROR {
                            let aname = self.sym_name(name);
                            self.diags.error(
                                "E0310",
                                self.file_id,
                                span,
                                format!(
                                    "arena '{aname}' size must be a positive constant byte size"
                                ),
                                Some("example: arena scratch(4KB) { ... }".to_string()),
                            );
                        }
                        0
                    }
                };
                self.set_stmt_arena_size(stmt_id, arena_bytes);
                self.add_fn_mem_usage(arena_bytes);
                self.mark_current_fn_allocates(span);

                self.enter_scope();
                if self
                    .scopes
                    .define_arena(name, arena_bytes, stmt_id, span)
                    .is_err()
                {
                    let aname = self.sym_name(name);
                    self.diags.error(
                        "E0302",
                        self.file_id,
                        span,
                        format!("duplicate arena '{aname}' in the same scope"),
                        None,
                    );
                }
                if let Some(body_stmt) = self.get_stmt(body) {
                    if let StmtKind::Block { stmts } = body_stmt.kind {
                        for &s in Self::slice_range(&self.ast.extra_stmts, stmts) {
                            self.check_stmt(s);
                        }
                    } else {
                        self.check_stmt(body);
                    }
                }
                self.exit_scope();
            }
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let (cty, _) = self.check_expr(cond, Some(TypeId::BOOL));
                if cty != TypeId::BOOL && cty != TypeId::ERROR {
                    let cspan = self.get_expr(cond).map(|e| e.span).unwrap_or(span);
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        cspan,
                        format!(
                            "'if' condition must be 'bool', found '{}'",
                            self.fmt_type(cty)
                        ),
                        None,
                    );
                }
                self.check_stmt(then_branch);
                if let Some(eb) = else_branch {
                    self.check_stmt(eb);
                }
            }
            StmtKind::While { cond, body } => {
                let (cty, _) = self.check_expr(cond, Some(TypeId::BOOL));
                if cty != TypeId::BOOL && cty != TypeId::ERROR {
                    let cspan = self.get_expr(cond).map(|e| e.span).unwrap_or(span);
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        cspan,
                        format!(
                            "'while' condition must be 'bool', found '{}'",
                            self.fmt_type(cty)
                        ),
                        None,
                    );
                }
                self.loop_depth = self.loop_depth.saturating_add(1);
                self.check_stmt(body);
                self.loop_depth = self.loop_depth.saturating_sub(1);
            }
            StmtKind::For {
                init,
                cond,
                step,
                body,
            } => {
                self.enter_scope();
                if let Some(i) = init {
                    self.check_stmt(i);
                }
                if let Some(c) = cond {
                    let (cty, _) = self.check_expr(c, Some(TypeId::BOOL));
                    if cty != TypeId::BOOL && cty != TypeId::ERROR {
                        let cspan = self.get_expr(c).map(|e| e.span).unwrap_or(span);
                        self.diags.error(
                            "E0303",
                            self.file_id,
                            cspan,
                            format!(
                                "'for' condition must be 'bool', found '{}'",
                                self.fmt_type(cty)
                            ),
                            None,
                        );
                    }
                }
                if let Some(s) = step {
                    let _ = self.check_expr(s, None);
                }
                self.loop_depth = self.loop_depth.saturating_add(1);
                self.check_stmt(body);
                self.loop_depth = self.loop_depth.saturating_sub(1);
                self.exit_scope();
            }
            StmtKind::Return { value } => {
                let (ret_ty, fn_name_sym) = match self
                    .current_fn
                    .and_then(|id| self.res.fns.get(id.0 as usize))
                {
                    Some(info) => (info.ret_type, info.name),
                    None => (TypeId::ERROR, SymbolId::default()),
                };
                let fn_name = self.sym_name(fn_name_sym);
                match value {
                    None => {
                        if ret_ty != TypeId::VOID && ret_ty != TypeId::ERROR {
                            self.diags.error(
                                "E0304",
                                self.file_id,
                                span,
                                format!(
                                    "missing return value in function '{fn_name}': expected '{}'",
                                    self.fmt_type(ret_ty)
                                ),
                                None,
                            );
                        }
                    }
                    Some(val_expr) => {
                        let expected = if ret_ty == TypeId::VOID || ret_ty == TypeId::ERROR {
                            None
                        } else {
                            Some(ret_ty)
                        };
                        let (val_ty, val_origin) = self.check_expr(val_expr, expected);
                        if ret_ty == TypeId::VOID {
                            if val_ty != TypeId::VOID && val_ty != TypeId::ERROR {
                                self.diags.error(
                                    "E0304",
                                    self.file_id,
                                    span,
                                    format!(
                                        "cannot return value of type '{}' from 'void' function '{fn_name}'",
                                        self.fmt_type(val_ty)
                                    ),
                                    None,
                                );
                            }
                        } else if !self.types_compatible(ret_ty, val_ty, val_expr) {
                            self.diags.error(
                                "E0304",
                                self.file_id,
                                span,
                                format!(
                                    "return type mismatch in function '{fn_name}': expected '{}', found '{}'",
                                    self.fmt_type(ret_ty),
                                    self.fmt_type(val_ty)
                                ),
                                None,
                            );
                        }

                        if let Some(arena_id) = val_origin {
                            let aname = self
                                .scopes
                                .arena_info(arena_id)
                                .map(|a| self.sym_name(a.name))
                                .unwrap_or("<arena>");
                            self.diags.error(
                                "E0401",
                                self.file_id,
                                span,
                                format!(
                                    "cannot return pointer or slice allocated in arena '{aname}' from function '{fn_name}'"
                                ),
                                Some(
                                    "arena memory is freed when leaving the arena block; copy the data or pass an output buffer".to_string(),
                                ),
                            );
                        }
                    }
                }
            }
            StmtKind::Break => {
                if self.loop_depth == 0 {
                    self.diags.error(
                        "E0312",
                        self.file_id,
                        span,
                        "'break' cannot be used outside of a loop",
                        None,
                    );
                }
            }
            StmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.diags.error(
                        "E0312",
                        self.file_id,
                        span,
                        "'continue' cannot be used outside of a loop",
                        None,
                    );
                }
            }
            StmtKind::Expr(e) => {
                let _ = self.check_expr(e, None);
            }
            StmtKind::Error => {}
        }
    }

    fn check_local_decl(
        &mut self,
        stmt_id: StmtId,
        name: SymbolId,
        ty: Option<TypeNodeId>,
        init: ExprId,
        is_const: bool,
        span: Span,
    ) {
        let annot_ty = ty.map(|t| self.resolve_type_node(t));
        let (init_ty, init_origin) = self.check_expr(init, annot_ty);
        let vname = self.sym_name(name);

        let var_ty = match annot_ty {
            Some(at) => {
                if at == TypeId::VOID {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!("cannot declare variable '{vname}' with type 'void'"),
                        None,
                    );
                    TypeId::ERROR
                } else {
                    if !self.types_compatible(at, init_ty, init) {
                        self.diags.error(
                            "E0303",
                            self.file_id,
                            span,
                            format!(
                                "type mismatch in {} '{vname}': expected '{}', found '{}'",
                                if is_const { "constant" } else { "variable" },
                                self.fmt_type(at),
                                self.fmt_type(init_ty)
                            ),
                            None,
                        );
                    }
                    at
                }
            }
            None => {
                if init_ty == TypeId::VOID {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!("cannot declare variable '{vname}' with type 'void'"),
                        None,
                    );
                    TypeId::ERROR
                } else if init_ty == TypeId::NULL {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!(
                            "cannot infer type for '{vname}' from 'null'; add an explicit pointer type annotation"
                        ),
                        None,
                    );
                    TypeId::ERROR
                } else {
                    init_ty
                }
            }
        };

        self.set_stmt_var_type(stmt_id, var_ty);
        self.record_soa_slice_if_applicable(var_ty);
        let sz = self.res.types.size_of(var_ty);
        self.add_fn_mem_usage(sz);

        if is_const {
            if let Some(cv) = self.eval_const_expr(init) {
                self.define_const_value(name, cv, false);
            }
        }

        if self
            .scopes
            .define_var(name, var_ty, is_const, false, init_origin, span)
            .is_err()
        {
            self.diags.error(
                "E0302",
                self.file_id,
                span,
                format!("duplicate variable '{vname}' in the same scope"),
                None,
            );
        }
    }

    fn check_expr(
        &mut self,
        expr_id: ExprId,
        expected: Option<TypeId>,
    ) -> (TypeId, Option<ArenaId>) {
        let Some(expr) = self.get_expr(expr_id) else {
            return (TypeId::ERROR, None);
        };
        if self.depth >= MAX_SEMA_DEPTH {
            self.emit_depth_error(expr.span);
            self.set_expr_info(expr_id, TypeId::ERROR, None);
            return (TypeId::ERROR, None);
        }
        self.depth += 1;
        let res = self.check_expr_inner(expr_id, expected);
        self.depth -= 1;
        res
    }

    fn check_expr_inner(
        &mut self,
        expr_id: ExprId,
        expected: Option<TypeId>,
    ) -> (TypeId, Option<ArenaId>) {
        let Some(expr) = self.get_expr(expr_id) else {
            return (TypeId::ERROR, None);
        };
        let span = expr.span;
        let (ty, origin) = match expr.kind {
            ExprKind::IntLit(_) => {
                let ty = match expected {
                    Some(t) if self.res.types.is_numeric(t) => t,
                    _ => TypeId::I32,
                };
                (ty, None)
            }
            ExprKind::FloatLit(_) => {
                let ty = match expected {
                    Some(t) if self.res.types.is_float(t) => t,
                    _ => TypeId::F64,
                };
                (ty, None)
            }
            ExprKind::MemSizeLit(_) => {
                let ty = match expected {
                    Some(t) if self.res.types.is_integer(t) => t,
                    _ => TypeId::USIZE,
                };
                (ty, None)
            }
            ExprKind::StringLit(_) => (TypeId::PTR_U8, None),
            ExprKind::CharLit(_) => (TypeId::U8, None),
            ExprKind::BoolLit(_) => (TypeId::BOOL, None),
            ExprKind::NullLit => (TypeId::NULL, None),
            ExprKind::Ident(sym) => {
                if let Some(v) = self.scopes.lookup_var(sym) {
                    (v.ty, v.arena_origin)
                } else if let Some(a) = self.scopes.lookup_arena(sym) {
                    (TypeId::ARENA, Some(a.id))
                } else if let Some(&fn_id) = self.res.fn_by_name.get(&sym) {
                    let fty = self.fn_type_id(fn_id);
                    (fty, None)
                } else {
                    let name = self.sym_name(sym);
                    self.diags.error(
                        "E0301",
                        self.file_id,
                        span,
                        format!("undefined identifier '{name}'"),
                        None,
                    );
                    (TypeId::ERROR, None)
                }
            }
            ExprKind::Binary { op, lhs, rhs } => self.check_binary(op, lhs, rhs, expected, span),
            ExprKind::Assign { op, target, value } => self.check_assign(op, target, value, span),
            ExprKind::Unary { op, operand } => self.check_unary(op, operand, expected, span),
            ExprKind::Postfix { op, operand } => self.check_postfix(op, operand, span),
            ExprKind::Cast { expr: inner, ty } => self.check_cast(inner, ty, span),
            ExprKind::Call { callee, args } => self.check_call(callee, args, span),
            ExprKind::ArenaAlloc { arena, ty, count } => {
                self.check_arena_alloc(arena, ty, count, span)
            }
            ExprKind::Index { target, index } => self.check_index(target, index, span),
            ExprKind::Field { target, name } => self.check_field(target, name, span),
            ExprKind::StructInit { name, fields } => self.check_struct_init(name, fields, span),
            ExprKind::Error => (TypeId::ERROR, None),
        };

        self.set_expr_info(expr_id, ty, origin);
        (ty, origin)
    }

    fn fn_type_id(&mut self, fn_id: FnId) -> TypeId {
        let idx = fn_id.0 as usize;
        if let Some(Some(cached)) = self.fn_type_cache.get(idx) {
            return *cached;
        }
        let fty = match self.res.fns.get(idx) {
            Some(info) => {
                let kind = TypeKind::Fn {
                    params: info.params.iter().map(|&(_, t)| t).collect(),
                    ret: info.ret_type,
                    is_variadic: info.is_variadic,
                };
                self.res.types.intern(kind)
            }
            None => TypeId::ERROR,
        };
        if let Some(slot) = self.fn_type_cache.get_mut(idx) {
            *slot = Some(fty);
        }
        fty
    }

    fn check_binary(
        &mut self,
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
        expected: Option<TypeId>,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let lhs_untyped = self.is_untyped_numeric(lhs);
        let rhs_untyped = self.is_untyped_numeric(rhs);

        let is_arith_or_bit = matches!(
            op,
            BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Div
                | BinOp::Mod
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor
                | BinOp::Shl
                | BinOp::Shr
        );

        let ((lhs_ty, lhs_origin), (rhs_ty, _rhs_origin)) = if matches!(op, BinOp::And | BinOp::Or)
        {
            (
                self.check_expr(lhs, Some(TypeId::BOOL)),
                self.check_expr(rhs, Some(TypeId::BOOL)),
            )
        } else if lhs_untyped && !rhs_untyped {
            let r = self.check_expr(rhs, if is_arith_or_bit { expected } else { None });
            let l_exp = if self.res.types.is_numeric(r.0) {
                Some(r.0)
            } else if is_arith_or_bit {
                expected
            } else {
                None
            };
            let l = self.check_expr(lhs, l_exp);
            (l, r)
        } else if !lhs_untyped && rhs_untyped {
            let l = self.check_expr(lhs, if is_arith_or_bit { expected } else { None });
            let r_exp = if self.res.types.is_numeric(l.0) {
                Some(l.0)
            } else if self.res.types.is_pointer(l.0) && matches!(op, BinOp::Add | BinOp::Sub) {
                Some(TypeId::USIZE)
            } else {
                None
            };
            let r = self.check_expr(rhs, r_exp);
            (l, r)
        } else {
            let exp = if is_arith_or_bit { expected } else { None };
            let l = self.check_expr(lhs, exp);
            let r_exp = if lhs_untyped && rhs_untyped && self.res.types.is_numeric(l.0) {
                Some(l.0)
            } else {
                exp
            };
            let r = self.check_expr(rhs, r_exp);
            (l, r)
        };

        if lhs_ty == TypeId::ERROR || rhs_ty == TypeId::ERROR {
            let fallback = match op {
                BinOp::Eq
                | BinOp::Ne
                | BinOp::Lt
                | BinOp::Le
                | BinOp::Gt
                | BinOp::Ge
                | BinOp::And
                | BinOp::Or => TypeId::BOOL,
                _ => TypeId::ERROR,
            };
            return (fallback, None);
        }

        match op {
            BinOp::Add | BinOp::Sub => {
                // Pointer arithmetic: ptr +/- int -> ptr
                if self.res.types.is_pointer(lhs_ty) && self.res.types.is_integer(rhs_ty) {
                    return (lhs_ty, lhs_origin);
                }
                // Pointer difference: ptr - ptr -> i64
                if op == BinOp::Sub
                    && self.res.types.is_pointer(lhs_ty)
                    && self.res.types.is_pointer(rhs_ty)
                    && self.same_pointer_inner(lhs_ty, rhs_ty)
                {
                    return (TypeId::I64, None);
                }
                if self.res.types.is_numeric(lhs_ty) && lhs_ty == rhs_ty {
                    return (lhs_ty, None);
                }
                self.diags.error(
                    "E0303",
                    self.file_id,
                    span,
                    format!(
                        "invalid operands to '{}': '{}' and '{}'",
                        op.as_str(),
                        self.fmt_type(lhs_ty),
                        self.fmt_type(rhs_ty)
                    ),
                    None,
                );
                (TypeId::ERROR, None)
            }
            BinOp::Mul | BinOp::Div => {
                if self.res.types.is_numeric(lhs_ty) && lhs_ty == rhs_ty {
                    return (lhs_ty, None);
                }
                self.diags.error(
                    "E0303",
                    self.file_id,
                    span,
                    format!(
                        "invalid operands to '{}': '{}' and '{}'",
                        op.as_str(),
                        self.fmt_type(lhs_ty),
                        self.fmt_type(rhs_ty)
                    ),
                    None,
                );
                (TypeId::ERROR, None)
            }
            BinOp::Mod | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                if self.res.types.is_integer(lhs_ty) && lhs_ty == rhs_ty {
                    return (lhs_ty, None);
                }
                self.diags.error(
                    "E0303",
                    self.file_id,
                    span,
                    format!(
                        "operator '{}' requires matching integer operands, found '{}' and '{}'",
                        op.as_str(),
                        self.fmt_type(lhs_ty),
                        self.fmt_type(rhs_ty)
                    ),
                    None,
                );
                (TypeId::ERROR, None)
            }
            BinOp::Shl | BinOp::Shr => {
                if self.res.types.is_integer(lhs_ty) && self.res.types.is_integer(rhs_ty) {
                    return (lhs_ty, None);
                }
                self.diags.error(
                    "E0303",
                    self.file_id,
                    span,
                    format!(
                        "shift operator '{}' requires integer operands, found '{}' and '{}'",
                        op.as_str(),
                        self.fmt_type(lhs_ty),
                        self.fmt_type(rhs_ty)
                    ),
                    None,
                );
                (TypeId::ERROR, None)
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let valid = (self.res.types.is_numeric(lhs_ty) && lhs_ty == rhs_ty)
                    || (self.res.types.is_pointer(lhs_ty)
                        && self.res.types.is_pointer(rhs_ty)
                        && self.same_pointer_inner(lhs_ty, rhs_ty));
                if !valid {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!(
                            "cannot compare '{}' and '{}' with '{}'",
                            self.fmt_type(lhs_ty),
                            self.fmt_type(rhs_ty),
                            op.as_str()
                        ),
                        None,
                    );
                }
                (TypeId::BOOL, None)
            }
            BinOp::Eq | BinOp::Ne => {
                let valid = (lhs_ty == rhs_ty
                    && (self.res.types.is_numeric(lhs_ty)
                        || lhs_ty == TypeId::BOOL
                        || self.res.types.is_pointer(lhs_ty)
                        || lhs_ty == TypeId::NULL))
                    || (self.res.types.is_pointer(lhs_ty) && rhs_ty == TypeId::NULL)
                    || (lhs_ty == TypeId::NULL && self.res.types.is_pointer(rhs_ty))
                    || (self.res.types.is_pointer(lhs_ty)
                        && self.res.types.is_pointer(rhs_ty)
                        && self.same_pointer_inner(lhs_ty, rhs_ty));
                if !valid {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!(
                            "cannot compare '{}' and '{}' with '{}'",
                            self.fmt_type(lhs_ty),
                            self.fmt_type(rhs_ty),
                            op.as_str()
                        ),
                        None,
                    );
                }
                (TypeId::BOOL, None)
            }
            BinOp::And | BinOp::Or => {
                if lhs_ty != TypeId::BOOL || rhs_ty != TypeId::BOOL {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!(
                            "logical '{}' requires 'bool' operands, found '{}' and '{}'",
                            op.as_str(),
                            self.fmt_type(lhs_ty),
                            self.fmt_type(rhs_ty)
                        ),
                        None,
                    );
                }
                (TypeId::BOOL, None)
            }
        }
    }

    fn check_assign(
        &mut self,
        op: AssignOp,
        target: ExprId,
        value: ExprId,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let (target_ty, _) = self.check_expr(target, None);
        self.check_assignable(target, target_ty, span);

        let expected = if target_ty == TypeId::ERROR {
            None
        } else if self.res.types.is_pointer(target_ty)
            && matches!(op, AssignOp::AddAssign | AssignOp::SubAssign)
        {
            Some(TypeId::USIZE)
        } else {
            Some(target_ty)
        };
        let (val_ty, val_origin) = self.check_expr(value, expected);

        match op {
            AssignOp::Assign => {
                if !self.types_compatible(target_ty, val_ty, value) {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!(
                            "cannot assign value of type '{}' to target of type '{}'",
                            self.fmt_type(val_ty),
                            self.fmt_type(target_ty)
                        ),
                        None,
                    );
                }
                if let Some(arena_id) = val_origin {
                    self.check_arena_escape_on_assign(target, arena_id, span);
                }
            }
            AssignOp::AddAssign
            | AssignOp::SubAssign
            | AssignOp::MulAssign
            | AssignOp::DivAssign => {
                if target_ty != TypeId::ERROR && val_ty != TypeId::ERROR {
                    let ptr_arith = matches!(op, AssignOp::AddAssign | AssignOp::SubAssign)
                        && self.res.types.is_pointer(target_ty)
                        && self.res.types.is_integer(val_ty);
                    let num_arith = self.res.types.is_numeric(target_ty)
                        && self.types_compatible(target_ty, val_ty, value);
                    if !ptr_arith && !num_arith {
                        self.diags.error(
                            "E0303",
                            self.file_id,
                            span,
                            format!(
                                "invalid compound assignment '{}' between '{}' and '{}'",
                                op.as_str(),
                                self.fmt_type(target_ty),
                                self.fmt_type(val_ty)
                            ),
                            None,
                        );
                    }
                }
            }
        }

        (target_ty, None)
    }

    fn check_assignable(&mut self, target: ExprId, target_ty: TypeId, span: Span) {
        let Some(expr) = self.get_expr(target) else {
            return;
        };
        match expr.kind {
            ExprKind::Ident(sym) => {
                if let Some(v) = self.scopes.lookup_var(sym) {
                    if v.is_const {
                        let name = self.sym_name(sym);
                        self.diags.error(
                            "E0308",
                            self.file_id,
                            span,
                            format!("cannot assign to constant '{name}'"),
                            None,
                        );
                    }
                } else if target_ty != TypeId::ERROR {
                    let name = self.sym_name(sym);
                    self.diags.error(
                        "E0308",
                        self.file_id,
                        span,
                        format!("'{name}' is not assignable"),
                        None,
                    );
                }
            }
            ExprKind::Field { target: base, name } => {
                let base_ty = self.res.expr_type(base);
                let fname = self.sym_name(name);
                if (self.res.types.is_slice(base_ty)
                    || matches!(self.res.types.kind(base_ty), TypeKind::Array { .. }))
                    && (fname == "len" || fname == "ptr")
                {
                    self.diags.error(
                        "E0308",
                        self.file_id,
                        span,
                        format!("cannot assign to read-only slice/array property '.{fname}'"),
                        None,
                    );
                    return;
                }
                if !self.res.types.is_pointer(base_ty) {
                    self.check_const_root(base, span);
                }
            }
            ExprKind::Index { target: base, .. } => {
                let base_ty = self.res.expr_type(base);
                if matches!(self.res.types.kind(base_ty), TypeKind::Array { .. }) {
                    self.check_const_root(base, span);
                }
            }
            ExprKind::Unary {
                op: UnaryOp::Deref, ..
            } => {}
            ExprKind::Error => {}
            _ => {
                if target_ty != TypeId::ERROR {
                    self.diags.error(
                        "E0308",
                        self.file_id,
                        span,
                        "left-hand side of assignment must be an assignable location",
                        None,
                    );
                }
            }
        }
    }

    fn check_const_root(&mut self, expr_id: ExprId, span: Span) {
        let mut cur = expr_id;
        let mut guard = 0usize;
        while guard < 64 {
            guard += 1;
            let Some(e) = self.get_expr(cur) else {
                return;
            };
            match e.kind {
                ExprKind::Ident(sym) => {
                    if let Some(v) = self.scopes.lookup_var(sym) {
                        if v.is_const {
                            let name = self.sym_name(sym);
                            self.diags.error(
                                "E0308",
                                self.file_id,
                                span,
                                format!("cannot mutate constant '{name}'"),
                                None,
                            );
                        }
                    }
                    return;
                }
                ExprKind::Field { target, .. } => {
                    if self.res.types.is_pointer(self.res.expr_type(target)) {
                        return;
                    }
                    cur = target;
                }
                ExprKind::Index { target, .. } => {
                    if !matches!(
                        self.res.types.kind(self.res.expr_type(target)),
                        TypeKind::Array { .. }
                    ) {
                        return;
                    }
                    cur = target;
                }
                _ => return,
            }
        }
    }

    fn check_arena_escape_on_assign(&mut self, target: ExprId, arena_id: ArenaId, span: Span) {
        let Some(arena_info) = self.scopes.arena_info(arena_id).cloned() else {
            return;
        };
        let aname = self.sym_name(arena_info.name);
        let Some(target_expr) = self.get_expr(target) else {
            return;
        };

        if let ExprKind::Ident(sym) = target_expr.kind {
            if let Some(var_info) = self.scopes.lookup_var(sym).cloned() {
                if var_info.scope_depth < arena_info.scope_depth {
                    let vname = self.sym_name(sym);
                    self.diags.error(
                        "E0401",
                        self.file_id,
                        span,
                        format!(
                            "pointer or slice allocated in arena '{aname}' cannot escape into outer variable '{vname}'"
                        ),
                        Some(format!(
                            "'{vname}' outlives arena '{aname}'; keep the reference inside the arena block"
                        )),
                    );
                } else {
                    let merged = self.deeper_arena(var_info.arena_origin, Some(arena_id));
                    if let Some(vmut) = self.scopes.lookup_var_mut(sym) {
                        vmut.arena_origin = merged;
                    }
                }
            }
            return;
        }

        let (root_sym, crossed_ptr) = self.analyze_assign_target_root(target);
        match root_sym {
            Some(sym) => {
                if let Some(var_info) = self.scopes.lookup_var(sym).cloned() {
                    if var_info.scope_depth < arena_info.scope_depth || var_info.is_param {
                        let vname = self.sym_name(sym);
                        self.diags.error(
                            "E0401",
                            self.file_id,
                            span,
                            format!(
                                "pointer or slice allocated in arena '{aname}' cannot be stored into external struct/pointer '{vname}'"
                            ),
                            Some(format!(
                                "'{vname}' outlives arena '{aname}'"
                            )),
                        );
                    } else if crossed_ptr {
                        // Storing through a local pointer/slice is safe only if it belongs to this or a deeper arena.
                        let target_origin_depth = var_info
                            .arena_origin
                            .and_then(|aid| self.scopes.arena_info(aid))
                            .map(|a| a.scope_depth);
                        match target_origin_depth {
                            Some(d) if d >= arena_info.scope_depth => {
                                let merged =
                                    self.deeper_arena(var_info.arena_origin, Some(arena_id));
                                if let Some(vmut) = self.scopes.lookup_var_mut(sym) {
                                    vmut.arena_origin = merged;
                                }
                            }
                            _ => {
                                let vname = self.sym_name(sym);
                                self.diags.error(
                                    "E0401",
                                    self.file_id,
                                    span,
                                    format!(
                                        "pointer or slice allocated in arena '{aname}' cannot be stored into external struct/pointer via '{vname}'"
                                    ),
                                    Some(
                                        "the destination pointer may outlive this arena block"
                                            .to_string(),
                                    ),
                                );
                            }
                        }
                    } else {
                        // Taint local struct/array so returning or escaping it later is caught.
                        let merged = self.deeper_arena(var_info.arena_origin, Some(arena_id));
                        if let Some(vmut) = self.scopes.lookup_var_mut(sym) {
                            vmut.arena_origin = merged;
                        }
                    }
                }
            }
            None => {
                // No local root (e.g. raw cast deref or call result); destination may outlive arena.
                self.diags.error(
                    "E0401",
                    self.file_id,
                    span,
                    format!(
                        "pointer or slice allocated in arena '{aname}' cannot be stored into external struct/pointer"
                    ),
                    Some("destination memory outlives the arena block".to_string()),
                );
            }
        }
    }

    /// Walks an assignment lvalue to find its root variable (if any) and whether any
    /// pointer/slice dereference was crossed along the path.
    fn analyze_assign_target_root(&self, expr_id: ExprId) -> (Option<SymbolId>, bool) {
        let mut cur = expr_id;
        let mut crossed_ptr = false;
        let mut guard = 0usize;
        while guard < 64 {
            guard += 1;
            let Some(e) = self.get_expr(cur) else {
                return (None, crossed_ptr);
            };
            match e.kind {
                ExprKind::Ident(sym) => return (Some(sym), crossed_ptr),
                ExprKind::Field { target, .. } => {
                    if self.res.types.is_pointer(self.res.expr_type(target)) {
                        crossed_ptr = true;
                    }
                    cur = target;
                }
                ExprKind::Index { target, .. } => {
                    let tty = self.res.expr_type(target);
                    if self.res.types.is_pointer(tty) || self.res.types.is_slice(tty) {
                        crossed_ptr = true;
                    }
                    cur = target;
                }
                ExprKind::Unary {
                    op: UnaryOp::Deref,
                    operand,
                } => {
                    crossed_ptr = true;
                    cur = operand;
                }
                _ => return (None, crossed_ptr),
            }
        }
        (None, crossed_ptr)
    }

    fn check_unary(
        &mut self,
        op: UnaryOp,
        operand: ExprId,
        expected: Option<TypeId>,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        match op {
            UnaryOp::Neg => {
                let exp = expected.filter(|&t| self.res.types.is_numeric(t));
                let (ty, _) = self.check_expr(operand, exp);
                if ty != TypeId::ERROR && !self.res.types.is_numeric(ty) {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!(
                            "unary '-' requires a numeric operand, found '{}'",
                            self.fmt_type(ty)
                        ),
                        None,
                    );
                    return (TypeId::ERROR, None);
                }
                (ty, None)
            }
            UnaryOp::Not => {
                let (ty, _) = self.check_expr(operand, Some(TypeId::BOOL));
                if ty != TypeId::ERROR && ty != TypeId::BOOL {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!(
                            "unary '!' requires a 'bool' operand, found '{}'",
                            self.fmt_type(ty)
                        ),
                        None,
                    );
                }
                (TypeId::BOOL, None)
            }
            UnaryOp::BitNot => {
                let exp = expected.filter(|&t| self.res.types.is_integer(t));
                let (ty, _) = self.check_expr(operand, exp);
                if ty != TypeId::ERROR && !self.res.types.is_integer(ty) {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        format!(
                            "unary '~' requires an integer operand, found '{}'",
                            self.fmt_type(ty)
                        ),
                        None,
                    );
                    return (TypeId::ERROR, None);
                }
                (ty, None)
            }
            UnaryOp::Deref => {
                let (ty, origin) = self.check_expr(operand, None);
                let deref_inner = match self.res.types.kind(ty) {
                    TypeKind::Pointer { inner, .. } => Some(*inner),
                    TypeKind::Error => return (TypeId::ERROR, None),
                    _ => None,
                };
                match deref_inner {
                    Some(inner) => {
                        if inner == TypeId::VOID {
                            self.diags.error(
                                "E0303",
                                self.file_id,
                                span,
                                "cannot dereference '*void' pointer",
                                None,
                            );
                            return (TypeId::ERROR, None);
                        }
                        let out_origin = if self.type_may_hold_ref(inner) {
                            origin
                        } else {
                            None
                        };
                        (inner, out_origin)
                    }
                    None => {
                        self.diags.error(
                            "E0303",
                            self.file_id,
                            span,
                            format!(
                                "cannot dereference non-pointer type '{}'",
                                self.fmt_type(ty)
                            ),
                            None,
                        );
                        (TypeId::ERROR, None)
                    }
                }
            }
            UnaryOp::AddrOf => {
                let (ty, _) = self.check_expr(operand, None);
                if !self.is_lvalue(operand) && ty != TypeId::ERROR {
                    self.diags.error(
                        "E0308",
                        self.file_id,
                        span,
                        "cannot take address of a non-lvalue expression",
                        None,
                    );
                }
                if ty == TypeId::ERROR {
                    return (TypeId::ERROR, None);
                }
                let ptr_ty = self.res.types.make_ptr(ty, false);
                let origin = self.lvalue_arena_origin(operand);
                (ptr_ty, origin)
            }
        }
    }

    fn is_lvalue(&self, expr_id: ExprId) -> bool {
        let Some(expr) = self.get_expr(expr_id) else {
            return false;
        };
        matches!(
            expr.kind,
            ExprKind::Ident(_)
                | ExprKind::Field { .. }
                | ExprKind::Index { .. }
                | ExprKind::Unary {
                    op: UnaryOp::Deref,
                    ..
                }
        )
    }

    /// Computes the arena origin for the memory address of an lvalue (used by `&expr`).
    fn lvalue_arena_origin(&self, expr_id: ExprId) -> Option<ArenaId> {
        let mut cur = expr_id;
        let mut guard = 0usize;
        while guard < 64 {
            guard += 1;
            if let Some(origin) = self
                .res
                .expr_arena_origin
                .get(cur.0 as usize)
                .copied()
                .flatten()
            {
                return Some(origin);
            }
            let e = self.get_expr(cur)?;
            match e.kind {
                ExprKind::Index { target, .. } => cur = target,
                ExprKind::Field { target, .. } => cur = target,
                ExprKind::Unary {
                    op: UnaryOp::Deref,
                    operand,
                } => cur = operand,
                _ => return None,
            }
        }
        None
    }

    fn check_postfix(
        &mut self,
        op: PostfixOp,
        operand: ExprId,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let (ty, origin) = self.check_expr(operand, None);
        self.check_assignable(operand, ty, span);
        if ty != TypeId::ERROR && !self.res.types.is_numeric(ty) && !self.res.types.is_pointer(ty) {
            self.diags.error(
                "E0303",
                self.file_id,
                span,
                format!(
                    "postfix '{}' requires a numeric or pointer operand, found '{}'",
                    op.as_str(),
                    self.fmt_type(ty)
                ),
                None,
            );
            return (TypeId::ERROR, None);
        }
        (ty, origin)
    }

    fn check_cast(
        &mut self,
        inner: ExprId,
        ty_node: TypeNodeId,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let target_ty = self.resolve_type_node(ty_node);
        let (src_ty, src_origin) = self.check_expr(inner, None);

        if src_ty != TypeId::ERROR && target_ty != TypeId::ERROR && src_ty != target_ty {
            let valid = (self.res.types.is_numeric(src_ty) && self.res.types.is_numeric(target_ty))
                || (self.res.types.is_pointer(src_ty) && self.res.types.is_pointer(target_ty))
                || (self.res.types.is_integer(src_ty) && self.res.types.is_pointer(target_ty))
                || (self.res.types.is_pointer(src_ty) && self.res.types.is_integer(target_ty))
                || (src_ty == TypeId::NULL
                    && (self.res.types.is_pointer(target_ty)
                        || self.res.types.is_integer(target_ty)))
                || (src_ty == TypeId::BOOL && self.res.types.is_integer(target_ty))
                || (self.res.types.is_integer(src_ty) && target_ty == TypeId::BOOL);

            if !valid {
                self.diags.error(
                    "E0303",
                    self.file_id,
                    span,
                    format!(
                        "invalid cast from '{}' to '{}'",
                        self.fmt_type(src_ty),
                        self.fmt_type(target_ty)
                    ),
                    None,
                );
            }
        }

        let out_origin = if self.type_may_hold_ref(target_ty) {
            src_origin
        } else {
            None
        };
        (target_ty, out_origin)
    }

    fn check_call(
        &mut self,
        callee: ExprId,
        args: IdRange,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let arg_ids = Self::slice_range(&self.ast.extra_exprs, args);

        if let Some(callee_expr) = self.get_expr(callee) {
            if let ExprKind::Ident(sym) = callee_expr.kind {
                if let Some(&fn_id) = self.res.fn_by_name.get(&sym) {
                    let fty = self.fn_type_id(fn_id);
                    self.set_expr_info(callee, fty, None);

                    if let Some(cur_fn) = self.current_fn {
                        if let Some(edges) = self.call_graph.get_mut(cur_fn.0 as usize) {
                            edges.push((fn_id, span));
                        }
                    }

                    let (param_count, ret_type, is_variadic) =
                        match self.res.fns.get(fn_id.0 as usize) {
                            Some(info) => (info.params.len(), info.ret_type, info.is_variadic),
                            None => return (TypeId::ERROR, None),
                        };
                    let fname = self.sym_name(sym);

                    if is_variadic {
                        if arg_ids.len() < param_count {
                            self.diags.error(
                                "E0305",
                                self.file_id,
                                span,
                                format!(
                                    "function '{fname}' expects at least {} argument(s), found {}",
                                    param_count,
                                    arg_ids.len()
                                ),
                                None,
                            );
                        }
                    } else if arg_ids.len() != param_count {
                        self.diags.error(
                            "E0305",
                            self.file_id,
                            span,
                            format!(
                                "function '{fname}' expects {} argument(s), found {}",
                                param_count,
                                arg_ids.len()
                            ),
                            None,
                        );
                    }

                    for (i, &arg_id) in arg_ids.iter().enumerate() {
                        let expected_ty = self
                            .res
                            .fns
                            .get(fn_id.0 as usize)
                            .and_then(|f| f.params.get(i))
                            .map(|&(_, ty)| ty);
                        if let Some(expected_ty) = expected_ty {
                            let (arg_ty, _) = self.check_expr(arg_id, Some(expected_ty));
                            if !self.types_compatible(expected_ty, arg_ty, arg_id) {
                                let arg_span =
                                    self.get_expr(arg_id).map(|e| e.span).unwrap_or(span);
                                self.diags.error(
                                    "E0305",
                                    self.file_id,
                                    arg_span,
                                    format!(
                                        "argument {} to function '{fname}': expected '{}', found '{}'",
                                        i + 1,
                                        self.fmt_type(expected_ty),
                                        self.fmt_type(arg_ty)
                                    ),
                                    None,
                                );
                            }
                        } else {
                            let _ = self.check_expr(arg_id, None);
                        }
                    }

                    return (ret_type, None);
                }
            }
        }

        let (callee_ty, _) = self.check_expr(callee, None);
        for &arg_id in arg_ids {
            let _ = self.check_expr(arg_id, None);
        }
        if callee_ty != TypeId::ERROR {
            self.diags.error(
                "E0305",
                self.file_id,
                span,
                format!(
                    "expression of type '{}' is not callable",
                    self.fmt_type(callee_ty)
                ),
                None,
            );
        }
        (TypeId::ERROR, None)
    }

    fn check_arena_alloc(
        &mut self,
        arena_expr: ExprId,
        ty_node: TypeNodeId,
        count: Option<ExprId>,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let mut arena_id = None;
        if let Some(ae) = self.get_expr(arena_expr) {
            if let ExprKind::Ident(sym) = ae.kind {
                if let Some(info) = self.scopes.lookup_arena(sym) {
                    arena_id = Some(info.id);
                    self.set_expr_info(arena_expr, TypeId::ARENA, arena_id);
                } else {
                    let name = self.sym_name(sym);
                    self.diags.error(
                        "E0310",
                        self.file_id,
                        ae.span,
                        format!("'{name}' is not an active arena in this scope"),
                        None,
                    );
                    self.set_expr_info(arena_expr, TypeId::ERROR, None);
                }
            } else {
                let _ = self.check_expr(arena_expr, None);
                self.diags.error(
                    "E0310",
                    self.file_id,
                    ae.span,
                    "expected an active arena identifier before '.alloc(...)'",
                    None,
                );
            }
        }

        self.mark_current_fn_allocates(span);

        let elem_ty = self.resolve_type_node(ty_node);
        if elem_ty == TypeId::VOID {
            self.diags.error(
                "E0303",
                self.file_id,
                span,
                "cannot allocate 'void' in an arena",
                None,
            );
        }

        match count {
            Some(count_expr) => {
                let (cty, _) = self.check_expr(count_expr, Some(TypeId::USIZE));
                if cty != TypeId::ERROR && !self.res.types.is_integer(cty) {
                    let cspan = self.get_expr(count_expr).map(|e| e.span).unwrap_or(span);
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        cspan,
                        format!(
                            "arena allocation count must be an integer, found '{}'",
                            self.fmt_type(cty)
                        ),
                        None,
                    );
                }
                if elem_ty == TypeId::ERROR || elem_ty == TypeId::VOID {
                    (TypeId::ERROR, arena_id)
                } else {
                    let slice_ty = self.res.types.make_slice(elem_ty);
                    self.record_soa_slice_if_applicable(slice_ty);
                    (slice_ty, arena_id)
                }
            }
            None => {
                if elem_ty == TypeId::ERROR || elem_ty == TypeId::VOID {
                    (TypeId::ERROR, arena_id)
                } else {
                    let ptr_ty = self.res.types.make_ptr(elem_ty, false);
                    (ptr_ty, arena_id)
                }
            }
        }
    }

    fn check_index(
        &mut self,
        target: ExprId,
        index: ExprId,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let (target_ty, target_origin) = self.check_expr(target, None);
        let (idx_ty, _) = self.check_expr(index, Some(TypeId::USIZE));

        if idx_ty != TypeId::ERROR && !self.res.types.is_integer(idx_ty) {
            let ispan = self.get_expr(index).map(|e| e.span).unwrap_or(span);
            self.diags.error(
                "E0303",
                self.file_id,
                ispan,
                format!(
                    "index must be an integer, found '{}'",
                    self.fmt_type(idx_ty)
                ),
                None,
            );
        }

        let indexed_inner = match self.res.types.kind(target_ty) {
            TypeKind::Slice { inner }
            | TypeKind::Array { inner, .. }
            | TypeKind::Pointer { inner, .. } => Some(*inner),
            TypeKind::Error => return (TypeId::ERROR, None),
            _ => None,
        };

        let elem_ty = match indexed_inner {
            Some(inner) => {
                if inner == TypeId::VOID {
                    self.diags.error(
                        "E0311",
                        self.file_id,
                        span,
                        "cannot index into '*void'",
                        None,
                    );
                    TypeId::ERROR
                } else {
                    inner
                }
            }
            None => {
                self.diags.error(
                    "E0311",
                    self.file_id,
                    span,
                    format!(
                        "cannot index into value of type '{}'",
                        self.fmt_type(target_ty)
                    ),
                    None,
                );
                TypeId::ERROR
            }
        };

        let origin = if self.type_may_hold_ref(elem_ty) {
            target_origin
        } else {
            None
        };
        (elem_ty, origin)
    }

    fn check_field(
        &mut self,
        target: ExprId,
        name: SymbolId,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let (target_ty, target_origin) = self.check_expr(target, None);
        let fname = self.sym_name(name);

        enum FieldTarget {
            Error,
            Slice(TypeId),
            ArrayLen,
            Struct(StructId),
            Other,
        }

        let kind = match self.res.types.kind(target_ty) {
            TypeKind::Error => FieldTarget::Error,
            TypeKind::Slice { inner } => FieldTarget::Slice(*inner),
            TypeKind::Array { .. } if fname == "len" => FieldTarget::ArrayLen,
            TypeKind::Struct(sid) => FieldTarget::Struct(*sid),
            TypeKind::Pointer { inner, .. } => match self.res.types.kind(*inner) {
                TypeKind::Struct(sid) => FieldTarget::Struct(*sid),
                TypeKind::Error => FieldTarget::Error,
                _ => FieldTarget::Other,
            },
            _ => FieldTarget::Other,
        };

        match kind {
            FieldTarget::Error => (TypeId::ERROR, None),
            FieldTarget::Slice(inner) => {
                if fname == "len" {
                    (TypeId::USIZE, None)
                } else if fname == "ptr" {
                    if self.res.types.is_soa_slice(target_ty).is_some() {
                        self.diags.error(
                            "E0306",
                            self.file_id,
                            span,
                            format!(
                                "SoA slice '{}' has no single '.ptr' field",
                                self.fmt_type(target_ty)
                            ),
                            Some("index elements directly via 'slice[i].field'".to_string()),
                        );
                        (TypeId::ERROR, None)
                    } else {
                        let ptr_ty = self.res.types.make_ptr(inner, false);
                        (ptr_ty, target_origin)
                    }
                } else {
                    self.diags.error(
                        "E0306",
                        self.file_id,
                        span,
                        format!(
                            "slice type '{}' has no field '{fname}'",
                            self.fmt_type(target_ty)
                        ),
                        None,
                    );
                    (TypeId::ERROR, None)
                }
            }
            FieldTarget::ArrayLen => (TypeId::USIZE, None),
            FieldTarget::Struct(sid) => self.lookup_struct_field(sid, name, target_origin, span),
            FieldTarget::Other => {
                self.diags.error(
                    "E0306",
                    self.file_id,
                    span,
                    format!(
                        "cannot access field '{fname}' on type '{}'",
                        self.fmt_type(target_ty)
                    ),
                    None,
                );
                (TypeId::ERROR, None)
            }
        }
    }

    fn lookup_struct_field(
        &mut self,
        sid: StructId,
        field_name: SymbolId,
        target_origin: Option<ArenaId>,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let info = self.res.types.get_struct(sid);
        if let Some(f) = info.fields.iter().find(|f| f.name == field_name) {
            let fty = f.ty;
            let origin = if self.type_may_hold_ref(fty) {
                target_origin
            } else {
                None
            };
            (fty, origin)
        } else {
            let sname = self.sym_name(info.name);
            let fname = self.sym_name(field_name);
            self.diags.error(
                "E0306",
                self.file_id,
                span,
                format!("struct '{sname}' has no field '{fname}'"),
                None,
            );
            (TypeId::ERROR, None)
        }
    }

    fn check_struct_init(
        &mut self,
        name: SymbolId,
        fields: IdRange,
        span: Span,
    ) -> (TypeId, Option<ArenaId>) {
        let init_fields = Self::slice_range(&self.ast.struct_init_fields, fields);
        let Some(sid) = self.res.types.lookup_struct(name) else {
            let sname = self.sym_name(name);
            self.diags.error(
                "E0307",
                self.file_id,
                span,
                format!("unknown struct '{sname}' in struct initializer"),
                None,
            );
            for f in init_fields {
                let _ = self.check_expr(f.value, None);
            }
            return (TypeId::ERROR, None);
        };

        let struct_ty = self
            .res
            .types
            .lookup_struct_type(name)
            .unwrap_or(TypeId::ERROR);
        let sname = self.sym_name(name);

        let use_set = init_fields.len() > 16;
        let mut seen = if use_set {
            HashSet::with_capacity(init_fields.len())
        } else {
            HashSet::new()
        };
        let mut tainted_origin: Option<ArenaId> = None;

        for (idx, init_f) in init_fields.iter().enumerate() {
            let fname = self.sym_name(init_f.name);
            let is_dup = if use_set {
                !seen.insert(init_f.name)
            } else {
                init_fields[..idx]
                    .iter()
                    .any(|prev| prev.name == init_f.name)
            };
            if is_dup {
                self.diags.error(
                    "E0307",
                    self.file_id,
                    init_f.span,
                    format!("duplicate field '{fname}' in initializer for struct '{sname}'"),
                    None,
                );
            }
            let field_ty = self
                .res
                .types
                .get_struct(sid)
                .fields
                .iter()
                .find(|f| f.name == init_f.name)
                .map(|f| f.ty);
            if let Some(sf_ty) = field_ty {
                let (val_ty, val_origin) = self.check_expr(init_f.value, Some(sf_ty));
                if !self.types_compatible(sf_ty, val_ty, init_f.value) {
                    self.diags.error(
                        "E0307",
                        self.file_id,
                        init_f.span,
                        format!(
                            "field '{fname}' of struct '{sname}': expected '{}', found '{}'",
                            self.fmt_type(sf_ty),
                            self.fmt_type(val_ty)
                        ),
                        None,
                    );
                }
                if val_origin.is_some() {
                    tainted_origin = self.deeper_arena(tainted_origin, val_origin);
                }
            } else {
                self.diags.error(
                    "E0307",
                    self.file_id,
                    init_f.span,
                    format!("struct '{sname}' has no field '{fname}'"),
                    None,
                );
                let _ = self.check_expr(init_f.value, None);
            }
        }

        let field_count = self.res.types.get_struct(sid).fields.len();
        for fidx in 0..field_count {
            let sf_name = self.res.types.get_struct(sid).fields[fidx].name;
            let present = if use_set {
                seen.contains(&sf_name)
            } else {
                init_fields.iter().any(|inf| inf.name == sf_name)
            };
            if !present {
                let fname = self.sym_name(sf_name);
                self.diags.error(
                    "E0307",
                    self.file_id,
                    span,
                    format!("missing field '{fname}' in initializer for struct '{sname}'"),
                    None,
                );
            }
        }

        (struct_ty, tainted_origin)
    }

    fn resolve_type_node(&mut self, id: TypeNodeId) -> TypeId {
        let Some(node) = self.get_type_node(id) else {
            return TypeId::ERROR;
        };
        if self.depth >= MAX_SEMA_DEPTH {
            self.emit_depth_error(node.span);
            return TypeId::ERROR;
        }
        self.depth += 1;
        let ty = self.resolve_type_node_inner(id);
        self.depth -= 1;
        ty
    }

    fn resolve_type_node_inner(&mut self, id: TypeNodeId) -> TypeId {
        let Some(node) = self.get_type_node(id) else {
            return TypeId::ERROR;
        };
        let span = node.span;
        match node.kind {
            TypeNodeKind::Prim(p) => self.res.types.prim(p),
            TypeNodeKind::Named(sym) => match self.res.types.lookup_struct_type(sym) {
                Some(tid) => tid,
                None => {
                    let name = self.sym_name(sym);
                    self.diags.error(
                        "E0301",
                        self.file_id,
                        span,
                        format!("unknown type '{name}'"),
                        None,
                    );
                    TypeId::ERROR
                }
            },
            TypeNodeKind::Pointer { is_volatile, inner } => {
                let inner_ty = self.resolve_type_node(inner);
                if inner_ty == TypeId::ERROR {
                    TypeId::ERROR
                } else {
                    self.res.types.make_ptr(inner_ty, is_volatile)
                }
            }
            TypeNodeKind::Slice { inner } => {
                let inner_ty = self.resolve_type_node(inner);
                if inner_ty == TypeId::ERROR {
                    TypeId::ERROR
                } else if inner_ty == TypeId::VOID {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        "cannot form slice of 'void'",
                        None,
                    );
                    TypeId::ERROR
                } else {
                    let slice_ty = self.res.types.make_slice(inner_ty);
                    self.record_soa_slice_if_applicable(slice_ty);
                    slice_ty
                }
            }
            TypeNodeKind::Array { len, inner } => {
                let inner_ty = self.resolve_type_node(inner);
                if inner_ty == TypeId::ERROR {
                    TypeId::ERROR
                } else if inner_ty == TypeId::VOID {
                    self.diags.error(
                        "E0303",
                        self.file_id,
                        span,
                        "cannot form array of 'void'",
                        None,
                    );
                    TypeId::ERROR
                } else {
                    self.res.types.make_array(inner_ty, len)
                }
            }
            TypeNodeKind::Error => TypeId::ERROR,
        }
    }

    fn is_untyped_int(&self, expr_id: ExprId) -> bool {
        let mut cur = expr_id;
        let mut guard = 0u32;
        while guard < MAX_SEMA_DEPTH {
            guard += 1;
            let Some(expr) = self.get_expr(cur) else {
                return false;
            };
            match expr.kind {
                ExprKind::IntLit(_) => return true,
                ExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand,
                } => cur = operand,
                _ => return false,
            }
        }
        false
    }

    fn is_untyped_float(&self, expr_id: ExprId) -> bool {
        let mut cur = expr_id;
        let mut guard = 0u32;
        while guard < MAX_SEMA_DEPTH {
            guard += 1;
            let Some(expr) = self.get_expr(cur) else {
                return false;
            };
            match expr.kind {
                ExprKind::FloatLit(_) => return true,
                ExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand,
                } => cur = operand,
                _ => return false,
            }
        }
        false
    }

    fn is_untyped_memsize(&self, expr_id: ExprId) -> bool {
        self.get_expr(expr_id)
            .map(|e| matches!(e.kind, ExprKind::MemSizeLit(_)))
            .unwrap_or(false)
    }

    fn is_untyped_numeric(&self, expr_id: ExprId) -> bool {
        self.is_untyped_int(expr_id)
            || self.is_untyped_float(expr_id)
            || self.is_untyped_memsize(expr_id)
    }

    fn types_compatible(&mut self, target: TypeId, source: TypeId, source_expr: ExprId) -> bool {
        if target == TypeId::ERROR || source == TypeId::ERROR {
            return true;
        }
        if target == source {
            return true;
        }
        if source == TypeId::NULL && self.res.types.is_pointer(target) {
            return true;
        }
        // Allow `*T` -> `*volatile T` widening.
        if let (
            TypeKind::Pointer {
                is_volatile: true,
                inner: ti,
            },
            TypeKind::Pointer {
                is_volatile: false,
                inner: si,
            },
        ) = (self.res.types.kind(target), self.res.types.kind(source))
        {
            if ti == si {
                return true;
            }
        }
        if self.is_untyped_int(source_expr) && self.res.types.is_numeric(target) {
            let origin = self
                .res
                .expr_arena_origin
                .get(source_expr.0 as usize)
                .copied()
                .flatten();
            self.set_expr_info(source_expr, target, origin);
            return true;
        }
        if self.is_untyped_float(source_expr) && self.res.types.is_float(target) {
            let origin = self
                .res
                .expr_arena_origin
                .get(source_expr.0 as usize)
                .copied()
                .flatten();
            self.set_expr_info(source_expr, target, origin);
            return true;
        }
        if self.is_untyped_memsize(source_expr) && self.res.types.is_integer(target) {
            let origin = self
                .res
                .expr_arena_origin
                .get(source_expr.0 as usize)
                .copied()
                .flatten();
            self.set_expr_info(source_expr, target, origin);
            return true;
        }
        false
    }

    fn same_pointer_inner(&self, a: TypeId, b: TypeId) -> bool {
        match (self.res.types.kind(a), self.res.types.kind(b)) {
            (TypeKind::Pointer { inner: ia, .. }, TypeKind::Pointer { inner: ib, .. }) => ia == ib,
            _ => false,
        }
    }

    /// Returns true if a value of type `ty` can contain a pointer or slice (directly or via struct/array).
    fn type_may_hold_ref(&self, ty: TypeId) -> bool {
        self.type_may_hold_ref_rec(ty, 0)
    }

    fn type_may_hold_ref_rec(&self, ty: TypeId, depth: usize) -> bool {
        if depth > 32 {
            return false;
        }
        match self.res.types.kind(ty) {
            TypeKind::Pointer { .. } | TypeKind::Slice { .. } => true,
            TypeKind::Array { inner, .. } => self.type_may_hold_ref_rec(*inner, depth + 1),
            TypeKind::Struct(sid) => self
                .res
                .types
                .get_struct(*sid)
                .fields
                .iter()
                .any(|f| self.type_may_hold_ref_rec(f.ty, depth + 1)),
            _ => false,
        }
    }

    fn eval_const_bytes(&self, expr_id: ExprId) -> Option<u64> {
        match self.eval_const_expr(expr_id)? {
            ConstValue::MemSize(b) => Some(b),
            ConstValue::Int(v) if v >= 0 => u64::try_from(v).ok(),
            _ => None,
        }
    }

    fn eval_const_expr(&self, expr_id: ExprId) -> Option<ConstValue> {
        self.eval_const_expr_rec(expr_id, 0)
    }

    fn eval_const_expr_rec(&self, expr_id: ExprId, depth: usize) -> Option<ConstValue> {
        if depth > 64 {
            return None;
        }
        let expr = self.get_expr(expr_id)?;
        match expr.kind {
            ExprKind::IntLit(v) => Some(ConstValue::Int(v as i128)),
            ExprKind::FloatLit(v) => Some(ConstValue::Float(v)),
            ExprKind::MemSizeLit(v) => Some(ConstValue::MemSize(v)),
            ExprKind::BoolLit(b) => Some(ConstValue::Bool(b)),
            ExprKind::CharLit(c) => Some(ConstValue::Int(c as i128)),
            ExprKind::Ident(sym) => self.lookup_const(sym).cloned(),
            ExprKind::Unary { op, operand } => {
                let val = self.eval_const_expr_rec(operand, depth + 1)?;
                match (op, val) {
                    (UnaryOp::Neg, ConstValue::Int(v)) => Some(ConstValue::Int(v.checked_neg()?)),
                    (UnaryOp::Neg, ConstValue::Float(v)) => Some(ConstValue::Float(-v)),
                    (UnaryOp::Not, ConstValue::Bool(b)) => Some(ConstValue::Bool(!b)),
                    (UnaryOp::BitNot, ConstValue::Int(v)) => Some(ConstValue::Int(!v)),
                    _ => None,
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let l = self.eval_const_expr_rec(lhs, depth + 1)?;
                let r = self.eval_const_expr_rec(rhs, depth + 1)?;
                self.eval_const_binary(op, l, r)
            }
            ExprKind::Cast { expr: inner, .. } => self.eval_const_expr_rec(inner, depth + 1),
            _ => None,
        }
    }

    fn eval_const_binary(&self, op: BinOp, lhs: ConstValue, rhs: ConstValue) -> Option<ConstValue> {
        match (lhs, rhs) {
            (ConstValue::Int(a), ConstValue::Int(b)) => match op {
                BinOp::Add => Some(ConstValue::Int(a.checked_add(b)?)),
                BinOp::Sub => Some(ConstValue::Int(a.checked_sub(b)?)),
                BinOp::Mul => Some(ConstValue::Int(a.checked_mul(b)?)),
                BinOp::Div => {
                    if b == 0 {
                        None
                    } else {
                        Some(ConstValue::Int(a.checked_div(b)?))
                    }
                }
                BinOp::Mod => {
                    if b == 0 {
                        None
                    } else {
                        Some(ConstValue::Int(a.checked_rem(b)?))
                    }
                }
                BinOp::BitAnd => Some(ConstValue::Int(a & b)),
                BinOp::BitOr => Some(ConstValue::Int(a | b)),
                BinOp::BitXor => Some(ConstValue::Int(a ^ b)),
                BinOp::Shl => {
                    let sh = u32::try_from(b).ok()?;
                    if sh >= 128 {
                        None
                    } else {
                        Some(ConstValue::Int(a.wrapping_shl(sh)))
                    }
                }
                BinOp::Shr => {
                    let sh = u32::try_from(b).ok()?;
                    if sh >= 128 {
                        None
                    } else {
                        Some(ConstValue::Int(a.wrapping_shr(sh)))
                    }
                }
                BinOp::Eq => Some(ConstValue::Bool(a == b)),
                BinOp::Ne => Some(ConstValue::Bool(a != b)),
                BinOp::Lt => Some(ConstValue::Bool(a < b)),
                BinOp::Le => Some(ConstValue::Bool(a <= b)),
                BinOp::Gt => Some(ConstValue::Bool(a > b)),
                BinOp::Ge => Some(ConstValue::Bool(a >= b)),
                BinOp::And | BinOp::Or => None,
            },
            (ConstValue::MemSize(a), ConstValue::MemSize(b)) => match op {
                BinOp::Add => Some(ConstValue::MemSize(a.checked_add(b)?)),
                BinOp::Sub => Some(ConstValue::MemSize(a.checked_sub(b)?)),
                BinOp::Eq => Some(ConstValue::Bool(a == b)),
                BinOp::Ne => Some(ConstValue::Bool(a != b)),
                BinOp::Lt => Some(ConstValue::Bool(a < b)),
                BinOp::Le => Some(ConstValue::Bool(a <= b)),
                BinOp::Gt => Some(ConstValue::Bool(a > b)),
                BinOp::Ge => Some(ConstValue::Bool(a >= b)),
                _ => None,
            },
            (ConstValue::MemSize(a), ConstValue::Int(b)) => {
                let bu = u64::try_from(b).ok()?;
                match op {
                    BinOp::Add => Some(ConstValue::MemSize(a.checked_add(bu)?)),
                    BinOp::Sub => Some(ConstValue::MemSize(a.checked_sub(bu)?)),
                    BinOp::Mul => Some(ConstValue::MemSize(a.checked_mul(bu)?)),
                    BinOp::Div => Some(ConstValue::MemSize(a.checked_div(bu)?)),
                    _ => None,
                }
            }
            (ConstValue::Int(a), ConstValue::MemSize(b)) => {
                let au = u64::try_from(a).ok()?;
                match op {
                    BinOp::Add => Some(ConstValue::MemSize(au.checked_add(b)?)),
                    BinOp::Mul => Some(ConstValue::MemSize(au.checked_mul(b)?)),
                    _ => None,
                }
            }
            (ConstValue::Float(a), ConstValue::Float(b)) => match op {
                BinOp::Add => Some(ConstValue::Float(a + b)),
                BinOp::Sub => Some(ConstValue::Float(a - b)),
                BinOp::Mul => Some(ConstValue::Float(a * b)),
                BinOp::Div => Some(ConstValue::Float(a / b)),
                BinOp::Eq => Some(ConstValue::Bool(a == b)),
                BinOp::Ne => Some(ConstValue::Bool(a != b)),
                BinOp::Lt => Some(ConstValue::Bool(a < b)),
                BinOp::Le => Some(ConstValue::Bool(a <= b)),
                BinOp::Gt => Some(ConstValue::Bool(a > b)),
                BinOp::Ge => Some(ConstValue::Bool(a >= b)),
                _ => None,
            },
            (ConstValue::Bool(a), ConstValue::Bool(b)) => match op {
                BinOp::And => Some(ConstValue::Bool(a && b)),
                BinOp::Or => Some(ConstValue::Bool(a || b)),
                BinOp::Eq => Some(ConstValue::Bool(a == b)),
                BinOp::Ne => Some(ConstValue::Bool(a != b)),
                _ => None,
            },
            _ => None,
        }
    }

    fn pass3_verify_no_alloc(&mut self) {
        let fn_count = self.res.fns.len();
        let mut visited: Vec<bool> = Vec::new();
        let mut parent: Vec<Option<usize>> = Vec::new();
        let mut queue: VecDeque<usize> = VecDeque::new();

        for start in 0..fn_count {
            let Some(start_info) = self.res.fns.get(start) else {
                continue;
            };
            if !start_info.no_alloc {
                continue;
            }
            let start_name = self.sym_name(start_info.name);
            let start_span = start_info.no_alloc_span.unwrap_or(start_info.span);

            if start_info.allocates_directly {
                let span = start_info.alloc_span.unwrap_or(start_span);
                self.diags.error(
                    "E0402",
                    self.file_id,
                    span,
                    format!(
                        "function '{start_name}' is marked @no_alloc but allocates directly (call chain: {start_name})"
                    ),
                    Some(format!(
                        "remove arena allocation from '{start_name}' or remove @no_alloc"
                    )),
                );
                continue;
            }

            // BFS finds the shortest call chain to an allocating callee.
            if visited.is_empty() {
                visited.resize(fn_count, false);
                parent.resize(fn_count, None);
            } else {
                visited.fill(false);
                parent.fill(None);
                queue.clear();
            }
            visited[start] = true;
            queue.push_back(start);

            let mut found_target: Option<usize> = None;
            while let Some(u) = queue.pop_front() {
                let edges = self.call_graph.get(u).map(Vec::as_slice).unwrap_or(&[]);
                for &(callee_id, _) in edges {
                    let v = callee_id.0 as usize;
                    if v >= fn_count || visited[v] {
                        continue;
                    }
                    visited[v] = true;
                    parent[v] = Some(u);
                    if self
                        .res
                        .fns
                        .get(v)
                        .map(|f| f.allocates_directly)
                        .unwrap_or(false)
                    {
                        found_target = Some(v);
                        break;
                    }
                    queue.push_back(v);
                }
                if found_target.is_some() {
                    break;
                }
            }

            if let Some(target) = found_target {
                let mut chain_ids = Vec::new();
                let mut cur = Some(target);
                let mut guard = 0usize;
                while let Some(idx) = cur {
                    chain_ids.push(idx);
                    if idx == start || guard > fn_count {
                        break;
                    }
                    guard += 1;
                    cur = parent[idx];
                }
                chain_ids.reverse();
                let chain_str = chain_ids
                    .iter()
                    .filter_map(|&idx| self.res.fns.get(idx))
                    .map(|f| self.sym_name(f.name))
                    .collect::<Vec<_>>()
                    .join(" -> ");
                let target_name = self
                    .res
                    .fns
                    .get(target)
                    .map(|f| self.sym_name(f.name))
                    .unwrap_or("<fn>");

                self.diags.error(
                    "E0402",
                    self.file_id,
                    start_span,
                    format!(
                        "function '{start_name}' is marked @no_alloc but allocates via call chain: {chain_str}"
                    ),
                    Some(format!(
                        "remove allocation in '{target_name}' or remove @no_alloc from '{start_name}'"
                    )),
                );
            }
        }
    }

    fn pass4_verify_max_mem(&mut self) {
        let fn_count = self.res.fns.len();
        for fn_idx in 0..fn_count {
            let Some(info) = self.res.fns.get(fn_idx) else {
                continue;
            };
            let Some((limit, attr_span)) = info.max_mem else {
                continue;
            };
            let used = self.res.fn_mem_usage.get(fn_idx).copied().unwrap_or(0);
            if used > limit {
                let fn_name = self.sym_name(info.name);
                self.diags.error(
                    "E0403",
                    self.file_id,
                    attr_span,
                    format!(
                        "function '{fn_name}' exceeds @max_mem budget: used {used} bytes, limit {limit} bytes"
                    ),
                    Some(format!(
                        "reduce stack/arena allocations by at least {} bytes or increase @max_mem",
                        used.saturating_sub(limit)
                    )),
                );
            }
        }
    }
}
