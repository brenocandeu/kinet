//! C99 code generator and embedded `kinet_rt.h` runtime.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::ast::{
    AssignOp, Ast, BinOp, ExprId, ExprKind, IdRange, ItemKind, PrimType, StmtId, StmtKind,
    TypeNodeId, TypeNodeKind, UnaryOp,
};
use crate::interner::{Interner, SymbolId};
use crate::sema::{ConstValue, SemaResult};
use crate::source::{SourceMap, Span};
use crate::types::{StructId, StructInfo, TypeId, TypeKind};

/// Non-freestanding arenas <= 64KB live on the stack; larger ones use a single heap block.
const STACK_ARENA_MAX_BYTES: u64 = 65_536;

/// Caps AST/type recursion depth to prevent stack overflow.
const MAX_CODEGEN_DEPTH: u32 = 256;

#[derive(Copy, Clone, Debug, Default)]
pub struct CodegenOptions {
    pub freestanding: bool,
    pub emit_line_directives: bool,
}

/// Emits strict C99 source with the embedded `kinet_rt.h` prelude.
pub fn generate_c(
    ast: &Ast,
    sema: &SemaResult,
    interner: &Interner,
    sources: &SourceMap,
    opts: CodegenOptions,
) -> String {
    let mut cg = CCodegen::new(ast, sema, interner, sources, opts);
    cg.emit_program();
    cg.out
}

#[derive(Clone, Debug)]
struct ActiveArena {
    kinet_sym: SymbolId,
    c_name: String,
    loop_depth: u32,
}

#[derive(Clone, Debug)]
struct ExternFnMeta {
    name: String,
    params: Vec<TypeId>,
    is_variadic: bool,
}

struct CCodegen<'a> {
    ast: &'a Ast,
    sema: &'a SemaResult,
    interner: &'a Interner,
    sources: &'a SourceMap,
    opts: CodegenOptions,
    out: String,
    indent: usize,
    temp_counter: u32,
    arena_buf_counter: u32,
    arena_var_counter: u32,
    loop_depth: u32,
    stmt_depth: u32,
    expr_depth: Cell<u32>,
    type_depth: Cell<u32>,
    active_arenas: Vec<ActiveArena>,
    current_fn_ret: TypeId,
    current_fn_is_main: bool,
    last_emitted_line: u32,
    escaped_file_name: String,
    extern_fns: HashMap<SymbolId, ExternFnMeta>,
    regular_slices: Vec<(String, TypeId)>,
    used_idents_scratch: HashSet<SymbolId>,
}

impl<'a> CCodegen<'a> {
    fn new(
        ast: &'a Ast,
        sema: &'a SemaResult,
        interner: &'a Interner,
        sources: &'a SourceMap,
        opts: CodegenOptions,
    ) -> Self {
        let raw_name = sources.file_name(ast.file_id);
        let escaped_file_name = escape_c_string(raw_name);
        let est_cap = (ast.exprs.len() * 24 + ast.stmts.len() * 48).max(8192);
        Self {
            ast,
            sema,
            interner,
            sources,
            opts,
            out: String::with_capacity(est_cap),
            indent: 0,
            temp_counter: 0,
            arena_buf_counter: 0,
            arena_var_counter: 0,
            loop_depth: 0,
            stmt_depth: 0,
            expr_depth: Cell::new(0),
            type_depth: Cell::new(0),
            active_arenas: Vec::new(),
            current_fn_ret: TypeId::VOID,
            current_fn_is_main: false,
            last_emitted_line: 0,
            escaped_file_name,
            extern_fns: HashMap::new(),
            regular_slices: Vec::new(),
            used_idents_scratch: HashSet::new(),
        }
    }

    fn lookup_active_arena(&self, sym: SymbolId) -> Option<&str> {
        self.active_arenas
            .iter()
            .rev()
            .find(|a| a.kinet_sym == sym)
            .map(|a| a.c_name.as_str())
    }

    fn emit_program(&mut self) {
        self.collect_extern_fns();
        self.collect_regular_slices();

        self.emit_runtime_header();
        // Forward-declare structs first so slice typedefs can reference them by pointer.
        self.emit_struct_forward_decls();
        self.emit_soa_slice_typedefs();
        self.emit_regular_slice_typedefs();
        self.emit_struct_definitions();
        // Slice allocators/accessors require complete struct layouts for sizeof().
        self.emit_soa_slice_helpers();
        self.emit_regular_slice_helpers();
        self.emit_extern_fn_decls();
        self.emit_global_consts();
        self.emit_fn_prototypes();
        self.emit_fn_definitions();
    }

    fn collect_extern_fns(&mut self) {
        for fn_info in &self.sema.fns {
            if fn_info.is_extern {
                let name = self.interner.resolve(fn_info.name).to_string();
                let params = fn_info.params.iter().map(|&(_, ty)| ty).collect();
                self.extern_fns.insert(
                    fn_info.name,
                    ExternFnMeta {
                        name,
                        params,
                        is_variadic: fn_info.is_variadic,
                    },
                );
            }
        }
        // Fallback for ExternFn items absent from sema.fns (e.g. error ASTs).
        for &item_id in &self.ast.top_items {
            if let Some(item) = self.ast.items.get(item_id.0 as usize) {
                if let ItemKind::ExternFn {
                    name,
                    params,
                    is_variadic,
                    ..
                } = item.kind
                {
                    if !self.extern_fns.contains_key(&name) {
                        let resolved_params = self
                            .params_slice(params)
                            .iter()
                            .map(|p| self.resolve_type_node(p.ty))
                            .collect();
                        self.extern_fns.insert(
                            name,
                            ExternFnMeta {
                                name: self.interner.resolve(name).to_string(),
                                params: resolved_params,
                                is_variadic,
                            },
                        );
                    }
                }
            }
        }
    }

    fn collect_regular_slices(&mut self) {
        let mut visited_types: HashSet<TypeId> = HashSet::new();
        let mut seen_mangled: HashSet<String> = HashSet::new();
        let mut ordered: Vec<(String, TypeId)> = Vec::new();

        for s in self.sema.types.structs() {
            for f in &s.fields {
                self.visit_type_for_slices(
                    f.ty,
                    &mut visited_types,
                    &mut seen_mangled,
                    &mut ordered,
                );
            }
        }
        for f in &self.sema.fns {
            for &(_, pty) in &f.params {
                self.visit_type_for_slices(
                    pty,
                    &mut visited_types,
                    &mut seen_mangled,
                    &mut ordered,
                );
            }
            self.visit_type_for_slices(
                f.ret_type,
                &mut visited_types,
                &mut seen_mangled,
                &mut ordered,
            );
        }
        for &ty in &self.sema.stmt_var_types {
            self.visit_type_for_slices(ty, &mut visited_types, &mut seen_mangled, &mut ordered);
        }
        for &ty in &self.sema.expr_types {
            self.visit_type_for_slices(ty, &mut visited_types, &mut seen_mangled, &mut ordered);
        }

        self.regular_slices = ordered;
    }

    fn visit_type_for_slices(
        &self,
        ty: TypeId,
        visited: &mut HashSet<TypeId>,
        seen_mangled: &mut HashSet<String>,
        out: &mut Vec<(String, TypeId)>,
    ) {
        self.visit_type_for_slices_rec(ty, visited, seen_mangled, out, 0);
    }

    fn visit_type_for_slices_rec(
        &self,
        ty: TypeId,
        visited: &mut HashSet<TypeId>,
        seen_mangled: &mut HashSet<String>,
        out: &mut Vec<(String, TypeId)>,
        depth: u32,
    ) {
        if depth >= MAX_CODEGEN_DEPTH || !visited.insert(ty) {
            return;
        }
        match self.sema.types.kind(ty) {
            TypeKind::Pointer { inner, .. } | TypeKind::Array { inner, .. } => {
                self.visit_type_for_slices_rec(*inner, visited, seen_mangled, out, depth + 1);
            }
            TypeKind::Slice { inner } => {
                self.visit_type_for_slices_rec(*inner, visited, seen_mangled, out, depth + 1);
                if self.sema.types.is_soa_slice(ty).is_none() {
                    let mangled = self.mangle_type(*inner);
                    if seen_mangled.insert(mangled.clone()) {
                        out.push((mangled, *inner));
                    }
                }
            }
            TypeKind::Fn { params, ret, .. } => {
                for &p in params {
                    self.visit_type_for_slices_rec(p, visited, seen_mangled, out, depth + 1);
                }
                self.visit_type_for_slices_rec(*ret, visited, seen_mangled, out, depth + 1);
            }
            _ => {}
        }
    }

    fn emit_runtime_header(&mut self) {
        self.out
            .push_str("/* Generated by kinetc (Kinet v0.1 -> strict C99) */\n");
        self.out.push_str("/* === kinet_rt.h (embedded) === */\n");
        self.out.push_str("#include <stdint.h>\n");
        self.out.push_str("#include <stddef.h>\n");
        self.out.push_str("#include <stdbool.h>\n");
        if !self.opts.freestanding {
            self.out.push_str("#include <stdlib.h>\n");
            self.out.push_str("#include <string.h>\n");
        }
        self.out.push('\n');

        self.out
            .push_str("#if defined(__GNUC__) || defined(__clang__)\n");
        self.out
            .push_str("#define KINET_PACKED __attribute__((packed))\n");
        self.out
            .push_str("#define KINET_MAYBE_UNUSED __attribute__((unused))\n");
        self.out.push_str("#else\n");
        self.out.push_str("#define KINET_PACKED\n");
        self.out.push_str("#define KINET_MAYBE_UNUSED\n");
        self.out.push_str("#endif\n\n");

        self.out.push_str(
            "typedef struct {\n\
             \x20   uint8_t* base;\n\
             \x20   size_t cap;\n\
             \x20   size_t offset;\n\
             \x20   bool heap_backed;\n\
             } KinetArena;\n\n",
        );

        self.out.push_str(
            "static inline void* kinet_arena_alloc(KinetArena* a, size_t size, size_t align) {\n\
             \x20   size_t eff_align = (align < 8u) ? 8u : align;\n\
             \x20   size_t rem = a->offset % eff_align;\n\
             \x20   size_t aligned = (rem == 0u) ? a->offset : (a->offset + (eff_align - rem));\n\
             \x20   if (aligned < a->offset || aligned > a->cap || size > (a->cap - aligned)) {\n\
             \x20       return NULL;\n\
             \x20   }\n\
             \x20   a->offset = aligned + size;\n\
             \x20   return (void*)(a->base + aligned);\n\
             }\n\n",
        );

        self.out.push_str(
            "static inline KinetArena kinet_arena_init_stack(uint8_t* buf, size_t cap) {\n\
             \x20   KinetArena a;\n\
             \x20   a.base = buf;\n\
             \x20   a.cap = cap;\n\
             \x20   a.offset = 0u;\n\
             \x20   a.heap_backed = false;\n\
             \x20   return a;\n\
             }\n\n",
        );

        if !self.opts.freestanding {
            self.out.push_str(
                "static inline KinetArena kinet_arena_init_heap(size_t cap) {\n\
                 \x20   KinetArena a;\n\
                 \x20   a.base = (uint8_t*)malloc(cap);\n\
                 \x20   a.cap = (a.base != NULL) ? cap : 0u;\n\
                 \x20   a.offset = 0u;\n\
                 \x20   a.heap_backed = (a.base != NULL);\n\
                 \x20   return a;\n\
                 }\n\n",
            );
            self.out.push_str(
                "static inline void kinet_arena_destroy(KinetArena* a) {\n\
                 \x20   if (a->heap_backed && a->base != NULL) {\n\
                 \x20       free(a->base);\n\
                 \x20   }\n\
                 \x20   a->base = NULL;\n\
                 \x20   a->cap = 0u;\n\
                 \x20   a->offset = 0u;\n\
                 \x20   a->heap_backed = false;\n\
                 }\n\n",
            );
        } else {
            self.out.push_str(
                "static inline void kinet_arena_destroy(KinetArena* a) {\n\
                 \x20   (void)a;\n\
                 }\n\n",
            );
        }

        self.out.push_str("/* === End kinet_rt.h === */\n\n");
    }

    fn emit_struct_forward_decls(&mut self) {
        let structs = self.sema.types.structs();
        if structs.is_empty() {
            return;
        }
        for s in structs {
            let cname = c_ident(self.interner.resolve(s.name));
            let _ = writeln!(self.out, "typedef struct {cname} {cname};");
        }
        self.out.push('\n');
    }

    fn emit_soa_slice_typedefs(&mut self) {
        for s in self.sema.types.structs() {
            if !s.is_soa {
                continue;
            }
            let sname = c_ident(self.interner.resolve(s.name));
            self.out.push_str("typedef struct {\n");
            self.out.push_str("    size_t len;\n");
            for f in &s.fields {
                let fname = c_ident(self.interner.resolve(f.name));
                let decl = self.format_c_ptr_decl(f.ty, &fname);
                let _ = writeln!(self.out, "    {decl};");
            }
            let _ = writeln!(self.out, "}} KinetSoA_{sname};\n");
        }
    }

    fn emit_regular_slice_typedefs(&mut self) {
        if self.regular_slices.is_empty() {
            return;
        }
        let slices = std::mem::take(&mut self.regular_slices);
        for (mangled, inner) in &slices {
            let ptr_decl = self.format_c_ptr_decl(*inner, "ptr");
            self.out.push_str("typedef struct {\n");
            let _ = writeln!(self.out, "    {ptr_decl};");
            self.out.push_str("    size_t len;\n");
            let _ = writeln!(self.out, "}} KinetSlice_{mangled};\n");
        }
        self.regular_slices = slices;
    }

    fn emit_struct_definitions(&mut self) {
        let structs = self.sema.types.structs();
        if structs.is_empty() {
            return;
        }
        let order = self.topological_struct_order(structs);
        for sid in order {
            let Some(s) = structs.get(sid.0 as usize) else {
                continue;
            };
            let cname = c_ident(self.interner.resolve(s.name));
            let _ = writeln!(self.out, "struct {cname} {{");
            if s.fields.is_empty() {
                self.out.push_str("    uint8_t _kinet_empty;\n");
            } else {
                for f in &s.fields {
                    let fname = c_ident(self.interner.resolve(f.name));
                    let decl = self.format_c_declarator(f.ty, &fname);
                    let _ = writeln!(self.out, "    {decl};");
                }
            }
            if s.is_packed {
                self.out.push_str("} KINET_PACKED;\n\n");
            } else {
                self.out.push_str("};\n\n");
            }
        }
    }

    fn topological_struct_order(&self, structs: &[StructInfo]) -> Vec<StructId> {
        let n = structs.len();
        let mut state = vec![0u8; n]; // 0 = unvisited, 1 = visiting, 2 = done
        let mut order = Vec::with_capacity(n);

        for i in 0..n {
            if state[i] == 0 {
                self.topo_visit_struct(StructId(i as u32), structs, &mut state, &mut order);
            }
        }
        order
    }

    fn topo_visit_struct(
        &self,
        sid: StructId,
        structs: &[StructInfo],
        state: &mut [u8],
        order: &mut Vec<StructId>,
    ) {
        let idx = sid.0 as usize;
        if idx >= state.len() || state[idx] != 0 {
            return;
        }
        state[idx] = 1;
        if let Some(info) = structs.get(idx) {
            for f in &info.fields {
                if let Some(dep) = self.value_struct_dep(f.ty) {
                    self.topo_visit_struct(dep, structs, state, order);
                }
            }
        }
        state[idx] = 2;
        order.push(sid);
    }

    fn value_struct_dep(&self, ty: TypeId) -> Option<StructId> {
        let mut cur = ty;
        let mut guard = 0u32;
        while guard < MAX_CODEGEN_DEPTH {
            guard += 1;
            match self.sema.types.kind(cur) {
                TypeKind::Struct(sid) => return Some(*sid),
                TypeKind::Array { inner, .. } => cur = *inner,
                _ => return None,
            }
        }
        None
    }

    /// Copies `src` to `dst`, unrolling fixed arrays into loops (freestanding-safe, no memcpy).
    fn emit_copy_value(&mut self, ty: TypeId, dst: &str, src: &str, loop_depth: u32) {
        if loop_depth >= MAX_CODEGEN_DEPTH {
            return;
        }
        let array_info = match self.sema.types.kind(ty) {
            TypeKind::Array { len, inner } => Some((*len, *inner)),
            _ => None,
        };
        match array_info {
            Some((len, inner)) => {
                if len == 0 {
                    return;
                }
                let idx_var = format!("_k_i{loop_depth}");
                let bound = if len <= u32::MAX as u64 {
                    format!("(size_t){len}u")
                } else {
                    format!("(size_t){len}ULL")
                };
                self.write_indent();
                let _ = writeln!(
                    self.out,
                    "for (size_t {idx_var} = 0u; {idx_var} < {bound}; ++{idx_var}) {{"
                );
                self.indent += 1;
                let next_dst = format!("({dst})[{idx_var}]");
                let next_src = format!("({src})[{idx_var}]");
                self.emit_copy_value(inner, &next_dst, &next_src, loop_depth + 1);
                self.indent = self.indent.saturating_sub(1);
                self.write_indent();
                self.out.push_str("}\n");
            }
            None => {
                self.write_indent();
                let _ = writeln!(self.out, "{dst} = {src};");
            }
        }
    }

    fn emit_soa_slice_helpers(&mut self) {
        let structs_len = self.sema.types.structs().len();
        for sid_idx in 0..structs_len {
            let (sname, fields) = {
                let Some(s) = self.sema.types.structs().get(sid_idx) else {
                    continue;
                };
                if !s.is_soa {
                    continue;
                }
                let sname = c_ident(self.interner.resolve(s.name));
                let fields: Vec<(Cow<'a, str>, TypeId)> = s
                    .fields
                    .iter()
                    .map(|f| (c_ident(self.interner.resolve(f.name)), f.ty))
                    .collect();
                (sname, fields)
            };
            // 16-byte aligned per-field allocation for SIMD.
            let _ = writeln!(
                self.out,
                "static inline KinetSoA_{sname} kinet_soa_alloc_{sname}(KinetArena* a, size_t n) {{"
            );
            let _ = writeln!(self.out, "    KinetSoA_{sname} res;");
            self.out.push_str("    res.len = n;\n");
            if fields.is_empty() {
                self.out.push_str("    (void)a;\n");
            } else {
                for (fname, fty_id) in &fields {
                    let fty = self.format_c_type(*fty_id);
                    let fptr = self.format_c_ptr_type(*fty_id);
                    let _ = writeln!(
                        self.out,
                        "    res.{fname} = ({fptr})kinet_arena_alloc(a, n * sizeof({fty}), 16u);"
                    );
                }
                self.out.push_str("    if (n > 0u && (");
                for (i, (fname, _)) in fields.iter().enumerate() {
                    if i > 0 {
                        self.out.push_str(" || ");
                    }
                    let _ = write!(self.out, "res.{fname} == NULL");
                }
                self.out.push_str(")) {\n");
                self.out.push_str("        res.len = 0u;\n");
                self.out.push_str("    }\n");
            }
            self.out.push_str("    return res;\n");
            self.out.push_str("}\n\n");

            let _ = writeln!(
                self.out,
                "static inline {sname} kinet_soa_get_{sname}(KinetSoA_{sname} s, size_t idx) {{"
            );
            let _ = writeln!(self.out, "    {sname} _res;");
            if fields.is_empty() {
                self.out
                    .push_str("    (void)s;\n    (void)idx;\n    _res._kinet_empty = 0u;\n");
            } else {
                self.indent = 1;
                for (fname, fty_id) in &fields {
                    let dst = format!("_res.{fname}");
                    let src = format!("s.{fname}[idx]");
                    self.emit_copy_value(*fty_id, &dst, &src, 0);
                }
                self.indent = 0;
            }
            self.out.push_str("    return _res;\n");
            self.out.push_str("}\n\n");

            let _ = writeln!(
                self.out,
                "static inline void kinet_soa_set_{sname}(KinetSoA_{sname} s, size_t idx, {sname} val) {{"
            );
            if fields.is_empty() {
                self.out
                    .push_str("    (void)s;\n    (void)idx;\n    (void)val;\n");
            } else {
                self.indent = 1;
                for (fname, fty_id) in &fields {
                    let dst = format!("s.{fname}[idx]");
                    let src = format!("val.{fname}");
                    self.emit_copy_value(*fty_id, &dst, &src, 0);
                }
                self.indent = 0;
            }
            self.out.push_str("}\n\n");
        }
    }

    fn emit_regular_slice_helpers(&mut self) {
        if self.regular_slices.is_empty() {
            return;
        }
        let slices = std::mem::take(&mut self.regular_slices);
        for (mangled, inner) in &slices {
            let elem_ty = self.format_c_type(*inner);
            let ptr_ty = self.format_c_ptr_type(*inner);
            let _ = writeln!(
                self.out,
                "static inline KinetSlice_{mangled} kinet_slice_alloc_{mangled}(KinetArena* a, size_t n) {{"
            );
            let _ = writeln!(self.out, "    KinetSlice_{mangled} res;");
            let _ = writeln!(
                self.out,
                "    res.ptr = ({ptr_ty})kinet_arena_alloc(a, n * sizeof({elem_ty}), 16u);"
            );
            self.out
                .push_str("    res.len = (res.ptr != NULL) ? n : 0u;\n");
            self.out.push_str("    return res;\n");
            self.out.push_str("}\n\n");
        }
        self.regular_slices = slices;
    }

    fn emit_extern_fn_decls(&mut self) {
        let mut any = false;
        for &item_id in &self.ast.top_items {
            let Some(item) = self.ast.items.get(item_id.0 as usize) else {
                continue;
            };
            let ItemKind::ExternFn {
                name,
                params,
                ret_type,
                is_variadic,
                ..
            } = item.kind
            else {
                continue;
            };
            any = true;
            let fn_name = self.interner.resolve(name);
            let ret_ty = self
                .sema
                .fn_by_name
                .get(&name)
                .and_then(|fid| self.sema.fns.get(fid.0 as usize))
                .map(|f| f.ret_type)
                .unwrap_or_else(|| {
                    ret_type
                        .map(|rt| self.resolve_type_node(rt))
                        .unwrap_or(TypeId::VOID)
                });

            let c_ret = extern_c_ret_override(fn_name, ret_ty)
                .map(|s| s.to_string())
                .unwrap_or_else(|| self.format_c_type(ret_ty));

            let mut decl_line = format!("extern {c_ret} {fn_name}(");

            let param_slice = self.params_slice(params);
            let sema_params = self
                .sema
                .fn_by_name
                .get(&name)
                .and_then(|fid| self.sema.fns.get(fid.0 as usize))
                .map(|f| f.params.as_slice());

            if param_slice.is_empty() && !is_variadic {
                decl_line.push_str("void");
            } else {
                for (i, p) in param_slice.iter().enumerate() {
                    if i > 0 {
                        decl_line.push_str(", ");
                    }
                    let pty = sema_params
                        .and_then(|sp| sp.get(i).map(|&(_, ty)| ty))
                        .unwrap_or_else(|| self.resolve_type_node(p.ty));
                    let pname = c_ident(self.interner.resolve(p.name));
                    if let Some(override_ty) = extern_c_param_override(fn_name, i, pty) {
                        let _ = write!(decl_line, "{override_ty} {pname}");
                    } else {
                        let decl = self.format_c_declarator(pty, &pname);
                        decl_line.push_str(&decl);
                    }
                }
                if is_variadic {
                    if !param_slice.is_empty() {
                        decl_line.push_str(", ");
                    }
                    decl_line.push_str("...");
                }
            }
            decl_line.push_str(");\n");
            self.out.push_str(&decl_line);
        }
        if any {
            self.out.push('\n');
        }
    }

    fn emit_global_consts(&mut self) {
        let mut any = false;
        for &item_id in &self.ast.top_items {
            let Some(item) = self.ast.items.get(item_id.0 as usize) else {
                continue;
            };
            let ItemKind::Const { name, ty, value } = item.kind else {
                continue;
            };
            any = true;
            let cname = c_ident(self.interner.resolve(name));
            let val_ty = ty
                .map(|t| self.resolve_type_node(t))
                .filter(|&t| t != TypeId::ERROR)
                .unwrap_or_else(|| self.sema.expr_type(value));
            let decl = self.format_c_declarator(val_ty, &cname);
            let val_str = if let Some(cv) = self.sema.const_values.get(&name) {
                format_const_value(cv, val_ty)
            } else {
                self.format_expr(value)
            };
            let _ = writeln!(
                self.out,
                "static KINET_MAYBE_UNUSED const {decl} = {val_str};"
            );
        }
        if any {
            self.out.push('\n');
        }
    }

    fn emit_fn_prototypes(&mut self) {
        let mut any = false;
        for &item_id in &self.ast.top_items {
            let Some(item) = self.ast.items.get(item_id.0 as usize) else {
                continue;
            };
            let ItemKind::Fn {
                name,
                params,
                ret_type,
                ..
            } = item.kind
            else {
                continue;
            };
            let raw_name = self.interner.resolve(name);
            if raw_name == "main" {
                continue;
            }
            any = true;
            let mut out = std::mem::take(&mut self.out);
            self.write_fn_signature(name, params, ret_type, &mut out);
            out.push_str(";\n");
            self.out = out;
        }
        if any {
            self.out.push('\n');
        }
    }

    fn emit_fn_definitions(&mut self) {
        for &item_id in &self.ast.top_items {
            let Some(item) = self.ast.items.get(item_id.0 as usize) else {
                continue;
            };
            let ItemKind::Fn {
                name,
                params,
                ret_type,
                body,
                ..
            } = item.kind
            else {
                continue;
            };
            self.emit_fn_def(item.span, name, params, ret_type, body);
        }
    }

    fn emit_fn_def(
        &mut self,
        span: Span,
        name: SymbolId,
        params: IdRange,
        ret_type: Option<TypeNodeId>,
        body: StmtId,
    ) {
        self.emit_line_directive(span);

        let raw_name = self.interner.resolve(name);
        let is_main = raw_name == "main";
        let resolved_ret = self
            .sema
            .fn_by_name
            .get(&name)
            .and_then(|fid| self.sema.fns.get(fid.0 as usize))
            .map(|f| f.ret_type)
            .unwrap_or_else(|| {
                ret_type
                    .map(|rt| self.resolve_type_node(rt))
                    .unwrap_or(TypeId::VOID)
            });

        self.current_fn_ret = resolved_ret;
        self.current_fn_is_main = is_main;
        self.active_arenas.clear();
        self.loop_depth = 0;

        let mut out = std::mem::take(&mut self.out);
        self.write_fn_signature(name, params, ret_type, &mut out);
        out.push_str(" {\n");
        self.out = out;
        self.indent = 1;

        // Silence -Wunused-parameter for unreferenced params.
        let param_slice = self.params_slice(params);
        if !param_slice.is_empty() {
            let mut used_idents = std::mem::take(&mut self.used_idents_scratch);
            used_idents.clear();
            self.collect_used_idents_in_stmt(body, &mut used_idents);
            for p in param_slice {
                if !used_idents.contains(&p.name) {
                    let pname = c_ident(self.interner.resolve(p.name));
                    self.write_indent();
                    let _ = writeln!(self.out, "(void){pname};");
                }
            }
            self.used_idents_scratch = used_idents;
        }

        // Inline top-level block to avoid a redundant nested `{ ... }`.
        if let Some(body_stmt) = self.ast.stmts.get(body.0 as usize) {
            if let StmtKind::Block { stmts } = body_stmt.kind {
                for &sid in self.extra_stmts_slice(stmts) {
                    self.emit_stmt(sid);
                }
            } else {
                self.emit_stmt(body);
            }
        }

        self.indent = 0;
        self.out.push_str("}\n\n");
    }

    fn write_fn_signature(
        &self,
        name: SymbolId,
        params: IdRange,
        ret_type: Option<TypeNodeId>,
        out: &mut String,
    ) {
        let raw_name = self.interner.resolve(name);
        let param_slice = self.params_slice(params);

        let sema_fn = self
            .sema
            .fn_by_name
            .get(&name)
            .and_then(|fid| self.sema.fns.get(fid.0 as usize));

        let ret_ty = sema_fn.map(|f| f.ret_type).unwrap_or_else(|| {
            ret_type
                .map(|rt| self.resolve_type_node(rt))
                .unwrap_or(TypeId::VOID)
        });

        if raw_name == "main" && (ret_ty == TypeId::I32 || ret_ty == TypeId::VOID) {
            out.push_str("int");
        } else {
            self.write_c_type(ret_ty, out);
        }
        out.push(' ');
        if raw_name == "main" {
            out.push_str("main");
        } else {
            write_c_ident(raw_name, out);
        }
        out.push('(');
        if param_slice.is_empty() {
            out.push_str("void");
        } else {
            for (i, p) in param_slice.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let pty = sema_fn
                    .and_then(|f| f.params.get(i).map(|&(_, ty)| ty))
                    .unwrap_or_else(|| self.resolve_type_node(p.ty));
                let pname = c_ident(self.interner.resolve(p.name));
                self.write_c_declarator(pty, &pname, out);
            }
        }
        out.push(')');
    }

    fn emit_stmt(&mut self, id: StmtId) {
        if self.stmt_depth >= MAX_CODEGEN_DEPTH {
            self.write_indent();
            self.out.push_str("/* max codegen depth exceeded */\n");
            return;
        }
        self.stmt_depth += 1;
        self.emit_stmt_inner(id);
        self.stmt_depth -= 1;
    }

    fn emit_stmt_inner(&mut self, id: StmtId) {
        let Some(stmt) = self.ast.stmts.get(id.0 as usize) else {
            return;
        };
        let span = stmt.span;

        match stmt.kind {
            StmtKind::Block { stmts } => {
                self.write_indent();
                self.out.push_str("{\n");
                self.indent += 1;
                for &sid in self.extra_stmts_slice(stmts) {
                    self.emit_stmt(sid);
                }
                self.indent = self.indent.saturating_sub(1);
                self.write_indent();
                self.out.push_str("}\n");
            }
            StmtKind::VarDecl { name, ty, init } => {
                self.emit_line_directive(span);
                self.emit_local_var_or_const(id, false, name, ty, init);
            }
            StmtKind::ConstDecl { name, ty, init } => {
                self.emit_line_directive(span);
                self.emit_local_var_or_const(id, true, name, ty, init);
            }
            StmtKind::Arena { name, size, body } => {
                self.emit_line_directive(span);
                let raw_arena = self.interner.resolve(name);
                let safe_arena = if raw_arena.is_empty() {
                    "anon"
                } else {
                    raw_arena
                };
                let arena_uid = self.arena_var_counter;
                self.arena_var_counter = self.arena_var_counter.wrapping_add(1);
                let arena_cname = format!("_kinet_arena_{safe_arena}_{arena_uid}");
                let cap = self.resolve_arena_capacity(id, size);

                self.write_indent();
                self.out.push_str("{\n");
                self.indent += 1;

                if cap > 0 {
                    if self.opts.freestanding || cap <= STACK_ARENA_MAX_BYTES {
                        let buf_id = self.arena_buf_counter;
                        self.arena_buf_counter = self.arena_buf_counter.wrapping_add(1);
                        self.write_indent();
                        let _ = writeln!(self.out, "uint8_t _kinet_arena_buf_{buf_id}[{cap}u];");
                        self.write_indent();
                        let _ = writeln!(
                            self.out,
                            "KinetArena {arena_cname} = kinet_arena_init_stack(_kinet_arena_buf_{buf_id}, (size_t){cap}u);"
                        );
                    } else {
                        self.write_indent();
                        let _ = writeln!(
                            self.out,
                            "KinetArena {arena_cname} = kinet_arena_init_heap((size_t){cap}ULL);"
                        );
                    }
                } else if self.opts.freestanding {
                    let buf_id = self.arena_buf_counter;
                    self.arena_buf_counter = self.arena_buf_counter.wrapping_add(1);
                    self.write_indent();
                    let _ = writeln!(self.out, "uint8_t _kinet_arena_buf_{buf_id}[1];");
                    self.write_indent();
                    let _ = writeln!(
                        self.out,
                        "KinetArena {arena_cname} = kinet_arena_init_stack(_kinet_arena_buf_{buf_id}, 0u);"
                    );
                } else {
                    self.write_indent();
                    let _ = write!(
                        self.out,
                        "KinetArena {arena_cname} = kinet_arena_init_heap((size_t)("
                    );
                    self.emit_expr(size);
                    self.out.push_str("));\n");
                }

                self.active_arenas.push(ActiveArena {
                    kinet_sym: name,
                    c_name: arena_cname.clone(),
                    loop_depth: self.loop_depth,
                });

                let body_terminates = self.stmt_always_terminates(body);
                if let Some(body_stmt) = self.ast.stmts.get(body.0 as usize) {
                    if let StmtKind::Block { stmts } = body_stmt.kind {
                        for &sid in self.extra_stmts_slice(stmts) {
                            self.emit_stmt(sid);
                        }
                    } else {
                        self.emit_stmt(body);
                    }
                }

                self.active_arenas.pop();

                if !body_terminates {
                    self.write_indent();
                    let _ = writeln!(self.out, "kinet_arena_destroy(&{arena_cname});");
                }

                self.indent = self.indent.saturating_sub(1);
                self.write_indent();
                self.out.push_str("}\n");
            }
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.emit_line_directive(span);
                self.write_indent();
                self.out.push_str("if (");
                self.emit_expr(cond);
                self.out.push_str(") ");
                self.emit_branch_body(then_branch);
                if let Some(eb) = else_branch {
                    self.emit_else_branch(eb);
                } else {
                    self.out.push('\n');
                }
            }
            StmtKind::While { cond, body } => {
                self.emit_line_directive(span);
                self.write_indent();
                self.out.push_str("while (");
                self.emit_expr(cond);
                self.out.push_str(") ");
                self.loop_depth += 1;
                self.emit_branch_body(body);
                self.loop_depth = self.loop_depth.saturating_sub(1);
                self.out.push('\n');
            }
            StmtKind::For {
                init,
                cond,
                step,
                body,
            } => {
                self.emit_line_directive(span);
                self.write_indent();
                self.out.push_str("for (");
                if let Some(i) = init {
                    self.emit_for_init(i);
                }
                self.out.push_str("; ");
                if let Some(c) = cond {
                    self.emit_expr(c);
                }
                self.out.push_str("; ");
                if let Some(s) = step {
                    self.emit_expr(s);
                }
                self.out.push_str(") ");
                self.loop_depth += 1;
                self.emit_branch_body(body);
                self.loop_depth = self.loop_depth.saturating_sub(1);
                self.out.push('\n');
            }
            StmtKind::Return { value } => {
                self.emit_line_directive(span);
                if self.active_arenas.is_empty() {
                    self.write_indent();
                    if let Some(v) = value {
                        self.out.push_str("return ");
                        self.emit_expr(v);
                        self.out.push_str(";\n");
                    } else {
                        self.out.push_str("return;\n");
                    }
                } else {
                    self.write_indent();
                    self.out.push_str("{\n");
                    self.indent += 1;
                    if let Some(v) = value {
                        let has_non_void_ret = self.current_fn_ret != TypeId::VOID
                            && self.current_fn_ret != TypeId::ERROR;
                        if has_non_void_ret || self.current_fn_is_main {
                            let tmp_id = self.temp_counter;
                            self.temp_counter = self.temp_counter.wrapping_add(1);
                            self.write_indent();
                            if self.current_fn_is_main {
                                let _ = write!(self.out, "int _kinet_ret_{tmp_id} = ");
                            } else {
                                let tmp_name = format!("_kinet_ret_{tmp_id}");
                                let mut out = std::mem::take(&mut self.out);
                                self.write_c_declarator(self.current_fn_ret, &tmp_name, &mut out);
                                out.push_str(" = ");
                                self.out = out;
                            }
                            self.emit_expr(v);
                            self.out.push_str(";\n");
                            self.emit_destroy_all_active_arenas();
                            self.write_indent();
                            let _ = writeln!(self.out, "return _kinet_ret_{tmp_id};");
                        } else {
                            self.write_indent();
                            self.out.push_str("(void)(");
                            self.emit_expr(v);
                            self.out.push_str(");\n");
                            self.emit_destroy_all_active_arenas();
                            self.write_indent();
                            self.out.push_str("return;\n");
                        }
                    } else {
                        self.emit_destroy_all_active_arenas();
                        self.write_indent();
                        self.out.push_str("return;\n");
                    }
                    self.indent = self.indent.saturating_sub(1);
                    self.write_indent();
                    self.out.push_str("}\n");
                }
            }
            StmtKind::Break => {
                self.emit_line_directive(span);
                self.emit_loop_jump("break");
            }
            StmtKind::Continue => {
                self.emit_line_directive(span);
                self.emit_loop_jump("continue");
            }
            StmtKind::Expr(e) => {
                self.emit_line_directive(span);
                // C99 forbids direct array assignment; copy element-wise.
                if let Some(expr) = self.ast.exprs.get(e.0 as usize) {
                    if let ExprKind::Assign {
                        op: AssignOp::Assign,
                        target,
                        value,
                    } = expr.kind
                    {
                        let target_ty = self.sema.expr_type(target);
                        if matches!(self.sema.types.kind(target_ty), TypeKind::Array { .. }) {
                            let dst_str = self.format_expr(target);
                            let src_str = self.format_expr(value);
                            self.emit_copy_value(target_ty, &dst_str, &src_str, 0);
                            return;
                        }
                    }
                }
                self.write_indent();
                self.emit_expr(e);
                self.out.push_str(";\n");
            }
            StmtKind::Error => {
                self.write_indent();
                self.out.push_str("/* error stmt */\n");
            }
        }
    }

    fn emit_destroy_all_active_arenas(&mut self) {
        for idx in (0..self.active_arenas.len()).rev() {
            for _ in 0..self.indent {
                self.out.push_str("    ");
            }
            let _ = writeln!(
                self.out,
                "kinet_arena_destroy(&{});",
                self.active_arenas[idx].c_name
            );
        }
    }

    fn emit_local_var_or_const(
        &mut self,
        stmt_id: StmtId,
        is_const: bool,
        name: SymbolId,
        ty: Option<TypeNodeId>,
        init: ExprId,
    ) {
        let raw = self.interner.resolve(name);
        let cname = c_ident(raw);
        let var_ty = self.resolve_local_var_type(stmt_id, ty, init);

        if matches!(self.sema.types.kind(var_ty), TypeKind::Array { .. }) {
            // C99 forbids initializing a fixed array from another array; declare then copy.
            let init_str = self.format_expr_with_expected_type(init, var_ty);
            self.write_indent();
            let mut out = std::mem::take(&mut self.out);
            self.write_c_declarator(var_ty, &cname, &mut out);
            out.push_str(";\n");
            self.out = out;
            self.emit_copy_value(var_ty, &cname, &init_str, 0);
        } else {
            self.write_indent();
            self.emit_local_decl(stmt_id, is_const, name, ty, init);
            self.out.push_str(";\n");
        }

        if raw.starts_with('_') {
            self.write_indent();
            let _ = writeln!(self.out, "(void){cname};");
        }
    }

    fn resolve_local_var_type(
        &self,
        stmt_id: StmtId,
        ty: Option<TypeNodeId>,
        init: ExprId,
    ) -> TypeId {
        let mut var_ty = self.sema.stmt_var_type(stmt_id);
        if var_ty == TypeId::ERROR {
            if let Some(tn) = ty {
                var_ty = self.resolve_type_node(tn);
            }
        }
        if var_ty == TypeId::ERROR {
            var_ty = self.sema.expr_type(init);
        }
        var_ty
    }

    fn emit_loop_jump(&mut self, kw: &str) {
        let has_loop_arena = self
            .active_arenas
            .iter()
            .any(|a| a.loop_depth == self.loop_depth);

        if !has_loop_arena {
            self.write_indent();
            let _ = writeln!(self.out, "{kw};");
        } else {
            self.write_indent();
            self.out.push_str("{\n");
            self.indent += 1;
            for idx in (0..self.active_arenas.len()).rev() {
                if self.active_arenas[idx].loop_depth == self.loop_depth {
                    for _ in 0..self.indent {
                        self.out.push_str("    ");
                    }
                    let _ = writeln!(
                        self.out,
                        "kinet_arena_destroy(&{});",
                        self.active_arenas[idx].c_name
                    );
                }
            }
            self.write_indent();
            let _ = writeln!(self.out, "{kw};");
            self.indent = self.indent.saturating_sub(1);
            self.write_indent();
            self.out.push_str("}\n");
        }
    }

    fn emit_branch_body(&mut self, body: StmtId) {
        self.out.push_str("{\n");
        self.indent += 1;
        if let Some(stmt) = self.ast.stmts.get(body.0 as usize) {
            if let StmtKind::Block { stmts } = stmt.kind {
                for &sid in self.extra_stmts_slice(stmts) {
                    self.emit_stmt(sid);
                }
            } else {
                self.emit_stmt(body);
            }
        }
        self.indent = self.indent.saturating_sub(1);
        self.write_indent();
        self.out.push('}');
    }

    fn emit_else_branch(&mut self, eb: StmtId) {
        if let Some(stmt) = self.ast.stmts.get(eb.0 as usize) {
            if let StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } = stmt.kind
            {
                self.out.push_str(" else if (");
                self.emit_expr(cond);
                self.out.push_str(") ");
                self.emit_branch_body(then_branch);
                if let Some(next_eb) = else_branch {
                    self.emit_else_branch(next_eb);
                } else {
                    self.out.push('\n');
                }
                return;
            }
        }
        self.out.push_str(" else ");
        self.emit_branch_body(eb);
        self.out.push('\n');
    }

    fn emit_for_init(&mut self, id: StmtId) {
        let Some(stmt) = self.ast.stmts.get(id.0 as usize) else {
            return;
        };
        match stmt.kind {
            StmtKind::VarDecl { name, ty, init } => self.emit_local_decl(id, false, name, ty, init),
            StmtKind::ConstDecl { name, ty, init } => {
                self.emit_local_decl(id, true, name, ty, init);
            }
            StmtKind::Expr(e) => self.emit_expr(e),
            _ => {}
        }
    }

    fn emit_local_decl(
        &mut self,
        stmt_id: StmtId,
        is_const: bool,
        name: SymbolId,
        ty: Option<TypeNodeId>,
        init: ExprId,
    ) {
        let mut out = std::mem::take(&mut self.out);
        let cname = c_ident(self.interner.resolve(name));
        let var_ty = self.resolve_local_var_type(stmt_id, ty, init);
        if is_const {
            out.push_str("const ");
        }
        self.write_c_declarator(var_ty, &cname, &mut out);
        out.push_str(" = ");
        self.write_expr_with_expected_type(init, var_ty, &mut out);
        self.out = out;
    }

    fn resolve_arena_capacity(&self, stmt_id: StmtId, size_expr: ExprId) -> u64 {
        let from_sema = self.sema.stmt_arena_size(stmt_id);
        if from_sema > 0 {
            return from_sema;
        }
        if let Some(expr) = self.ast.exprs.get(size_expr.0 as usize) {
            match expr.kind {
                ExprKind::MemSizeLit(v) | ExprKind::IntLit(v) => return v,
                _ => {}
            }
        }
        0
    }

    fn stmt_always_terminates(&self, id: StmtId) -> bool {
        self.stmt_always_terminates_rec(id, 0)
    }

    fn stmt_always_terminates_rec(&self, id: StmtId, depth: u32) -> bool {
        if depth >= MAX_CODEGEN_DEPTH {
            return false;
        }
        let Some(stmt) = self.ast.stmts.get(id.0 as usize) else {
            return false;
        };
        match stmt.kind {
            StmtKind::Return { .. } | StmtKind::Break | StmtKind::Continue => true,
            StmtKind::Block { stmts } => {
                for &sid in self.extra_stmts_slice(stmts) {
                    if self.stmt_always_terminates_rec(sid, depth + 1) {
                        return true;
                    }
                }
                false
            }
            StmtKind::If {
                then_branch,
                else_branch: Some(eb),
                ..
            } => {
                self.stmt_always_terminates_rec(then_branch, depth + 1)
                    && self.stmt_always_terminates_rec(eb, depth + 1)
            }
            StmtKind::Arena { body, .. } => self.stmt_always_terminates_rec(body, depth + 1),
            _ => false,
        }
    }

    #[inline]
    fn emit_expr(&mut self, id: ExprId) {
        let mut out = std::mem::take(&mut self.out);
        self.write_expr(id, &mut out);
        self.out = out;
    }

    fn format_expr(&self, id: ExprId) -> String {
        let mut buf = String::with_capacity(32);
        self.write_expr(id, &mut buf);
        buf
    }

    fn format_expr_with_expected_type(&self, id: ExprId, expected_ty: TypeId) -> String {
        let mut buf = String::with_capacity(32);
        self.write_expr_with_expected_type(id, expected_ty, &mut buf);
        buf
    }

    #[inline]
    fn write_expr(&self, id: ExprId, out: &mut String) {
        self.write_expr_with_expected_type(id, self.sema.expr_type(id), out);
    }

    fn write_expr_with_expected_type(&self, id: ExprId, expected_ty: TypeId, out: &mut String) {
        let cur_depth = self.expr_depth.get();
        if cur_depth >= MAX_CODEGEN_DEPTH {
            out.push('0');
            return;
        }
        self.expr_depth.set(cur_depth + 1);
        self.write_expr_with_expected_type_inner(id, expected_ty, out);
        self.expr_depth.set(cur_depth);
    }

    fn write_expr_with_expected_type_inner(
        &self,
        id: ExprId,
        expected_ty: TypeId,
        out: &mut String,
    ) {
        let Some(expr) = self.ast.exprs.get(id.0 as usize) else {
            out.push('0');
            return;
        };
        let expr_ty = self.sema.expr_type(id);
        let eff_ty = if expr_ty != TypeId::ERROR {
            expr_ty
        } else {
            expected_ty
        };

        match &expr.kind {
            ExprKind::IntLit(v) => write_c_int_lit(*v, eff_ty, out),
            ExprKind::FloatLit(v) => write_c_float_lit(*v, eff_ty, out),
            ExprKind::MemSizeLit(v) => {
                if *v <= u32::MAX as u64 {
                    let _ = write!(out, "(size_t){v}u");
                } else {
                    let _ = write!(out, "(size_t){v}ULL");
                }
            }
            ExprKind::StringLit(sym) => {
                out.push_str("((uint8_t*)\"");
                write_escaped_c_string(self.interner.resolve(*sym), out);
                out.push_str("\")");
            }
            ExprKind::CharLit(c) => write_c_char_lit(*c, out),
            ExprKind::BoolLit(b) => out.push_str(if *b { "true" } else { "false" }),
            ExprKind::NullLit => out.push_str("NULL"),
            ExprKind::Ident(sym) => {
                if expr_ty == TypeId::ARENA {
                    if let Some(active) = self.lookup_active_arena(*sym) {
                        out.push_str(active);
                        return;
                    }
                }
                let raw = self.interner.resolve(*sym);
                if self.extern_fns.contains_key(sym) || raw == "main" {
                    out.push_str(raw);
                } else {
                    write_c_ident(raw, out);
                }
            }
            ExprKind::Binary { op, lhs, rhs } => self.write_binary(*op, *lhs, *rhs, out),
            ExprKind::Assign { op, target, value } => {
                self.write_assign(*op, *target, *value, out);
            }
            ExprKind::Unary { op, operand } => {
                if matches!(op, UnaryOp::AddrOf) {
                    out.push_str("(&");
                    self.write_expr(*operand, out);
                    out.push(')');
                } else {
                    out.push('(');
                    out.push_str(op.as_str());
                    out.push('(');
                    self.write_expr(*operand, out);
                    out.push_str("))");
                }
            }
            ExprKind::Postfix { op, operand } => {
                out.push('(');
                self.write_expr(*operand, out);
                out.push_str(op.as_str());
                out.push(')');
            }
            ExprKind::Cast { expr: inner, ty } => {
                let dst_ty = if expr_ty != TypeId::ERROR {
                    expr_ty
                } else {
                    self.resolve_type_node(*ty)
                };
                let src_ty = self.sema.expr_type(*inner);

                let dst_is_ptr = self.sema.types.is_pointer(dst_ty);
                let src_is_ptr = self.sema.types.is_pointer(src_ty);
                let dst_is_int = self.sema.types.is_integer(dst_ty);
                let src_is_int = self.sema.types.is_integer(src_ty);

                out.push_str("((");
                self.write_c_type(dst_ty, out);
                if (dst_is_ptr && src_is_int) || (dst_is_int && src_is_ptr) {
                    out.push_str(")(uintptr_t)(");
                } else {
                    out.push_str(")(");
                }
                self.write_expr(*inner, out);
                out.push_str("))");
            }
            ExprKind::Call { callee, args } => self.write_call(*callee, *args, out),
            ExprKind::ArenaAlloc { arena, ty, count } => {
                self.write_arena_alloc(id, *arena, *ty, *count, out);
            }
            ExprKind::Index { target, index } => self.write_index(*target, *index, out),
            ExprKind::Field { target, name } => self.write_field(*target, *name, out),
            ExprKind::StructInit { name, fields } => {
                let init_fields = self.struct_init_fields_slice(*fields);
                out.push_str("((");
                write_c_ident(self.interner.resolve(*name), out);
                if init_fields.is_empty() {
                    out.push_str("){ 0 })");
                } else {
                    out.push_str("){ ");
                    for (i, f) in init_fields.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        out.push('.');
                        write_c_ident(self.interner.resolve(f.name), out);
                        out.push_str(" = ");
                        self.write_expr(f.value, out);
                    }
                    out.push_str(" })");
                }
            }
            ExprKind::Error => out.push('0'),
        }
    }

    fn write_binary(&self, op: BinOp, lhs: ExprId, rhs: ExprId, out: &mut String) {
        let lhs_ty = self.sema.expr_type(lhs);
        let rhs_ty = self.sema.expr_type(rhs);

        // Cast mixed signed/unsigned comparisons to avoid -Wsign-compare.
        let mut cast_lhs: Option<TypeId> = None;
        let mut cast_rhs: Option<TypeId> = None;
        if matches!(
            op,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        ) {
            let l_signed = self.is_signed_int(lhs_ty);
            let r_signed = self.is_signed_int(rhs_ty);
            let l_unsigned = self.is_unsigned_int(lhs_ty);
            let r_unsigned = self.is_unsigned_int(rhs_ty);

            if l_signed && r_unsigned {
                cast_lhs = Some(rhs_ty);
            } else if l_unsigned && r_signed {
                cast_rhs = Some(lhs_ty);
            }
        }

        out.push('(');
        if let Some(target_ty) = cast_lhs {
            out.push_str("((");
            self.write_c_type(target_ty, out);
            out.push_str(")(");
            self.write_expr(lhs, out);
            out.push_str("))");
        } else {
            self.write_expr(lhs, out);
        }
        out.push(' ');
        out.push_str(op.as_str());
        out.push(' ');
        if let Some(target_ty) = cast_rhs {
            out.push_str("((");
            self.write_c_type(target_ty, out);
            out.push_str(")(");
            self.write_expr(rhs, out);
            out.push_str("))");
        } else {
            self.write_expr(rhs, out);
        }
        out.push(')');
    }

    fn write_assign(&self, op: AssignOp, target: ExprId, value: ExprId, out: &mut String) {
        // Whole-element SoA assignment: `soa[i] = val`.
        if op == AssignOp::Assign {
            if let Some(target_expr) = self.ast.exprs.get(target.0 as usize) {
                if let ExprKind::Index {
                    target: slice_expr,
                    index,
                } = target_expr.kind
                {
                    if let Some(sid) = self
                        .sema
                        .types
                        .is_soa_slice(self.sema.expr_type(slice_expr))
                    {
                        if let Some(sinfo) = self.sema.types.structs().get(sid.0 as usize) {
                            out.push_str("kinet_soa_set_");
                            write_c_ident(self.interner.resolve(sinfo.name), out);
                            out.push('(');
                            self.write_expr(slice_expr, out);
                            out.push_str(", (size_t)(");
                            self.write_expr(index, out);
                            out.push_str("), ");
                            self.write_expr(value, out);
                            out.push(')');
                            return;
                        }
                    }
                }
            }
        }

        self.write_expr(target, out);
        out.push(' ');
        out.push_str(op.as_str());
        out.push(' ');
        let val_ty = self.sema.expr_type(target);
        self.write_expr_with_expected_type(value, val_ty, out);
    }

    fn write_call(&self, callee: ExprId, args: IdRange, out: &mut String) {
        self.write_expr(callee, out);
        let arg_ids = self.extra_exprs_slice(args);

        let extern_meta = self
            .ast
            .exprs
            .get(callee.0 as usize)
            .and_then(|e| match e.kind {
                ExprKind::Ident(sym) => self.extern_fns.get(&sym),
                _ => None,
            });

        out.push('(');
        for (i, &arg_id) in arg_ids.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            if let Some(meta) = extern_meta {
                if let Some(&param_ty) = meta.params.get(i) {
                    if let Some(override_ty) = extern_c_param_override(&meta.name, i, param_ty) {
                        self.write_c_string_arg(arg_id, override_ty, out);
                        continue;
                    }
                } else if meta.is_variadic && is_printf_family(&meta.name) {
                    // Cast `*u8` to `const char*` for printf-family varargs.
                    if let Some(arg_expr) = self.ast.exprs.get(arg_id.0 as usize) {
                        if let ExprKind::StringLit(sym) = arg_expr.kind {
                            out.push('"');
                            write_escaped_c_string(self.interner.resolve(sym), out);
                            out.push('"');
                            continue;
                        }
                    }
                    if self.sema.expr_type(arg_id) == TypeId::PTR_U8 {
                        out.push_str("((const char*)(");
                        self.write_expr(arg_id, out);
                        out.push_str("))");
                        continue;
                    }
                }
            }
            self.write_expr(arg_id, out);
        }
        out.push(')');
    }

    fn write_c_string_arg(&self, arg_id: ExprId, target_c_ty: &str, out: &mut String) {
        if target_c_ty == "const char*" {
            if let Some(arg_expr) = self.ast.exprs.get(arg_id.0 as usize) {
                if let ExprKind::StringLit(sym) = arg_expr.kind {
                    out.push('"');
                    write_escaped_c_string(self.interner.resolve(sym), out);
                    out.push('"');
                    return;
                }
            }
        }
        out.push_str("((");
        out.push_str(target_c_ty);
        out.push_str(")(");
        self.write_expr(arg_id, out);
        out.push_str("))");
    }

    fn write_arena_arg(&self, arena: ExprId, out: &mut String) {
        if let Some(ExprKind::Ident(sym)) = self.ast.exprs.get(arena.0 as usize).map(|e| &e.kind) {
            if let Some(active) = self.lookup_active_arena(*sym) {
                out.push('&');
                out.push_str(active);
                return;
            }
        }
        if !self.sema.types.is_pointer(self.sema.expr_type(arena)) {
            out.push('&');
        }
        self.write_expr(arena, out);
    }

    fn write_arena_alloc(
        &self,
        expr_id: ExprId,
        arena: ExprId,
        ty: TypeNodeId,
        count: Option<ExprId>,
        out: &mut String,
    ) {
        let res_ty = self.sema.expr_type(expr_id);

        if let Some(cnt_id) = count {
            if let Some(sid) = self.sema.types.is_soa_slice(res_ty) {
                if let Some(sinfo) = self.sema.types.structs().get(sid.0 as usize) {
                    out.push_str("kinet_soa_alloc_");
                    write_c_ident(self.interner.resolve(sinfo.name), out);
                    out.push('(');
                    self.write_arena_arg(arena, out);
                    out.push_str(", (size_t)(");
                    self.write_expr(cnt_id, out);
                    out.push_str("))");
                    return;
                }
            }
            // Fallback to AST TypeNode when sema left res_ty as ERROR.
            let elem_ty = match self.sema.types.kind(res_ty) {
                TypeKind::Slice { inner } => *inner,
                _ => self.resolve_type_node(ty),
            };
            if let TypeKind::Struct(sid) = self.sema.types.kind(elem_ty) {
                if let Some(sinfo) = self.sema.types.structs().get(sid.0 as usize) {
                    if sinfo.is_soa {
                        out.push_str("kinet_soa_alloc_");
                        write_c_ident(self.interner.resolve(sinfo.name), out);
                        out.push('(');
                        self.write_arena_arg(arena, out);
                        out.push_str(", (size_t)(");
                        self.write_expr(cnt_id, out);
                        out.push_str("))");
                        return;
                    }
                }
            }
            let mangled = self.mangle_type(elem_ty);
            let _ = write!(out, "kinet_slice_alloc_{mangled}(");
            self.write_arena_arg(arena, out);
            out.push_str(", (size_t)(");
            self.write_expr(cnt_id, out);
            out.push_str("))");
        } else {
            let elem_ty = match self.sema.types.kind(res_ty) {
                TypeKind::Pointer { inner, .. } => *inner,
                _ => self.resolve_type_node(ty),
            };
            let align = self.sema.types.align_of(elem_ty).max(8);
            out.push_str("((");
            if matches!(self.sema.types.kind(elem_ty), TypeKind::Array { .. }) {
                self.write_c_declarator(elem_ty, "(*)", out);
            } else {
                self.write_c_type(elem_ty, out);
                out.push('*');
            }
            out.push_str(")kinet_arena_alloc(");
            self.write_arena_arg(arena, out);
            out.push_str(", sizeof(");
            self.write_c_type(elem_ty, out);
            let _ = write!(out, "), {align}u))");
        }
    }

    fn write_index(&self, target: ExprId, index: ExprId, out: &mut String) {
        let target_ty = self.sema.expr_type(target);

        if let Some(sid) = self.sema.types.is_soa_slice(target_ty) {
            if let Some(sinfo) = self.sema.types.structs().get(sid.0 as usize) {
                out.push_str("kinet_soa_get_");
                write_c_ident(self.interner.resolve(sinfo.name), out);
                out.push('(');
                self.write_member_base(target, out);
                out.push_str(", (size_t)(");
                self.write_expr(index, out);
                out.push_str("))");
                return;
            }
        }

        self.write_member_base(target, out);
        if self.sema.types.is_slice(target_ty) {
            out.push_str(".ptr[");
        } else {
            out.push('[');
        }
        self.write_expr(index, out);
        out.push(']');
    }

    fn write_field(&self, target: ExprId, name: SymbolId, out: &mut String) {
        let raw_field = self.interner.resolve(name);

        // SoA transform: `lista[i].x` -> `lista.x[i]`.
        if let Some(target_expr) = self.ast.exprs.get(target.0 as usize) {
            if let ExprKind::Index {
                target: slice_expr,
                index,
            } = target_expr.kind
            {
                if self
                    .sema
                    .types
                    .is_soa_slice(self.sema.expr_type(slice_expr))
                    .is_some()
                {
                    self.write_member_base(slice_expr, out);
                    out.push('.');
                    write_c_ident(raw_field, out);
                    out.push('[');
                    self.write_expr(index, out);
                    out.push(']');
                    return;
                }
            }
        }

        let target_ty = self.sema.expr_type(target);

        // Fixed array `.len` lowers to a compile-time `size_t`.
        if raw_field == "len" {
            if let TypeKind::Array { len, .. } = self.sema.types.kind(target_ty) {
                if *len <= u32::MAX as u64 {
                    let _ = write!(out, "((size_t){len}u)");
                } else {
                    let _ = write!(out, "((size_t){len}ULL)");
                }
                return;
            }
        }

        self.write_member_base(target, out);

        if self.sema.types.is_slice(target_ty) {
            if raw_field == "len" {
                out.push_str(".len");
                return;
            }
            if raw_field == "ptr" {
                out.push_str(".ptr");
                return;
            }
        }

        // Auto-deref pointer field access (`p.f` -> `p->f`).
        if self.sema.types.is_pointer(target_ty) {
            out.push_str("->");
        } else {
            out.push('.');
        }
        write_c_ident(raw_field, out);
    }

    /// Emits an operand for `.`/`->`/`[...]`, omitting redundant parens on postfix chains.
    fn write_member_base(&self, id: ExprId, out: &mut String) {
        let is_simple = self
            .ast
            .exprs
            .get(id.0 as usize)
            .map(|e| {
                matches!(
                    e.kind,
                    ExprKind::Ident(_)
                        | ExprKind::Field { .. }
                        | ExprKind::Index { .. }
                        | ExprKind::Call { .. }
                )
            })
            .unwrap_or(false);
        if is_simple {
            self.write_expr(id, out);
        } else {
            out.push('(');
            self.write_expr(id, out);
            out.push(')');
        }
    }

    fn format_c_type(&self, ty: TypeId) -> String {
        let mut buf = String::with_capacity(16);
        self.write_c_type(ty, &mut buf);
        buf
    }

    #[inline]
    fn write_c_type(&self, ty: TypeId, out: &mut String) {
        self.write_c_declarator(ty, "", out);
    }

    fn format_c_declarator(&self, ty: TypeId, name: &str) -> String {
        let mut buf = String::with_capacity(24);
        self.write_c_declarator(ty, name, &mut buf);
        buf
    }

    fn write_c_declarator(&self, ty: TypeId, name: &str, out: &mut String) {
        let cur_depth = self.type_depth.get();
        if cur_depth >= MAX_CODEGEN_DEPTH {
            out.push_str("void*");
            if !name.is_empty() {
                out.push(' ');
                out.push_str(name);
            }
            return;
        }
        self.type_depth.set(cur_depth + 1);
        self.write_c_declarator_inner(ty, name, out);
        self.type_depth.set(cur_depth);
    }

    fn write_c_declarator_inner(&self, ty: TypeId, name: &str, out: &mut String) {
        match self.sema.types.kind(ty) {
            TypeKind::Error => {
                out.push_str("int32_t");
                if !name.is_empty() {
                    out.push(' ');
                    out.push_str(name);
                }
            }
            TypeKind::Prim(p) => {
                out.push_str(prim_to_c(*p));
                if !name.is_empty() {
                    out.push(' ');
                    out.push_str(name);
                }
            }
            TypeKind::Null | TypeKind::Fn { .. } => {
                out.push_str("void*");
                if !name.is_empty() {
                    out.push(' ');
                    out.push_str(name);
                }
            }
            TypeKind::Arena => {
                out.push_str("KinetArena");
                if !name.is_empty() {
                    out.push(' ');
                    out.push_str(name);
                }
            }
            TypeKind::Struct(sid) => {
                if let Some(s) = self.sema.types.structs().get(sid.0 as usize) {
                    write_c_ident(self.interner.resolve(s.name), out);
                } else {
                    out.push_str("void");
                }
                if !name.is_empty() {
                    out.push(' ');
                    out.push_str(name);
                }
            }
            TypeKind::Slice { inner } => {
                if let Some(sid) = self.sema.types.is_soa_slice(ty) {
                    out.push_str("KinetSoA_");
                    if let Some(s) = self.sema.types.structs().get(sid.0 as usize) {
                        write_c_ident(self.interner.resolve(s.name), out);
                    } else {
                        out.push_str("Unknown");
                    }
                } else {
                    out.push_str("KinetSlice_");
                    self.write_mangle_type_rec(*inner, 0, out);
                }
                if !name.is_empty() {
                    out.push(' ');
                    out.push_str(name);
                }
            }
            TypeKind::Pointer { is_volatile, inner } => {
                if matches!(self.sema.types.kind(*inner), TypeKind::Array { .. }) {
                    let ptr_part = if name.is_empty() {
                        "(*)".to_string()
                    } else {
                        format!("(*{name})")
                    };
                    if *is_volatile {
                        out.push_str("volatile ");
                    }
                    self.write_c_declarator(*inner, &ptr_part, out);
                } else {
                    if *is_volatile {
                        out.push_str("volatile ");
                    }
                    self.write_c_type(*inner, out);
                    out.push('*');
                    if !name.is_empty() {
                        out.push(' ');
                        out.push_str(name);
                    }
                }
            }
            TypeKind::Array { len, inner } => {
                let arr_name = if name.is_empty() {
                    format!("[{len}]")
                } else {
                    format!("{name}[{len}]")
                };
                self.write_c_declarator(*inner, &arr_name, out);
            }
        }
    }

    fn format_c_ptr_decl(&self, inner: TypeId, name: &str) -> String {
        if matches!(self.sema.types.kind(inner), TypeKind::Array { .. }) {
            self.format_c_declarator(inner, &format!("(*{name})"))
        } else {
            let mut out = String::with_capacity(24);
            self.write_c_type(inner, &mut out);
            out.push_str("* ");
            out.push_str(name);
            out
        }
    }

    fn format_c_ptr_type(&self, inner: TypeId) -> String {
        if matches!(self.sema.types.kind(inner), TypeKind::Array { .. }) {
            self.format_c_declarator(inner, "(*)")
        } else {
            let mut out = String::with_capacity(16);
            self.write_c_type(inner, &mut out);
            out.push('*');
            out
        }
    }

    fn mangle_type(&self, ty: TypeId) -> String {
        let mut out = String::with_capacity(16);
        self.write_mangle_type_rec(ty, 0, &mut out);
        out
    }

    fn write_mangle_type_rec(&self, ty: TypeId, depth: u32, out: &mut String) {
        if depth >= MAX_CODEGEN_DEPTH {
            out.push_str("voidptr");
            return;
        }
        match self.sema.types.kind(ty) {
            TypeKind::Error | TypeKind::Null | TypeKind::Fn { .. } => out.push_str("voidptr"),
            TypeKind::Prim(p) => out.push_str(p.as_str()),
            TypeKind::Arena => out.push_str("KinetArena"),
            TypeKind::Struct(sid) => {
                if let Some(s) = self.sema.types.structs().get(sid.0 as usize) {
                    write_c_ident(self.interner.resolve(s.name), out);
                } else {
                    let _ = write!(out, "struct_{}", sid.0);
                }
            }
            TypeKind::Pointer { is_volatile, inner } => {
                out.push_str(if *is_volatile { "vptr_" } else { "ptr_" });
                self.write_mangle_type_rec(*inner, depth + 1, out);
            }
            TypeKind::Slice { inner } => {
                if let Some(sid) = self.sema.types.is_soa_slice(ty) {
                    out.push_str("KinetSoA_");
                    if let Some(s) = self.sema.types.structs().get(sid.0 as usize) {
                        write_c_ident(self.interner.resolve(s.name), out);
                    } else {
                        let _ = write!(out, "struct_{}", sid.0);
                    }
                } else {
                    out.push_str("KinetSlice_");
                    self.write_mangle_type_rec(*inner, depth + 1, out);
                }
            }
            TypeKind::Array { len, inner } => {
                let _ = write!(out, "arr{len}_");
                self.write_mangle_type_rec(*inner, depth + 1, out);
            }
        }
    }

    /// Fallback resolution of `TypeNodeId` when `sema` produced `TypeId::ERROR`.
    fn resolve_type_node(&self, id: TypeNodeId) -> TypeId {
        self.resolve_type_node_rec(id, 0)
    }

    fn resolve_type_node_rec(&self, id: TypeNodeId, depth: u32) -> TypeId {
        if depth >= MAX_CODEGEN_DEPTH {
            return TypeId::ERROR;
        }
        let Some(node) = self.ast.types.get(id.0 as usize) else {
            return TypeId::ERROR;
        };
        match node.kind {
            TypeNodeKind::Prim(p) => self.sema.types.prim(p),
            TypeNodeKind::Named(sym) => self
                .sema
                .types
                .lookup_struct_type(sym)
                .unwrap_or(TypeId::ERROR),
            TypeNodeKind::Pointer { is_volatile, inner } => {
                let inner_ty = self.resolve_type_node_rec(inner, depth + 1);
                if !is_volatile && inner_ty == TypeId::U8 {
                    TypeId::PTR_U8
                } else {
                    self.sema
                        .types
                        .lookup(&TypeKind::Pointer {
                            is_volatile,
                            inner: inner_ty,
                        })
                        .unwrap_or(TypeId::ERROR)
                }
            }
            TypeNodeKind::Slice { inner } => {
                let inner_ty = self.resolve_type_node_rec(inner, depth + 1);
                self.sema
                    .types
                    .lookup(&TypeKind::Slice { inner: inner_ty })
                    .unwrap_or(TypeId::ERROR)
            }
            TypeNodeKind::Array { len, inner } => {
                let inner_ty = self.resolve_type_node_rec(inner, depth + 1);
                self.sema
                    .types
                    .lookup(&TypeKind::Array {
                        len,
                        inner: inner_ty,
                    })
                    .unwrap_or(TypeId::ERROR)
            }
            TypeNodeKind::Error => TypeId::ERROR,
        }
    }

    fn is_signed_int(&self, ty: TypeId) -> bool {
        matches!(
            self.sema.types.kind(ty),
            TypeKind::Prim(PrimType::I8 | PrimType::I16 | PrimType::I32 | PrimType::I64)
        )
    }

    fn is_unsigned_int(&self, ty: TypeId) -> bool {
        matches!(
            self.sema.types.kind(ty),
            TypeKind::Prim(
                PrimType::U8 | PrimType::U16 | PrimType::U32 | PrimType::U64 | PrimType::Usize
            )
        )
    }

    fn collect_used_idents_in_stmt(&self, id: StmtId, used: &mut HashSet<SymbolId>) {
        self.collect_used_idents_in_stmt_rec(id, used, 0);
    }

    fn collect_used_idents_in_stmt_rec(
        &self,
        id: StmtId,
        used: &mut HashSet<SymbolId>,
        depth: u32,
    ) {
        if depth >= MAX_CODEGEN_DEPTH {
            return;
        }
        let Some(stmt) = self.ast.stmts.get(id.0 as usize) else {
            return;
        };
        match stmt.kind {
            StmtKind::Block { stmts } => {
                for &sid in self.extra_stmts_slice(stmts) {
                    self.collect_used_idents_in_stmt_rec(sid, used, depth + 1);
                }
            }
            StmtKind::VarDecl { init, .. } | StmtKind::ConstDecl { init, .. } => {
                self.collect_used_idents_in_expr_rec(init, used, depth + 1);
            }
            StmtKind::Arena { size, body, .. } => {
                self.collect_used_idents_in_expr_rec(size, used, depth + 1);
                self.collect_used_idents_in_stmt_rec(body, used, depth + 1);
            }
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.collect_used_idents_in_expr_rec(cond, used, depth + 1);
                self.collect_used_idents_in_stmt_rec(then_branch, used, depth + 1);
                if let Some(eb) = else_branch {
                    self.collect_used_idents_in_stmt_rec(eb, used, depth + 1);
                }
            }
            StmtKind::While { cond, body } => {
                self.collect_used_idents_in_expr_rec(cond, used, depth + 1);
                self.collect_used_idents_in_stmt_rec(body, used, depth + 1);
            }
            StmtKind::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    self.collect_used_idents_in_stmt_rec(i, used, depth + 1);
                }
                if let Some(c) = cond {
                    self.collect_used_idents_in_expr_rec(c, used, depth + 1);
                }
                if let Some(s) = step {
                    self.collect_used_idents_in_expr_rec(s, used, depth + 1);
                }
                self.collect_used_idents_in_stmt_rec(body, used, depth + 1);
            }
            StmtKind::Return { value } => {
                if let Some(v) = value {
                    self.collect_used_idents_in_expr_rec(v, used, depth + 1);
                }
            }
            StmtKind::Expr(e) => self.collect_used_idents_in_expr_rec(e, used, depth + 1),
            StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
        }
    }

    fn collect_used_idents_in_expr_rec(
        &self,
        id: ExprId,
        used: &mut HashSet<SymbolId>,
        depth: u32,
    ) {
        if depth >= MAX_CODEGEN_DEPTH {
            return;
        }
        let Some(expr) = self.ast.exprs.get(id.0 as usize) else {
            return;
        };
        match expr.kind {
            ExprKind::Ident(sym) => {
                used.insert(sym);
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.collect_used_idents_in_expr_rec(lhs, used, depth + 1);
                self.collect_used_idents_in_expr_rec(rhs, used, depth + 1);
            }
            ExprKind::Assign { target, value, .. } => {
                self.collect_used_idents_in_expr_rec(target, used, depth + 1);
                self.collect_used_idents_in_expr_rec(value, used, depth + 1);
            }
            ExprKind::Unary { operand, .. } | ExprKind::Postfix { operand, .. } => {
                self.collect_used_idents_in_expr_rec(operand, used, depth + 1);
            }
            ExprKind::Cast { expr: inner, .. } => {
                self.collect_used_idents_in_expr_rec(inner, used, depth + 1);
            }
            ExprKind::Call { callee, args } => {
                self.collect_used_idents_in_expr_rec(callee, used, depth + 1);
                for &a in self.extra_exprs_slice(args) {
                    self.collect_used_idents_in_expr_rec(a, used, depth + 1);
                }
            }
            ExprKind::ArenaAlloc { arena, count, .. } => {
                self.collect_used_idents_in_expr_rec(arena, used, depth + 1);
                if let Some(c) = count {
                    self.collect_used_idents_in_expr_rec(c, used, depth + 1);
                }
            }
            ExprKind::Index { target, index } => {
                self.collect_used_idents_in_expr_rec(target, used, depth + 1);
                self.collect_used_idents_in_expr_rec(index, used, depth + 1);
            }
            ExprKind::Field { target, .. } => {
                self.collect_used_idents_in_expr_rec(target, used, depth + 1);
            }
            ExprKind::StructInit { fields, .. } => {
                for f in self.struct_init_fields_slice(fields) {
                    self.collect_used_idents_in_expr_rec(f.value, used, depth + 1);
                }
            }
            ExprKind::IntLit(_)
            | ExprKind::FloatLit(_)
            | ExprKind::MemSizeLit(_)
            | ExprKind::StringLit(_)
            | ExprKind::CharLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::NullLit
            | ExprKind::Error => {}
        }
    }

    #[inline]
    fn params_slice(&self, range: IdRange) -> &'a [crate::ast::Param] {
        let r = range.as_usize_range();
        self.ast.params.get(r).unwrap_or(&[])
    }

    #[inline]
    fn extra_stmts_slice(&self, range: IdRange) -> &'a [StmtId] {
        let r = range.as_usize_range();
        self.ast.extra_stmts.get(r).unwrap_or(&[])
    }

    #[inline]
    fn extra_exprs_slice(&self, range: IdRange) -> &'a [ExprId] {
        let r = range.as_usize_range();
        self.ast.extra_exprs.get(r).unwrap_or(&[])
    }

    #[inline]
    fn struct_init_fields_slice(&self, range: IdRange) -> &'a [crate::ast::StructInitField] {
        let r = range.as_usize_range();
        self.ast.struct_init_fields.get(r).unwrap_or(&[])
    }

    fn write_indent(&mut self) {
        for _ in 0..self.indent {
            self.out.push_str("    ");
        }
    }

    fn emit_line_directive(&mut self, span: Span) {
        if !self.opts.emit_line_directives {
            return;
        }
        if span.start == 0 && span.len == 0 {
            return;
        }
        let line = self.sources.line_col(self.ast.file_id, span.start).line;
        if line == 0 || line == self.last_emitted_line {
            return;
        }
        self.last_emitted_line = line;
        let _ = writeln!(self.out, "#line {line} \"{}\"", self.escaped_file_name);
    }
}

fn prim_to_c(p: PrimType) -> &'static str {
    match p {
        PrimType::I8 => "int8_t",
        PrimType::I16 => "int16_t",
        PrimType::I32 => "int32_t",
        PrimType::I64 => "int64_t",
        PrimType::U8 => "uint8_t",
        PrimType::U16 => "uint16_t",
        PrimType::U32 => "uint32_t",
        PrimType::U64 => "uint64_t",
        PrimType::F32 => "float",
        PrimType::F64 => "double",
        PrimType::Bool => "bool",
        PrimType::Void => "void",
        PrimType::Usize => "size_t",
    }
}

fn is_printf_family(name: &str) -> bool {
    matches!(name, "printf" | "fprintf" | "sprintf" | "snprintf")
}

fn extern_c_param_override(
    fn_name: &str,
    param_idx: usize,
    param_ty: TypeId,
) -> Option<&'static str> {
    if param_ty != TypeId::PTR_U8 {
        return None;
    }
    match (fn_name, param_idx) {
        ("printf" | "puts" | "strlen", 0) => Some("const char*"),
        ("fprintf", 1) => Some("const char*"),
        ("sprintf", 0) => Some("char*"),
        ("sprintf", 1) => Some("const char*"),
        ("snprintf", 0) => Some("char*"),
        ("snprintf", 2) => Some("const char*"),
        ("strcmp" | "strncmp", 0 | 1) => Some("const char*"),
        _ => None,
    }
}

fn extern_c_ret_override(fn_name: &str, ret_ty: TypeId) -> Option<&'static str> {
    if ret_ty != TypeId::I32 {
        return None;
    }
    match fn_name {
        "printf" | "puts" | "fprintf" | "sprintf" | "snprintf" | "strcmp" | "strncmp"
        | "putchar" => Some("int"),
        _ => None,
    }
}

#[inline]
fn is_c_keyword(name: &str) -> bool {
    matches!(
        name,
        "auto"
            | "case"
            | "char"
            | "default"
            | "do"
            | "double"
            | "enum"
            | "float"
            | "goto"
            | "inline"
            | "int"
            | "long"
            | "register"
            | "restrict"
            | "short"
            | "signed"
            | "sizeof"
            | "static"
            | "switch"
            | "typedef"
            | "union"
            | "unsigned"
            | "_Bool"
            | "_Complex"
            | "_Imaginary"
    )
}

/// Sanitizes Kinet identifiers that collide with C99 reserved keywords.
#[inline]
fn c_ident(name: &str) -> Cow<'_, str> {
    if name.is_empty() {
        Cow::Borrowed("_k_anon")
    } else if is_c_keyword(name) {
        Cow::Owned(format!("_k_{name}"))
    } else {
        Cow::Borrowed(name)
    }
}

#[inline]
fn write_c_ident(name: &str, out: &mut String) {
    if name.is_empty() {
        out.push_str("_k_anon");
    } else if is_c_keyword(name) {
        out.push_str("_k_");
        out.push_str(name);
    } else {
        out.push_str(name);
    }
}

fn format_const_value(cv: &ConstValue, ty: TypeId) -> String {
    match cv {
        ConstValue::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        ConstValue::Float(v) => format_c_float_lit(*v, ty),
        ConstValue::MemSize(v) => {
            let eff_ty = if ty == TypeId::ERROR {
                TypeId::USIZE
            } else {
                ty
            };
            format_c_int_lit(*v, eff_ty)
        }
        ConstValue::Int(v) => {
            if *v >= 0 {
                if let Ok(u) = u64::try_from(*v) {
                    if ty == TypeId::F32 || ty == TypeId::F64 {
                        format_c_float_lit(u as f64, ty)
                    } else {
                        format_c_int_lit(u, ty)
                    }
                } else {
                    format_c_int_lit(u64::MAX, ty)
                }
            } else {
                let mag = v.unsigned_abs();
                match ty {
                    TypeId::F32 | TypeId::F64 => format_c_float_lit(*v as f64, ty),
                    TypeId::I64 => {
                        if *v == i64::MIN as i128 {
                            "(-9223372036854775807LL - 1LL)".to_string()
                        } else if mag <= i64::MAX as u128 {
                            format!("(-{mag}LL)")
                        } else {
                            "(-9223372036854775807LL - 1LL)".to_string()
                        }
                    }
                    TypeId::I32 => {
                        if *v == i32::MIN as i128 {
                            "(-2147483647 - 1)".to_string()
                        } else if mag <= i32::MAX as u128 {
                            format!("(-{mag})")
                        } else {
                            format!("((int32_t)(-{mag}LL))")
                        }
                    }
                    _ => {
                        if *v == i64::MIN as i128 {
                            "(-9223372036854775807LL - 1LL)".to_string()
                        } else if mag <= i32::MAX as u128 {
                            format!("(-{mag})")
                        } else {
                            format!("(-{mag}LL)")
                        }
                    }
                }
            }
        }
    }
}

fn format_c_int_lit(v: u64, ty: TypeId) -> String {
    let mut out = String::with_capacity(24);
    write_c_int_lit(v, ty, &mut out);
    out
}

fn write_c_int_lit(v: u64, ty: TypeId, out: &mut String) {
    match ty {
        TypeId::U64 => {
            let _ = write!(out, "{v}ULL");
        }
        TypeId::I64 => {
            if v <= i64::MAX as u64 {
                let _ = write!(out, "{v}LL");
            } else {
                let _ = write!(out, "(int64_t){v}ULL");
            }
        }
        TypeId::U32 => {
            if v <= u32::MAX as u64 {
                let _ = write!(out, "{v}U");
            } else {
                let _ = write!(out, "(uint32_t){v}ULL");
            }
        }
        TypeId::USIZE => {
            if v <= u32::MAX as u64 {
                let _ = write!(out, "(size_t){v}u");
            } else {
                let _ = write!(out, "(size_t){v}ULL");
            }
        }
        _ => {
            if v <= i32::MAX as u64 {
                let _ = write!(out, "{v}");
            } else if v <= u32::MAX as u64 {
                let _ = write!(out, "{v}U");
            } else if v <= i64::MAX as u64 {
                let _ = write!(out, "{v}LL");
            } else {
                let _ = write!(out, "{v}ULL");
            }
        }
    }
}

fn format_c_float_lit(v: f64, ty: TypeId) -> String {
    let mut out = String::with_capacity(24);
    write_c_float_lit(v, ty, &mut out);
    out
}

fn write_c_float_lit(v: f64, ty: TypeId, out: &mut String) {
    let is_f32 = ty == TypeId::F32;
    if v.is_nan() {
        out.push_str(if is_f32 {
            "(0.0f / 0.0f)"
        } else {
            "(0.0 / 0.0)"
        });
        return;
    }
    if v.is_infinite() {
        let sign = if v.is_sign_negative() { "-" } else { "" };
        if is_f32 {
            let _ = write!(out, "({sign}1.0f / 0.0f)");
        } else {
            let _ = write!(out, "({sign}1.0 / 0.0)");
        }
        return;
    }
    let start = out.len();
    let _ = write!(out, "{v}");
    let written = &out.as_bytes()[start..];
    if !written.iter().any(|&b| b == b'.' || b == b'e' || b == b'E') {
        out.push_str(".0");
    }
    if is_f32 {
        out.push('f');
    }
}

fn write_c_char_lit(c: u8, out: &mut String) {
    match c {
        b'\'' => out.push_str("'\\''"),
        b'\\' => out.push_str("'\\\\'"),
        b'\n' => out.push_str("'\\n'"),
        b'\r' => out.push_str("'\\r'"),
        b'\t' => out.push_str("'\\t'"),
        0 => out.push_str("'\\0'"),
        0x20..=0x7E => {
            out.push('\'');
            out.push(c as char);
            out.push('\'');
        }
        _ => {
            let _ = write!(out, "(uint8_t)0x{c:02X}u");
        }
    }
}

fn escape_c_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    write_escaped_c_string(s, &mut out);
    out
}

fn write_escaped_c_string(s: &str, out: &mut String) {
    for &b in s.as_bytes() {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0 => out.push_str("\\000"),
            0x20..=0x7E => out.push(b as char),
            _ => {
                // Octal 3-digit escape is unambiguous in C99 (unlike \xHH which greedily consumes hex digits).
                let _ = write!(out, "\\{:03o}", b);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Expr, Item, Param, Stmt, TypeNode};
    use crate::symbols::{FnId, FnInfo};

    fn dummy_span() -> Span {
        Span::new(0, 1)
    }

    #[test]
    fn generates_freestanding_without_stdlib_or_stdio() {
        let mut sources = SourceMap::new();
        let file_id = sources.add_file("blink.kn", "fn main() -> i32 { return 0; }\n".to_string());
        let mut interner = Interner::new();
        let mut ast = Ast::with_capacity(file_id, 32);

        let gpio_sym = interner.intern("GpioRegs");
        let odr_sym = interner.intern("odr");
        let main_sym = interner.intern("main");
        let scratch_sym = interner.intern("scratch");
        let buf_sym = interner.intern("buf");

        let ret_expr = ast.alloc_expr(Expr {
            kind: ExprKind::IntLit(0),
            span: dummy_span(),
        });
        let ret_stmt = ast.alloc_stmt(Stmt {
            kind: StmtKind::Return {
                value: Some(ret_expr),
            },
            span: dummy_span(),
        });

        let arena_ident = ast.alloc_expr(Expr {
            kind: ExprKind::Ident(scratch_sym),
            span: dummy_span(),
        });
        let u32_tn = ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Prim(PrimType::U32),
            span: dummy_span(),
        });
        let cnt_expr = ast.alloc_expr(Expr {
            kind: ExprKind::IntLit(16),
            span: dummy_span(),
        });
        let alloc_expr = ast.alloc_expr(Expr {
            kind: ExprKind::ArenaAlloc {
                arena: arena_ident,
                ty: u32_tn,
                count: Some(cnt_expr),
            },
            span: dummy_span(),
        });
        let var_stmt = ast.alloc_stmt(Stmt {
            kind: StmtKind::VarDecl {
                name: buf_sym,
                ty: None,
                init: alloc_expr,
            },
            span: dummy_span(),
        });
        let arena_body_start = ast.extra_stmts.len() as u32;
        ast.extra_stmts.push(var_stmt);
        ast.extra_stmts.push(ret_stmt);
        let arena_body = ast.alloc_stmt(Stmt {
            kind: StmtKind::Block {
                stmts: IdRange::new(arena_body_start, 2),
            },
            span: dummy_span(),
        });
        let size_expr = ast.alloc_expr(Expr {
            kind: ExprKind::MemSizeLit(256),
            span: dummy_span(),
        });
        let arena_stmt = ast.alloc_stmt(Stmt {
            kind: StmtKind::Arena {
                name: scratch_sym,
                size: size_expr,
                body: arena_body,
            },
            span: dummy_span(),
        });
        let fn_body_start = ast.extra_stmts.len() as u32;
        ast.extra_stmts.push(arena_stmt);
        let fn_body = ast.alloc_stmt(Stmt {
            kind: StmtKind::Block {
                stmts: IdRange::new(fn_body_start, 1),
            },
            span: dummy_span(),
        });
        let i32_tn = ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Prim(PrimType::I32),
            span: dummy_span(),
        });
        let main_item = ast.alloc_item(Item {
            kind: ItemKind::Fn {
                attrs: IdRange::empty(),
                name: main_sym,
                params: IdRange::empty(),
                ret_type: Some(i32_tn),
                body: fn_body,
            },
            span: dummy_span(),
        });
        ast.top_items.push(main_item);

        let mut sema = SemaResult::empty(&ast);
        if let Some((sid, _)) = sema
            .types
            .register_struct(gpio_sym, false, true, dummy_span())
        {
            sema.types
                .set_struct_fields(sid, vec![(odr_sym, TypeId::U32, dummy_span())]);
        }
        let slice_u32 = sema.types.make_slice(TypeId::U32);
        sema.expr_types[ret_expr.0 as usize] = TypeId::I32;
        sema.expr_types[arena_ident.0 as usize] = TypeId::ARENA;
        sema.expr_types[cnt_expr.0 as usize] = TypeId::USIZE;
        sema.expr_types[alloc_expr.0 as usize] = slice_u32;
        sema.stmt_var_types[var_stmt.0 as usize] = slice_u32;
        sema.stmt_arena_sizes[arena_stmt.0 as usize] = 256;
        sema.fns.push(FnInfo {
            id: FnId(0),
            name: main_sym,
            item_id: main_item,
            is_extern: false,
            is_variadic: false,
            abi: None,
            params: vec![],
            ret_type: TypeId::I32,
            no_alloc: false,
            no_alloc_span: None,
            max_mem: None,
            allocates_directly: true,
            alloc_span: None,
            span: dummy_span(),
        });
        sema.fn_by_name.insert(main_sym, FnId(0));

        let c_code = generate_c(
            &ast,
            &sema,
            &interner,
            &sources,
            CodegenOptions {
                freestanding: true,
                emit_line_directives: false,
            },
        );

        assert!(!c_code.contains("<stdlib.h>"));
        assert!(!c_code.contains("<stdio.h>"));
        assert!(!c_code.contains("malloc"));
        assert!(!c_code.contains("free("));
        assert!(c_code.contains("KINET_PACKED"));
        assert!(c_code.contains("_kinet_arena_buf_0[256u]"));
        assert!(c_code.contains("kinet_arena_destroy(&_kinet_arena_scratch_0);"));
        assert!(c_code.contains("int main(void)"));
    }

    #[test]
    fn generates_soa_transform_and_heap_arena() {
        let mut sources = SourceMap::new();
        let file_id = sources.add_file("soa.kn", "soa struct Inimigo {}\n".to_string());
        let mut interner = Interner::new();
        let mut ast = Ast::with_capacity(file_id, 64);

        let inimigo_sym = interner.intern("Inimigo");
        let x_sym = interner.intern("x");
        let vida_sym = interner.intern("vida");
        let update_sym = interner.intern("atualizar");
        let lista_sym = interner.intern("lista");
        let dt_sym = interner.intern("dt");
        let i_sym = interner.intern("i");

        // Body: lista[i].x += 10.0 * dt;
        let lista_e = ast.alloc_expr(Expr {
            kind: ExprKind::Ident(lista_sym),
            span: dummy_span(),
        });
        let i_e = ast.alloc_expr(Expr {
            kind: ExprKind::Ident(i_sym),
            span: dummy_span(),
        });
        let idx_e = ast.alloc_expr(Expr {
            kind: ExprKind::Index {
                target: lista_e,
                index: i_e,
            },
            span: dummy_span(),
        });
        let field_e = ast.alloc_expr(Expr {
            kind: ExprKind::Field {
                target: idx_e,
                name: x_sym,
            },
            span: dummy_span(),
        });
        let ten_e = ast.alloc_expr(Expr {
            kind: ExprKind::FloatLit(10.0),
            span: dummy_span(),
        });
        let dt_e = ast.alloc_expr(Expr {
            kind: ExprKind::Ident(dt_sym),
            span: dummy_span(),
        });
        let mul_e = ast.alloc_expr(Expr {
            kind: ExprKind::Binary {
                op: BinOp::Mul,
                lhs: ten_e,
                rhs: dt_e,
            },
            span: dummy_span(),
        });
        let assign_e = ast.alloc_expr(Expr {
            kind: ExprKind::Assign {
                op: AssignOp::AddAssign,
                target: field_e,
                value: mul_e,
            },
            span: dummy_span(),
        });
        let assign_s = ast.alloc_stmt(Stmt {
            kind: StmtKind::Expr(assign_e),
            span: dummy_span(),
        });
        let zero_e = ast.alloc_expr(Expr {
            kind: ExprKind::IntLit(0),
            span: dummy_span(),
        });
        let i_decl = ast.alloc_stmt(Stmt {
            kind: StmtKind::VarDecl {
                name: i_sym,
                ty: None,
                init: zero_e,
            },
            span: dummy_span(),
        });
        let bstart = ast.extra_stmts.len() as u32;
        ast.extra_stmts.push(i_decl);
        ast.extra_stmts.push(assign_s);
        let body = ast.alloc_stmt(Stmt {
            kind: StmtKind::Block {
                stmts: IdRange::new(bstart, 2),
            },
            span: dummy_span(),
        });

        let inimigo_tn = ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Named(inimigo_sym),
            span: dummy_span(),
        });
        let slice_tn = ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Slice { inner: inimigo_tn },
            span: dummy_span(),
        });
        let f32_tn = ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Prim(PrimType::F32),
            span: dummy_span(),
        });
        let pstart = ast.params.len() as u32;
        ast.params.push(Param {
            name: lista_sym,
            ty: slice_tn,
            span: dummy_span(),
        });
        ast.params.push(Param {
            name: dt_sym,
            ty: f32_tn,
            span: dummy_span(),
        });
        let fn_item = ast.alloc_item(Item {
            kind: ItemKind::Fn {
                attrs: IdRange::empty(),
                name: update_sym,
                params: IdRange::new(pstart, 2),
                ret_type: None,
                body,
            },
            span: dummy_span(),
        });
        ast.top_items.push(fn_item);

        let mut sema = SemaResult::empty(&ast);
        let Some((sid, struct_tid)) =
            sema.types
                .register_struct(inimigo_sym, true, false, dummy_span())
        else {
            return;
        };
        sema.types.set_struct_fields(
            sid,
            vec![
                (x_sym, TypeId::F32, dummy_span()),
                (vida_sym, TypeId::I32, dummy_span()),
            ],
        );
        let soa_slice_ty = sema.types.make_slice(struct_tid);

        sema.expr_types[lista_e.0 as usize] = soa_slice_ty;
        sema.expr_types[i_e.0 as usize] = TypeId::USIZE;
        sema.expr_types[idx_e.0 as usize] = struct_tid;
        sema.expr_types[field_e.0 as usize] = TypeId::F32;
        sema.expr_types[ten_e.0 as usize] = TypeId::F32;
        sema.expr_types[dt_e.0 as usize] = TypeId::F32;
        sema.expr_types[mul_e.0 as usize] = TypeId::F32;
        sema.expr_types[assign_e.0 as usize] = TypeId::F32;
        sema.expr_types[zero_e.0 as usize] = TypeId::USIZE;
        sema.stmt_var_types[i_decl.0 as usize] = TypeId::USIZE;
        sema.fns.push(FnInfo {
            id: FnId(0),
            name: update_sym,
            item_id: fn_item,
            is_extern: false,
            is_variadic: false,
            abi: None,
            params: vec![(lista_sym, soa_slice_ty), (dt_sym, TypeId::F32)],
            ret_type: TypeId::VOID,
            no_alloc: true,
            no_alloc_span: None,
            max_mem: None,
            allocates_directly: false,
            alloc_span: None,
            span: dummy_span(),
        });
        sema.fn_by_name.insert(update_sym, FnId(0));

        let c_code = generate_c(
            &ast,
            &sema,
            &interner,
            &sources,
            CodegenOptions {
                freestanding: false,
                emit_line_directives: true,
            },
        );

        assert!(c_code.contains("typedef struct {\n    size_t len;\n    float* x;\n    int32_t* vida;\n} KinetSoA_Inimigo;"));
        assert!(c_code.contains("kinet_soa_alloc_Inimigo"));
        assert!(c_code.contains("lista.x[i] += (10.0f * dt);"));
        assert!(c_code.contains("#line 1 \"soa.kn\""));
        assert!(c_code.contains("<stdlib.h>"));
        assert!(!c_code.contains("<stdio.h>"));
    }

    fn compile_kinet_to_c_checked(name: &str, src: &str, opts: CodegenOptions) -> String {
        let mut sources = SourceMap::new();
        let file_id = sources.add_file(name, src.to_string());
        let mut interner = Interner::new();
        let mut diags = crate::diagnostics::DiagnosticBag::new();

        let tokens = crate::lexer::lex(file_id, src, &mut diags);
        assert!(!diags.has_errors(), "lex errors in {name}: {diags:?}");

        let ast = crate::parser::parse(file_id, src, &tokens, &mut interner, &mut diags);
        assert!(!diags.has_errors(), "parse errors in {name}: {diags:?}");

        let sema = crate::sema::analyze(&ast, &interner, &mut diags);
        assert!(!diags.has_errors(), "sema errors in {name}: {diags:?}");

        generate_c(&ast, &sema, &interner, &sources, opts)
    }

    fn gcc_check_c(tag: &str, c_code: &str, freestanding: bool, run_exe: bool) -> Option<String> {
        let mut dir = std::env::temp_dir();
        dir.push("kinetc_codegen_tests");
        if std::fs::create_dir_all(&dir).is_err() {
            return None;
        }
        let c_path = dir.join(format!("{tag}.c"));
        let out_path = if freestanding {
            dir.join(format!("{tag}.o"))
        } else {
            dir.join(format!("{tag}.exe"))
        };
        if std::fs::write(&c_path, c_code).is_err() {
            return None;
        }

        let mut cmd = std::process::Command::new("gcc");
        cmd.arg("-std=c99")
            .arg("-Wall")
            .arg("-Wextra")
            .arg("-Werror");
        if freestanding {
            cmd.arg("-ffreestanding").arg("-c");
        }
        cmd.arg(&c_path).arg("-o").arg(&out_path);

        let Ok(output) = cmd.output() else {
            return None;
        };
        assert!(
            output.status.success(),
            "gcc failed for {tag}:\nstdout: {}\nstderr: {}\n--- C CODE ---\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            c_code
        );

        if run_exe && !freestanding {
            if let Ok(run_out) = std::process::Command::new(&out_path).output() {
                assert!(
                    run_out.status.success(),
                    "executable {tag} exited with {:?}",
                    run_out.status.code()
                );
                return Some(String::from_utf8_lossy(&run_out.stdout).into_owned());
            }
        }
        Some(String::new())
    }

    #[test]
    fn end_to_end_example_hello_compiles_warning_free() {
        let src = include_str!("../examples/hello.kn");
        let c_code = compile_kinet_to_c_checked(
            "examples/hello.kn",
            src,
            CodegenOptions {
                freestanding: false,
                emit_line_directives: false,
            },
        );
        assert!(c_code.contains("extern int printf(const char* fmt, ...);"));
        assert!(c_code.contains("int main(void)"));
        if let Some(stdout) = gcc_check_c("hello", &c_code, false, true) {
            assert!(stdout.contains("Hello from Kinet!"), "stdout was: {stdout}");
        }
    }

    #[test]
    fn end_to_end_example_game_soa_arena_compiles_and_runs_warning_free() {
        let src = include_str!("../examples/game_soa_arena.kn");
        let c_code = compile_kinet_to_c_checked(
            "examples/game_soa_arena.kn",
            src,
            CodegenOptions {
                freestanding: false,
                emit_line_directives: false,
            },
        );
        assert!(c_code.contains("KinetSoA_Inimigo"));
        assert!(c_code.contains("kinet_soa_alloc_Inimigo"));
        assert!(c_code.contains("lista.x[i] +="));
        assert!(c_code.contains("kinet_arena_init_heap"));
        assert!(c_code.contains("kinet_arena_destroy(&_kinet_arena_fase1_0);"));
        if let Some(stdout) = gcc_check_c("game_soa_arena", &c_code, false, true) {
            assert!(
                stdout.contains("Inimigos=100000"),
                "unexpected stdout: {stdout}"
            );
        }
    }

    #[test]
    fn end_to_end_example_blink_baremetal_freestanding_compiles_warning_free() {
        let src = include_str!("../examples/blink_baremetal.kn");
        let c_code = compile_kinet_to_c_checked(
            "examples/blink_baremetal.kn",
            src,
            CodegenOptions {
                freestanding: true,
                emit_line_directives: false,
            },
        );
        assert!(!c_code.contains("<stdlib.h>"));
        assert!(!c_code.contains("<stdio.h>"));
        assert!(!c_code.contains("malloc"));
        assert!(!c_code.contains("free("));
        assert!(c_code.contains("KINET_PACKED"));
        assert!(c_code.contains("volatile uint32_t*"));
        assert!(c_code.contains("volatile GpioRegs*"));
        assert!(c_code.contains("regs->moder"));
        let _ = gcc_check_c("blink_baremetal", &c_code, true, false);
    }

    #[test]
    fn arena_cleanup_on_return_break_continue_compiles_warning_free() {
        let src = r#"
fn test_cleanup(limit: i32) -> i32 {
    var acc: i32 = 0;
    arena outer(128KB) {
        var nums = outer.alloc(i32, 16);
        for (var i: usize = 0; i < nums.len; i++) {
            nums[i] = i as i32;
        }
        var k: i32 = 0;
        while (k < limit) {
            k++;
            arena inner(512B) {
                var tmp = inner.alloc(i32, 4);
                tmp[0] = k;
                if (k == 2) {
                    continue;
                }
                if (k == 4) {
                    break;
                }
                if (k == 10) {
                    return acc + tmp[0];
                }
                acc += tmp[0] + nums[0];
            }
        }
        return acc;
    }
}

fn main() -> i32 {
    var r: i32 = test_cleanup(6);
    if (r == 4) {
        return 0;
    }
    return 1;
}
"#;
        let c_code = compile_kinet_to_c_checked(
            "arena_cleanup.kn",
            src,
            CodegenOptions {
                freestanding: false,
                emit_line_directives: true,
            },
        );
        assert!(c_code.contains("kinet_arena_init_heap"));
        assert!(c_code.contains("_kinet_arena_buf_0[512u]"));
        assert!(c_code.contains("kinet_arena_destroy(&_kinet_arena_inner_1);"));
        assert!(c_code.contains("kinet_arena_destroy(&_kinet_arena_outer_0);"));
        assert!(c_code.contains("#line "));
        let _ = gcc_check_c("arena_cleanup", &c_code, false, true);
    }
}
