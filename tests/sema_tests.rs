use kinetc::ast::{
    AssignOp, Ast, Attribute, BinOp, Expr, ExprId, ExprKind, IdRange, Item, ItemId, ItemKind,
    Param, PostfixOp, PrimType, Stmt, StmtId, StmtKind, StructField, StructInitField, TypeNode,
    TypeNodeId, TypeNodeKind, UnaryOp,
};
use kinetc::diagnostics::DiagnosticBag;
use kinetc::interner::{Interner, SymbolId};
use kinetc::sema::{analyze, SemaResult};
use kinetc::source::{FileId, Span};
use kinetc::types::TypeId;

/// Minimal AST builder for sema unit tests.
struct Builder {
    ast: Ast,
    interner: Interner,
    next_offset: u32,
}

impl Builder {
    fn new() -> Self {
        Self {
            ast: Ast::with_capacity(FileId(0), 128),
            interner: Interner::new(),
            next_offset: 1,
        }
    }

    fn span(&mut self) -> Span {
        let s = Span::new(self.next_offset, 4);
        self.next_offset += 5;
        s
    }

    fn sym(&mut self, s: &str) -> SymbolId {
        self.interner.intern(s)
    }

    fn ty_prim(&mut self, p: PrimType) -> TypeNodeId {
        let sp = self.span();
        self.ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Prim(p),
            span: sp,
        })
    }

    fn ty_named(&mut self, name: &str) -> TypeNodeId {
        let sym = self.sym(name);
        let sp = self.span();
        self.ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Named(sym),
            span: sp,
        })
    }

    fn ty_ptr(&mut self, inner: TypeNodeId, is_volatile: bool) -> TypeNodeId {
        let sp = self.span();
        self.ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Pointer { is_volatile, inner },
            span: sp,
        })
    }

    fn ty_slice(&mut self, inner: TypeNodeId) -> TypeNodeId {
        let sp = self.span();
        self.ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Slice { inner },
            span: sp,
        })
    }

    fn ty_array(&mut self, len: u64, inner: TypeNodeId) -> TypeNodeId {
        let sp = self.span();
        self.ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Array { len, inner },
            span: sp,
        })
    }

    fn ty_error(&mut self) -> TypeNodeId {
        let sp = self.span();
        self.ast.alloc_type(TypeNode {
            kind: TypeNodeKind::Error,
            span: sp,
        })
    }

    fn expr(&mut self, kind: ExprKind) -> ExprId {
        let sp = self.span();
        self.ast.alloc_expr(Expr { kind, span: sp })
    }

    fn int(&mut self, v: u64) -> ExprId {
        self.expr(ExprKind::IntLit(v))
    }

    fn float(&mut self, v: f64) -> ExprId {
        self.expr(ExprKind::FloatLit(v))
    }

    fn mem(&mut self, bytes: u64) -> ExprId {
        self.expr(ExprKind::MemSizeLit(bytes))
    }

    fn bool_lit(&mut self, b: bool) -> ExprId {
        self.expr(ExprKind::BoolLit(b))
    }

    fn null(&mut self) -> ExprId {
        self.expr(ExprKind::NullLit)
    }

    fn ident(&mut self, name: &str) -> ExprId {
        let sym = self.sym(name);
        self.expr(ExprKind::Ident(sym))
    }

    fn binary(&mut self, op: BinOp, lhs: ExprId, rhs: ExprId) -> ExprId {
        self.expr(ExprKind::Binary { op, lhs, rhs })
    }

    fn assign(&mut self, op: AssignOp, target: ExprId, value: ExprId) -> ExprId {
        self.expr(ExprKind::Assign { op, target, value })
    }

    fn unary(&mut self, op: UnaryOp, operand: ExprId) -> ExprId {
        self.expr(ExprKind::Unary { op, operand })
    }

    fn postfix(&mut self, op: PostfixOp, operand: ExprId) -> ExprId {
        self.expr(ExprKind::Postfix { op, operand })
    }

    fn cast(&mut self, expr: ExprId, ty: TypeNodeId) -> ExprId {
        self.expr(ExprKind::Cast { expr, ty })
    }

    fn call(&mut self, callee_name: &str, args: &[ExprId]) -> ExprId {
        let callee = self.ident(callee_name);
        let start = self.ast.extra_exprs.len() as u32;
        self.ast.extra_exprs.extend_from_slice(args);
        let range = IdRange::new(start, args.len() as u32);
        self.expr(ExprKind::Call {
            callee,
            args: range,
        })
    }

    fn arena_alloc(&mut self, arena_name: &str, ty: TypeNodeId, count: Option<ExprId>) -> ExprId {
        let arena = self.ident(arena_name);
        self.expr(ExprKind::ArenaAlloc { arena, ty, count })
    }

    fn index(&mut self, target: ExprId, index: ExprId) -> ExprId {
        self.expr(ExprKind::Index { target, index })
    }

    fn field(&mut self, target: ExprId, name: &str) -> ExprId {
        let sym = self.sym(name);
        self.expr(ExprKind::Field { target, name: sym })
    }

    fn struct_init(&mut self, name: &str, fields: &[(&str, ExprId)]) -> ExprId {
        let sname = self.sym(name);
        let start = self.ast.struct_init_fields.len() as u32;
        for &(fname, val) in fields {
            let fsym = self.sym(fname);
            let fsp = self.span();
            self.ast.struct_init_fields.push(StructInitField {
                name: fsym,
                value: val,
                span: fsp,
            });
        }
        let range = IdRange::new(start, fields.len() as u32);
        self.expr(ExprKind::StructInit {
            name: sname,
            fields: range,
        })
    }

    fn stmt(&mut self, kind: StmtKind) -> StmtId {
        let sp = self.span();
        self.ast.alloc_stmt(Stmt { kind, span: sp })
    }

    fn block(&mut self, stmts: &[StmtId]) -> StmtId {
        let start = self.ast.extra_stmts.len() as u32;
        self.ast.extra_stmts.extend_from_slice(stmts);
        let range = IdRange::new(start, stmts.len() as u32);
        self.stmt(StmtKind::Block { stmts: range })
    }

    fn var_decl(&mut self, name: &str, ty: Option<TypeNodeId>, init: ExprId) -> StmtId {
        let sym = self.sym(name);
        self.stmt(StmtKind::VarDecl {
            name: sym,
            ty,
            init,
        })
    }

    fn const_decl(&mut self, name: &str, ty: Option<TypeNodeId>, init: ExprId) -> StmtId {
        let sym = self.sym(name);
        self.stmt(StmtKind::ConstDecl {
            name: sym,
            ty,
            init,
        })
    }

    fn arena_stmt(&mut self, name: &str, size: ExprId, body: StmtId) -> StmtId {
        let sym = self.sym(name);
        self.stmt(StmtKind::Arena {
            name: sym,
            size,
            body,
        })
    }

    fn ret(&mut self, value: Option<ExprId>) -> StmtId {
        self.stmt(StmtKind::Return { value })
    }

    fn expr_stmt(&mut self, e: ExprId) -> StmtId {
        self.stmt(StmtKind::Expr(e))
    }

    fn push_attrs(&mut self, attrs: &[(&str, Vec<ExprId>)]) -> IdRange {
        let start = self.ast.attrs.len() as u32;
        for (name, args) in attrs {
            let sym = self.sym(name);
            let a_start = self.ast.extra_exprs.len() as u32;
            self.ast.extra_exprs.extend_from_slice(args);
            let a_range = IdRange::new(a_start, args.len() as u32);
            let sp = self.span();
            self.ast.attrs.push(Attribute {
                name: sym,
                args: a_range,
                span: sp,
            });
        }
        IdRange::new(start, attrs.len() as u32)
    }

    fn add_struct(
        &mut self,
        name: &str,
        is_soa: bool,
        attrs: &[(&str, Vec<ExprId>)],
        fields: &[(&str, TypeNodeId)],
    ) -> ItemId {
        let attr_range = self.push_attrs(attrs);
        let sname = self.sym(name);
        let f_start = self.ast.fields.len() as u32;
        for &(fname, fty) in fields {
            let fsym = self.sym(fname);
            let fsp = self.span();
            self.ast.fields.push(StructField {
                name: fsym,
                ty: fty,
                span: fsp,
            });
        }
        let f_range = IdRange::new(f_start, fields.len() as u32);
        let sp = self.span();
        let id = self.ast.alloc_item(Item {
            kind: ItemKind::Struct {
                attrs: attr_range,
                is_soa,
                name: sname,
                fields: f_range,
            },
            span: sp,
        });
        self.ast.top_items.push(id);
        id
    }

    fn add_const(&mut self, name: &str, ty: Option<TypeNodeId>, value: ExprId) -> ItemId {
        let sym = self.sym(name);
        let sp = self.span();
        let id = self.ast.alloc_item(Item {
            kind: ItemKind::Const {
                name: sym,
                ty,
                value,
            },
            span: sp,
        });
        self.ast.top_items.push(id);
        id
    }

    fn add_extern_fn(
        &mut self,
        abi: &str,
        name: &str,
        params: &[(&str, TypeNodeId)],
        ret_type: Option<TypeNodeId>,
        is_variadic: bool,
    ) -> ItemId {
        let abi_sym = self.sym(abi);
        let fn_sym = self.sym(name);
        let p_start = self.ast.params.len() as u32;
        for &(pname, pty) in params {
            let psym = self.sym(pname);
            let psp = self.span();
            self.ast.params.push(Param {
                name: psym,
                ty: pty,
                span: psp,
            });
        }
        let p_range = IdRange::new(p_start, params.len() as u32);
        let sp = self.span();
        let id = self.ast.alloc_item(Item {
            kind: ItemKind::ExternFn {
                abi: abi_sym,
                name: fn_sym,
                params: p_range,
                ret_type,
                is_variadic,
            },
            span: sp,
        });
        self.ast.top_items.push(id);
        id
    }

    fn add_fn(
        &mut self,
        name: &str,
        attrs: &[(&str, Vec<ExprId>)],
        params: &[(&str, TypeNodeId)],
        ret_type: Option<TypeNodeId>,
        body: StmtId,
    ) -> ItemId {
        let attr_range = self.push_attrs(attrs);
        let fn_sym = self.sym(name);
        let p_start = self.ast.params.len() as u32;
        for &(pname, pty) in params {
            let psym = self.sym(pname);
            let psp = self.span();
            self.ast.params.push(Param {
                name: psym,
                ty: pty,
                span: psp,
            });
        }
        let p_range = IdRange::new(p_start, params.len() as u32);
        let sp = self.span();
        let id = self.ast.alloc_item(Item {
            kind: ItemKind::Fn {
                attrs: attr_range,
                name: fn_sym,
                params: p_range,
                ret_type,
                body,
            },
            span: sp,
        });
        self.ast.top_items.push(id);
        id
    }

    fn run(self) -> (SemaResult, DiagnosticBag, Interner) {
        let mut diags = DiagnosticBag::new();
        let res = analyze(&self.ast, &self.interner, &mut diags);
        (res, diags, self.interner)
    }
}

#[test]
fn e0401_direct_return_arena_slice() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ret_t = b.ty_slice(i32_t);
    let n = b.int(16);
    let alloc = b.arena_alloc("tmp", i32_t, Some(n));
    let v = b.var_decl("s", None, alloc);
    let s_ref = b.ident("s");
    let r = b.ret(Some(s_ref));
    let abody = b.block(&[v, r]);
    let sz = b.mem(4096);
    let arena = b.arena_stmt("tmp", sz, abody);
    let body = b.block(&[arena]);
    b.add_fn("bad_slice", &[], &[], Some(ret_t), body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0401_direct_return_arena_ptr() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ret_t = b.ty_ptr(i32_t, false);
    let alloc = b.arena_alloc("tmp", i32_t, None);
    let r = b.ret(Some(alloc));
    let abody = b.block(&[r]);
    let sz = b.mem(1024);
    let arena = b.arena_stmt("tmp", sz, abody);
    let body = b.block(&[arena]);
    b.add_fn("bad_ptr", &[], &[], Some(ret_t), body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0401_assign_arena_ptr_to_outer_var() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ptr_i32 = b.ty_ptr(i32_t, false);
    let null_e = b.null();
    let outer_decl = b.var_decl("outer", Some(ptr_i32), null_e);

    let alloc = b.arena_alloc("tmp", i32_t, None);
    let outer_ref = b.ident("outer");
    let assign_e = b.assign(AssignOp::Assign, outer_ref, alloc);
    let assign_s = b.expr_stmt(assign_e);
    let abody = b.block(&[assign_s]);
    let sz = b.mem(1024);
    let arena = b.arena_stmt("tmp", sz, abody);

    let body = b.block(&[outer_decl, arena]);
    b.add_fn("escape_outer", &[], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0401_store_arena_ptr_into_external_struct_field() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ptr_i32 = b.ty_ptr(i32_t, false);
    b.add_struct("Holder", false, &[], &[("p", ptr_i32)]);

    let null_e = b.null();
    let init_h = b.struct_init("Holder", &[("p", null_e)]);
    let h_decl = b.var_decl("h", None, init_h);

    let alloc = b.arena_alloc("tmp", i32_t, None);
    let h_ref = b.ident("h");
    let h_p = b.field(h_ref, "p");
    let asgn = b.assign(AssignOp::Assign, h_p, alloc);
    let asgn_s = b.expr_stmt(asgn);
    let abody = b.block(&[asgn_s]);
    let sz = b.mem(1024);
    let arena = b.arena_stmt("tmp", sz, abody);

    let body = b.block(&[h_decl, arena]);
    b.add_fn("escape_struct_field", &[], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0401_store_arena_ptr_through_param_ptr() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ptr_i32 = b.ty_ptr(i32_t, false);
    let ptr_ptr_i32 = b.ty_ptr(ptr_i32, false);

    let alloc = b.arena_alloc("tmp", i32_t, None);
    let out_ref = b.ident("out");
    let deref_out = b.unary(UnaryOp::Deref, out_ref);
    let asgn = b.assign(AssignOp::Assign, deref_out, alloc);
    let asgn_s = b.expr_stmt(asgn);
    let abody = b.block(&[asgn_s]);
    let sz = b.mem(1024);
    let arena = b.arena_stmt("tmp", sz, abody);

    let body = b.block(&[arena]);
    b.add_fn("escape_param", &[], &[("out", ptr_ptr_i32)], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0401_indirect_escape_via_local_alias() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ptr_i32 = b.ty_ptr(i32_t, false);
    let null_e = b.null();
    let outer_decl = b.var_decl("outer", Some(ptr_i32), null_e);

    let alloc = b.arena_alloc("tmp", i32_t, None);
    let p_decl = b.var_decl("p", None, alloc);
    let p_ref = b.ident("p");
    let q_decl = b.var_decl("q", None, p_ref);
    let q_ref = b.ident("q");
    let outer_ref = b.ident("outer");
    let asgn = b.assign(AssignOp::Assign, outer_ref, q_ref);
    let asgn_s = b.expr_stmt(asgn);

    let abody = b.block(&[p_decl, q_decl, asgn_s]);
    let sz = b.mem(1024);
    let arena = b.arena_stmt("tmp", sz, abody);
    let body = b.block(&[outer_decl, arena]);
    b.add_fn("escape_alias", &[], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0401_return_struct_containing_arena_ptr() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ptr_i32 = b.ty_ptr(i32_t, false);
    b.add_struct("Boxed", false, &[], &[("ptr", ptr_i32)]);
    let boxed_t = b.ty_named("Boxed");

    let alloc = b.arena_alloc("tmp", i32_t, None);
    let sinit = b.struct_init("Boxed", &[("ptr", alloc)]);
    let r = b.ret(Some(sinit));
    let abody = b.block(&[r]);
    let sz = b.mem(1024);
    let arena = b.arena_stmt("tmp", sz, abody);
    let body = b.block(&[arena]);
    b.add_fn("escape_struct_ret", &[], &[], Some(boxed_t), body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0401_return_addr_of_arena_slice_element() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ptr_i32 = b.ty_ptr(i32_t, false);
    let n = b.int(8);
    let alloc = b.arena_alloc("tmp", i32_t, Some(n));
    let s_decl = b.var_decl("s", None, alloc);
    let s_ref = b.ident("s");
    let zero = b.int(0);
    let elem = b.index(s_ref, zero);
    let addr = b.unary(UnaryOp::AddrOf, elem);
    let r = b.ret(Some(addr));
    let abody = b.block(&[s_decl, r]);
    let sz = b.mem(1024);
    let arena = b.arena_stmt("tmp", sz, abody);
    let body = b.block(&[arena]);
    b.add_fn("escape_elem_addr", &[], &[], Some(ptr_i32), body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0401_return_arena_slice_ptr_field() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ptr_i32 = b.ty_ptr(i32_t, false);
    let n = b.int(8);
    let alloc = b.arena_alloc("tmp", i32_t, Some(n));
    let s_decl = b.var_decl("s", None, alloc);
    let s_ref = b.ident("s");
    let s_ptr = b.field(s_ref, "ptr");
    let r = b.ret(Some(s_ptr));
    let abody = b.block(&[s_decl, r]);
    let sz = b.mem(1024);
    let arena = b.arena_stmt("tmp", sz, abody);
    let body = b.block(&[arena]);
    b.add_fn("escape_slice_ptr", &[], &[], Some(ptr_i32), body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0401_nested_inner_arena_escapes_to_outer_arena_var() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ptr_i32 = b.ty_ptr(i32_t, false);

    let null_e = b.null();
    let p_decl = b.var_decl("p", Some(ptr_i32), null_e);

    let inner_alloc = b.arena_alloc("inner", i32_t, None);
    let p_ref = b.ident("p");
    let asgn = b.assign(AssignOp::Assign, p_ref, inner_alloc);
    let asgn_s = b.expr_stmt(asgn);
    let inner_body = b.block(&[asgn_s]);
    let inner_sz = b.mem(512);
    let inner_arena = b.arena_stmt("inner", inner_sz, inner_body);

    let outer_body = b.block(&[p_decl, inner_arena]);
    let outer_sz = b.mem(2048);
    let outer_arena = b.arena_stmt("outer", outer_sz, outer_body);

    let body = b.block(&[outer_arena]);
    b.add_fn("nested_escape", &[], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0401"),
        "expected E0401, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0402_direct_alloc_in_no_alloc_fn() {
    let mut b = Builder::new();
    let abody = b.block(&[]);
    let sz = b.mem(1024);
    let arena = b.arena_stmt("tmp", sz, abody);
    let body = b.block(&[arena]);
    b.add_fn("tick", &[("no_alloc", vec![])], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0402"),
        "expected E0402, got: {:?}",
        diags.items()
    );
    let msg = &diags.items()[0].message;
    assert!(
        msg.contains("tick"),
        "expected function name in E0402: {msg}"
    );
}

#[test]
fn e0402_transitive_call_chain_no_alloc() {
    let mut b = Builder::new();

    // fn c() { arena a(1KB) {} }
    let c_abody = b.block(&[]);
    let c_sz = b.mem(1024);
    let c_arena = b.arena_stmt("a", c_sz, c_abody);
    let c_body = b.block(&[c_arena]);
    b.add_fn("c", &[], &[], None, c_body);

    // fn b() { c(); }
    let call_c = b.call("c", &[]);
    let call_c_s = b.expr_stmt(call_c);
    let b_body = b.block(&[call_c_s]);
    b.add_fn("b", &[], &[], None, b_body);

    // @no_alloc fn a() { b(); }
    let call_b = b.call("b", &[]);
    let call_b_s = b.expr_stmt(call_b);
    let a_body = b.block(&[call_b_s]);
    b.add_fn("a", &[("no_alloc", vec![])], &[], None, a_body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0402"),
        "expected E0402, got: {:?}",
        diags.items()
    );
    let e = diags.items().iter().find(|d| d.code == "E0402").unwrap();
    assert!(
        e.message.contains("a -> b -> c"),
        "expected exact call chain 'a -> b -> c' in message, got: {}",
        e.message
    );
}

#[test]
fn e0402_mutual_recursion_terminates_and_detects_alloc() {
    let mut b = Builder::new();

    // fn alloc_leaf() { arena a(512B) {} }
    let leaf_abody = b.block(&[]);
    let leaf_sz = b.mem(512);
    let leaf_arena = b.arena_stmt("a", leaf_sz, leaf_abody);
    let leaf_body = b.block(&[leaf_arena]);
    b.add_fn("alloc_leaf", &[], &[], None, leaf_body);

    // fn ping() { pong(); }
    let call_pong = b.call("pong", &[]);
    let s1 = b.expr_stmt(call_pong);
    let ping_body = b.block(&[s1]);
    b.add_fn("ping", &[("no_alloc", vec![])], &[], None, ping_body);

    // fn pong() { ping(); alloc_leaf(); }
    let call_ping = b.call("ping", &[]);
    let s2 = b.expr_stmt(call_ping);
    let call_leaf = b.call("alloc_leaf", &[]);
    let s3 = b.expr_stmt(call_leaf);
    let pong_body = b.block(&[s2, s3]);
    b.add_fn("pong", &[], &[], None, pong_body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0402"),
        "expected E0402, got: {:?}",
        diags.items()
    );
    let e = diags.items().iter().find(|d| d.code == "E0402").unwrap();
    assert!(
        e.message.contains("ping -> pong -> alloc_leaf"),
        "unexpected chain: {}",
        e.message
    );
}

#[test]
fn e0403_max_mem_exceeded_by_arena() {
    let mut b = Builder::new();
    let abody = b.block(&[]);
    let arena_sz = b.mem(8192);
    let arena = b.arena_stmt("buf", arena_sz, abody);
    let body = b.block(&[arena]);
    let limit = b.mem(4096);
    b.add_fn("process", &[("max_mem", vec![limit])], &[], None, body);

    let (res, diags, _) = b.run();
    assert!(
        diags.has_code("E0403"),
        "expected E0403, got: {:?}",
        diags.items()
    );
    assert_eq!(res.fn_mem_usage[0], 8192);
    let e = diags.items().iter().find(|d| d.code == "E0403").unwrap();
    assert!(
        e.message.contains("8192") && e.message.contains("4096"),
        "expected used vs limit in message, got: {}",
        e.message
    );
}

#[test]
fn e0403_max_mem_exceeded_by_locals_plus_arena() {
    let mut b = Builder::new();
    let u64_t = b.ty_prim(PrimType::U64);
    let arr_t = b.ty_array(64, u64_t); // 512 bytes
    let dummy_init = b.expr(ExprKind::Error);
    let local_arr = b.var_decl("scratch", Some(arr_t), dummy_init);

    let abody = b.block(&[]);
    let arena_sz = b.mem(4096);
    let arena = b.arena_stmt("a", arena_sz, abody);
    let body = b.block(&[local_arr, arena]);
    let limit = b.mem(4096);
    b.add_fn("tight", &[("max_mem", vec![limit])], &[], None, body);

    let (res, diags, _) = b.run();
    assert!(
        diags.has_code("E0403"),
        "expected E0403, got: {:?}",
        diags.items()
    );
    assert_eq!(res.fn_mem_usage[0], 4608);
    let e = diags.items().iter().find(|d| d.code == "E0403").unwrap();
    assert!(
        e.message.contains("4608") && e.message.contains("4096"),
        "unexpected message: {}",
        e.message
    );
}

#[test]
fn e0303_var_decl_type_mismatch() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let t = b.bool_lit(true);
    let v = b.var_decl("x", Some(i32_t), t);
    let body = b.block(&[v]);
    b.add_fn("main", &[], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0303"),
        "expected E0303, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0303_binary_op_type_mismatch() {
    let mut b = Builder::new();
    let u8_t = b.ty_prim(PrimType::U8);
    let i32_t = b.ty_prim(PrimType::I32);
    let one = b.int(1);
    let two = b.int(2);
    let v1 = b.var_decl("x", Some(u8_t), one);
    let v2 = b.var_decl("y", Some(i32_t), two);
    let x_ref = b.ident("x");
    let y_ref = b.ident("y");
    let sum = b.binary(BinOp::Add, x_ref, y_ref);
    let v3 = b.var_decl("z", None, sum);
    let body = b.block(&[v1, v2, v3]);
    b.add_fn("main", &[], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0303"),
        "expected E0303, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0304_return_type_mismatch() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let t = b.bool_lit(false);
    let r = b.ret(Some(t));
    let body = b.block(&[r]);
    b.add_fn("bad_ret", &[], &[], Some(i32_t), body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0304"),
        "expected E0304, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0305_call_arity_and_arg_type_mismatch() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let f_body = b.block(&[]);
    b.add_fn("foo", &[], &[("x", i32_t), ("y", i32_t)], None, f_body);

    let a1 = b.int(1);
    let bad_arity = b.call("foo", &[a1]);
    let s1 = b.expr_stmt(bad_arity);

    let b1 = b.int(1);
    let b2 = b.bool_lit(true);
    let bad_type = b.call("foo", &[b1, b2]);
    let s2 = b.expr_stmt(bad_type);

    let m_body = b.block(&[s1, s2]);
    b.add_fn("main", &[], &[], None, m_body);

    let (_, diags, _) = b.run();
    let e0305_count = diags.items().iter().filter(|d| d.code == "E0305").count();
    assert_eq!(
        e0305_count,
        2,
        "expected 2 E0305 diagnostics, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0301_undefined_identifier() {
    let mut b = Builder::new();
    let undef = b.ident("does_not_exist");
    let v = b.var_decl("x", None, undef);
    let body = b.block(&[v]);
    b.add_fn("main", &[], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0301"),
        "expected E0301, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0308_const_reassignment() {
    let mut b = Builder::new();
    let val = b.int(10);
    let c = b.const_decl("LIMIT", None, val);
    let cref = b.ident("LIMIT");
    let val2 = b.int(20);
    let asgn = b.assign(AssignOp::Assign, cref, val2);
    let s = b.expr_stmt(asgn);
    let body = b.block(&[c, s]);
    b.add_fn("main", &[], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0308"),
        "expected E0308, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0312_break_and_continue_outside_loop() {
    let mut b = Builder::new();
    let brk = b.stmt(StmtKind::Break);
    let cont = b.stmt(StmtKind::Continue);
    let body = b.block(&[brk, cont]);
    b.add_fn("main", &[], &[], None, body);

    let (_, diags, _) = b.run();
    let count = diags.items().iter().filter(|d| d.code == "E0312").count();
    assert_eq!(
        count,
        2,
        "expected 2 E0312 errors, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0302_duplicate_struct_field_and_fn() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    b.add_struct("Dup", false, &[], &[("x", i32_t), ("x", i32_t)]);
    b.add_struct("Dup", false, &[], &[]);
    let body1 = b.block(&[]);
    let body2 = b.block(&[]);
    b.add_fn("same", &[], &[], None, body1);
    b.add_fn("same", &[], &[], None, body2);

    let (_, diags, _) = b.run();
    let count = diags.items().iter().filter(|d| d.code == "E0302").count();
    assert_eq!(
        count,
        3,
        "expected 3 E0302 errors, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0313_recursive_struct_rejected() {
    let mut b = Builder::new();
    let node_t = b.ty_named("Node");
    b.add_struct("Node", false, &[], &[("next", node_t)]);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0313"),
        "expected E0313, got: {:?}",
        diags.items()
    );
}

#[test]
fn e0310_alloc_on_non_arena_identifier() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let zero = b.int(0);
    let v = b.var_decl("not_an_arena", Some(i32_t), zero);
    let alloc = b.arena_alloc("not_an_arena", i32_t, None);
    let s = b.expr_stmt(alloc);
    let body = b.block(&[v, s]);
    b.add_fn("main", &[], &[], None, body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0310"),
        "expected E0310, got: {:?}",
        diags.items()
    );
}

#[test]
fn malformed_error_ast_never_panics() {
    let mut b = Builder::new();
    let err_ty = b.ty_error();
    let err_expr = b.expr(ExprKind::Error);
    let err_stmt = b.stmt(StmtKind::Error);
    let v = b.var_decl("broken", Some(err_ty), err_expr);
    let body = b.block(&[err_stmt, v]);
    b.add_fn("broken_fn", &[("max_mem", vec![])], &[], Some(err_ty), body);

    let (_, diags, _) = b.run();
    assert!(
        diags.has_code("E0315"),
        "expected E0315, got: {:?}",
        diags.items()
    );
}

#[test]
fn ok_valid_soa_struct_and_arena_usage() {
    let mut b = Builder::new();
    let f32_t = b.ty_prim(PrimType::F32);
    let usize_t = b.ty_prim(PrimType::Usize);
    b.add_struct(
        "Particle",
        true,
        &[],
        &[("x", f32_t), ("y", f32_t), ("vx", f32_t)],
    );

    let p_ty = b.ty_named("Particle");
    let count = b.int(100);
    let alloc_e = b.arena_alloc("scratch", p_ty, Some(count));
    let ps_decl = b.var_decl("ps", None, alloc_e);

    // var total: f32 = 0.0;
    let zero_f = b.float(0.0);
    let total_decl = b.var_decl("total", Some(f32_t), zero_f);

    // for (var i: usize = 0; i < ps.len; i++) { total += ps[i].x; }
    let z = b.int(0);
    let for_init = b.var_decl("i", Some(usize_t), z);
    let i_ref1 = b.ident("i");
    let ps_ref1 = b.ident("ps");
    let ps_len = b.field(ps_ref1, "len");
    let for_cond = b.binary(BinOp::Lt, i_ref1, ps_len);
    let i_ref2 = b.ident("i");
    let for_step = b.postfix(PostfixOp::Inc, i_ref2);

    let total_ref = b.ident("total");
    let ps_ref2 = b.ident("ps");
    let i_ref3 = b.ident("i");
    let ps_i = b.index(ps_ref2, i_ref3);
    let ps_i_x = b.field(ps_i, "x");
    let add_assign = b.assign(AssignOp::AddAssign, total_ref, ps_i_x);
    let loop_stmt = b.expr_stmt(add_assign);
    let loop_body = b.block(&[loop_stmt]);

    let for_stmt = b.stmt(StmtKind::For {
        init: Some(for_init),
        cond: Some(for_cond),
        step: Some(for_step),
        body: loop_body,
    });

    // Returning a scalar computed from arena data is not an escape.
    let total_ret = b.ident("total");
    let ret_s = b.ret(Some(total_ret));

    let abody = b.block(&[ps_decl, total_decl, for_stmt, ret_s]);
    let asz = b.mem(65536);
    let arena = b.arena_stmt("scratch", asz, abody);
    let fn_body = b.block(&[arena]);
    b.add_fn("simulate", &[], &[], Some(f32_t), fn_body);

    let (res, diags, _) = b.run();
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.items()
    );
    assert_eq!(res.soa_slices_used.len(), 1);
    assert_eq!(res.stmt_arena_size(arena), 65536);
    assert_eq!(res.stmt_var_type(total_decl), TypeId::F32);
}

#[test]
fn ok_max_mem_within_budget() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let ten = b.int(10);
    let v = b.var_decl("x", Some(i32_t), ten);
    let abody = b.block(&[]);
    let asz = b.mem(2048);
    let arena = b.arena_stmt("buf", asz, abody);
    let body = b.block(&[v, arena]);
    let limit = b.mem(4096);
    b.add_fn(
        "bounded",
        &[("max_mem", vec![limit])],
        &[("arg", i32_t)],
        None,
        body,
    );

    let (res, diags, _) = b.run();
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.items()
    );
    // 4 (param) + 4 (local) + 2048 (arena) = 2056 <= 4096
    assert_eq!(res.fn_mem_usage[0], 2056);
}

#[test]
fn ok_no_alloc_calling_pure_helper_and_extern() {
    let mut b = Builder::new();
    let i32_t = b.ty_prim(PrimType::I32);
    let u8_t = b.ty_prim(PrimType::U8);
    let ptr_u8 = b.ty_ptr(u8_t, false);

    b.add_extern_fn("C", "printf", &[("fmt", ptr_u8)], Some(i32_t), true);

    // fn helper(x: i32) -> i32 { return x + 1; }
    let x_ref = b.ident("x");
    let one = b.int(1);
    let sum = b.binary(BinOp::Add, x_ref, one);
    let r = b.ret(Some(sum));
    let hbody = b.block(&[r]);
    b.add_fn("helper", &[], &[("x", i32_t)], Some(i32_t), hbody);

    // @no_alloc fn step(v: i32) -> i32 { var r = helper(v); printf("ok", r); return r; }
    let v_ref = b.ident("v");
    let call_h = b.call("helper", &[v_ref]);
    let r_decl = b.var_decl("r", None, call_h);
    let fmt_sym = b.sym("ok");
    let fmt_str = b.expr(ExprKind::StringLit(fmt_sym));
    let r_ref1 = b.ident("r");
    let call_p = b.call("printf", &[fmt_str, r_ref1]);
    let p_stmt = b.expr_stmt(call_p);
    let r_ref2 = b.ident("r");
    let ret_s = b.ret(Some(r_ref2));
    let sbody = b.block(&[r_decl, p_stmt, ret_s]);
    b.add_fn(
        "step",
        &[("no_alloc", vec![])],
        &[("v", i32_t)],
        Some(i32_t),
        sbody,
    );

    let (_, diags, _) = b.run();
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.items()
    );
}

#[test]
fn ok_packed_struct_layout() {
    let mut b = Builder::new();
    let u8_t = b.ty_prim(PrimType::U8);
    let u32_t = b.ty_prim(PrimType::U32);
    b.add_struct(
        "PacketHeader",
        false,
        &[("packed", vec![])],
        &[("tag", u8_t), ("length", u32_t)],
    );

    let (res, diags, interner) = b.run();
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.items()
    );
    let sym = interner.lookup("PacketHeader").unwrap();
    let sid = res.types.lookup_struct(sym).unwrap();
    let info = res.types.get_struct(sid);
    assert!(info.is_packed);
    assert_eq!(info.size, 5);
    assert_eq!(info.align, 1);
    assert_eq!(info.fields[0].offset, 0);
    assert_eq!(info.fields[1].offset, 1);
}

#[test]
fn ok_volatile_mmio_cast_and_deref() {
    let mut b = Builder::new();
    let u32_t = b.ty_prim(PrimType::U32);
    let vol_ptr = b.ty_ptr(u32_t, true);

    let addr = b.int(0x4002_0014);
    let cast_e = b.cast(addr, vol_ptr);
    let reg_decl = b.var_decl("gpio_odr", None, cast_e);

    let reg_ref1 = b.ident("gpio_odr");
    let deref1 = b.unary(UnaryOp::Deref, reg_ref1);
    let val = b.int(1);
    let write = b.assign(AssignOp::Assign, deref1, val);
    let write_s = b.expr_stmt(write);

    let reg_ref2 = b.ident("gpio_odr");
    let deref2 = b.unary(UnaryOp::Deref, reg_ref2);
    let ret_s = b.ret(Some(deref2));

    let body = b.block(&[reg_decl, write_s, ret_s]);
    b.add_fn(
        "toggle_led",
        &[("no_alloc", vec![])],
        &[],
        Some(u32_t),
        body,
    );

    let (_, diags, _) = b.run();
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.items()
    );
}

#[test]
fn ok_local_inference_and_literal_coercion() {
    let mut b = Builder::new();
    let f32_t = b.ty_prim(PrimType::F32);
    let i32_t = b.ty_prim(PrimType::I32);
    let ptr_i32 = b.ty_ptr(i32_t, false);

    // var a = 42; (i32)
    let lit42 = b.int(42);
    let va = b.var_decl("a", None, lit42);

    // var b = 2.5; (f64)
    let litf = b.float(2.5);
    let vb = b.var_decl("b", None, litf);

    // var c: f32 = 1.5; var d = c + 2; (f32)
    let lit15 = b.float(1.5);
    let vc = b.var_decl("c", Some(f32_t), lit15);
    let c_ref = b.ident("c");
    let lit2 = b.int(2);
    let c_plus_2 = b.binary(BinOp::Add, c_ref, lit2);
    let vd = b.var_decl("d", None, c_plus_2);

    // var p: *i32 = null; var is_null = p == null;
    let null1 = b.null();
    let vp = b.var_decl("p", Some(ptr_i32), null1);
    let p_ref = b.ident("p");
    let null2 = b.null();
    let eq_null = b.binary(BinOp::Eq, p_ref, null2);
    let vis = b.var_decl("is_null", None, eq_null);

    let body = b.block(&[va, vb, vc, vd, vp, vis]);
    b.add_fn("infer", &[], &[], None, body);

    let (res, diags, _) = b.run();
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.items()
    );
    assert_eq!(res.stmt_var_type(va), TypeId::I32);
    assert_eq!(res.stmt_var_type(vb), TypeId::F64);
    assert_eq!(res.stmt_var_type(vc), TypeId::F32);
    assert_eq!(res.stmt_var_type(vd), TypeId::F32);
    assert_eq!(res.stmt_var_type(vis), TypeId::BOOL);
}

#[test]
fn ok_const_expr_in_max_mem_and_arena() {
    let mut b = Builder::new();
    let sz_4kb = b.mem(4096);
    b.add_const("BUF_CAP", None, sz_4kb);

    let cap_ref1 = b.ident("BUF_CAP");
    let abody = b.block(&[]);
    let arena = b.arena_stmt("a", cap_ref1, abody);
    let body = b.block(&[arena]);
    let cap_ref2 = b.ident("BUF_CAP");
    b.add_fn(
        "with_const",
        &[("max_mem", vec![cap_ref2])],
        &[],
        None,
        body,
    );

    let (res, diags, _) = b.run();
    assert!(
        !diags.has_errors(),
        "unexpected errors: {:?}",
        diags.items()
    );
    assert_eq!(res.stmt_arena_size(arena), 4096);
    assert_eq!(res.fn_mem_usage[0], 4096);
}
