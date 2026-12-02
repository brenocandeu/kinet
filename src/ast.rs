//! Flat AST stored in contiguous Vecs indexed by u32 IDs.

use std::fmt::Write;

use crate::interner::{Interner, SymbolId};
use crate::source::{FileId, Span};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct ExprId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct StmtId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct TypeNodeId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct ItemId(pub u32);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct IdRange {
    pub start: u32,
    pub len: u32,
}

impl IdRange {
    #[inline]
    pub const fn empty() -> Self {
        Self { start: 0, len: 0 }
    }

    #[inline]
    pub const fn new(start: u32, len: u32) -> Self {
        Self { start, len }
    }

    #[inline]
    pub fn as_usize_range(self) -> std::ops::Range<usize> {
        let s = self.start as usize;
        s..(s + self.len as usize)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PrimType {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    Bool,
    Void,
    Usize,
}

impl PrimType {
    pub const fn as_str(self) -> &'static str {
        match self {
            PrimType::I8 => "i8",
            PrimType::I16 => "i16",
            PrimType::I32 => "i32",
            PrimType::I64 => "i64",
            PrimType::U8 => "u8",
            PrimType::U16 => "u16",
            PrimType::U32 => "u32",
            PrimType::U64 => "u64",
            PrimType::F32 => "f32",
            PrimType::F64 => "f64",
            PrimType::Bool => "bool",
            PrimType::Void => "void",
            PrimType::Usize => "usize",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

impl BinOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
}

impl AssignOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            AssignOp::Assign => "=",
            AssignOp::AddAssign => "+=",
            AssignOp::SubAssign => "-=",
            AssignOp::MulAssign => "*=",
            AssignOp::DivAssign => "/=",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
    Deref,
    AddrOf,
}

impl UnaryOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            UnaryOp::Neg => "-",
            UnaryOp::Not => "!",
            UnaryOp::BitNot => "~",
            UnaryOp::Deref => "*",
            UnaryOp::AddrOf => "&",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PostfixOp {
    Inc,
    Dec,
}

impl PostfixOp {
    pub const fn as_str(self) -> &'static str {
        match self {
            PostfixOp::Inc => "++",
            PostfixOp::Dec => "--",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Attribute {
    pub name: SymbolId,
    /// Indices into `Ast::extra_exprs`.
    pub args: IdRange,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: SymbolId,
    pub ty: TypeNodeId,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct StructField {
    pub name: SymbolId,
    pub ty: TypeNodeId,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct StructInitField {
    pub name: SymbolId,
    pub value: ExprId,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TypeNode {
    pub kind: TypeNodeKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum TypeNodeKind {
    Prim(PrimType),
    Named(SymbolId),
    Pointer {
        is_volatile: bool,
        inner: TypeNodeId,
    },
    Slice {
        inner: TypeNodeId,
    },
    Array {
        len: u64,
        inner: TypeNodeId,
    },
    Error,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: ItemKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ItemKind {
    Import {
        path: SymbolId,
    },
    ExternFn {
        abi: SymbolId,
        name: SymbolId,
        /// Indices into `Ast::params`.
        params: IdRange,
        ret_type: Option<TypeNodeId>,
        is_variadic: bool,
    },
    Struct {
        /// Indices into `Ast::attrs`.
        attrs: IdRange,
        is_soa: bool,
        name: SymbolId,
        /// Indices into `Ast::fields`.
        fields: IdRange,
    },
    Fn {
        /// Indices into `Ast::attrs`.
        attrs: IdRange,
        name: SymbolId,
        /// Indices into `Ast::params`.
        params: IdRange,
        ret_type: Option<TypeNodeId>,
        body: StmtId,
    },
    Const {
        name: SymbolId,
        ty: Option<TypeNodeId>,
        value: ExprId,
    },
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    Block {
        /// Indices into `Ast::extra_stmts`.
        stmts: IdRange,
    },
    VarDecl {
        name: SymbolId,
        ty: Option<TypeNodeId>,
        init: ExprId,
    },
    ConstDecl {
        name: SymbolId,
        ty: Option<TypeNodeId>,
        init: ExprId,
    },
    Arena {
        name: SymbolId,
        size: ExprId,
        body: StmtId,
    },
    If {
        cond: ExprId,
        then_branch: StmtId,
        else_branch: Option<StmtId>,
    },
    While {
        cond: ExprId,
        body: StmtId,
    },
    For {
        init: Option<StmtId>,
        cond: Option<ExprId>,
        step: Option<ExprId>,
        body: StmtId,
    },
    Return {
        value: Option<ExprId>,
    },
    Break,
    Continue,
    Expr(ExprId),
    Error,
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    IntLit(u64),
    FloatLit(f64),
    MemSizeLit(u64),
    StringLit(SymbolId),
    CharLit(u8),
    BoolLit(bool),
    NullLit,
    Ident(SymbolId),
    Binary {
        op: BinOp,
        lhs: ExprId,
        rhs: ExprId,
    },
    Assign {
        op: AssignOp,
        target: ExprId,
        value: ExprId,
    },
    Unary {
        op: UnaryOp,
        operand: ExprId,
    },
    Postfix {
        op: PostfixOp,
        operand: ExprId,
    },
    Cast {
        expr: ExprId,
        ty: TypeNodeId,
    },
    Call {
        callee: ExprId,
        /// Indices into `Ast::extra_exprs`.
        args: IdRange,
    },
    /// `arena_name.alloc(Type)` or `arena_name.alloc(Type, count)`
    ArenaAlloc {
        arena: ExprId,
        ty: TypeNodeId,
        count: Option<ExprId>,
    },
    Index {
        target: ExprId,
        index: ExprId,
    },
    Field {
        target: ExprId,
        name: SymbolId,
    },
    StructInit {
        name: SymbolId,
        /// Indices into `Ast::struct_init_fields`.
        fields: IdRange,
    },
    Error,
}

#[derive(Debug)]
pub struct Ast {
    pub file_id: FileId,
    pub items: Vec<Item>,
    pub stmts: Vec<Stmt>,
    pub exprs: Vec<Expr>,
    pub types: Vec<TypeNode>,
    pub params: Vec<Param>,
    pub fields: Vec<StructField>,
    pub attrs: Vec<Attribute>,
    pub struct_init_fields: Vec<StructInitField>,
    pub extra_stmts: Vec<StmtId>,
    pub extra_exprs: Vec<ExprId>,
    pub top_items: Vec<ItemId>,
}

impl Ast {
    pub fn with_capacity(file_id: FileId, token_count: usize) -> Self {
        let est = (token_count / 4).max(16);
        Self {
            file_id,
            items: Vec::with_capacity((est / 8).max(8)),
            stmts: Vec::with_capacity(est / 2 + 8),
            exprs: Vec::with_capacity(est),
            types: Vec::with_capacity(est / 4 + 8),
            params: Vec::with_capacity(est / 8 + 8),
            fields: Vec::with_capacity(est / 8 + 8),
            attrs: Vec::with_capacity(16),
            struct_init_fields: Vec::with_capacity(32),
            extra_stmts: Vec::with_capacity(est / 2 + 8),
            extra_exprs: Vec::with_capacity(est / 2 + 8),
            top_items: Vec::with_capacity((est / 8).max(8)),
        }
    }

    #[inline]
    pub fn alloc_item(&mut self, item: Item) -> ItemId {
        let id = ItemId(self.items.len() as u32);
        self.items.push(item);
        id
    }

    #[inline]
    pub fn alloc_stmt(&mut self, stmt: Stmt) -> StmtId {
        let id = StmtId(self.stmts.len() as u32);
        self.stmts.push(stmt);
        id
    }

    #[inline]
    pub fn alloc_expr(&mut self, expr: Expr) -> ExprId {
        let id = ExprId(self.exprs.len() as u32);
        self.exprs.push(expr);
        id
    }

    #[inline]
    pub fn alloc_type(&mut self, ty: TypeNode) -> TypeNodeId {
        let id = TypeNodeId(self.types.len() as u32);
        self.types.push(ty);
        id
    }

    #[inline]
    pub fn item(&self, id: ItemId) -> &Item {
        &self.items[id.0 as usize]
    }

    #[inline]
    pub fn stmt(&self, id: StmtId) -> &Stmt {
        &self.stmts[id.0 as usize]
    }

    #[inline]
    pub fn expr(&self, id: ExprId) -> &Expr {
        &self.exprs[id.0 as usize]
    }

    #[inline]
    pub fn ty(&self, id: TypeNodeId) -> &TypeNode {
        &self.types[id.0 as usize]
    }

    /// Deterministic human-readable dump for golden tests.
    pub fn dump(&self, interner: &Interner) -> String {
        let mut out = String::with_capacity(self.exprs.len() * 16 + self.stmts.len() * 24 + 64);
        for &item_id in &self.top_items {
            self.dump_item(item_id, interner, &mut out, 0);
        }
        out
    }

    fn push_indent(out: &mut String, indent: usize) {
        for _ in 0..indent {
            out.push_str("  ");
        }
    }

    fn dump_item(&self, id: ItemId, interner: &Interner, out: &mut String, indent: usize) {
        Self::push_indent(out, indent);
        match &self.item(id).kind {
            ItemKind::Import { path } => {
                let _ = writeln!(out, "(import \"{}\")", interner.resolve(*path));
            }
            ItemKind::ExternFn {
                abi,
                name,
                params,
                ret_type,
                is_variadic,
            } => {
                let _ = write!(
                    out,
                    "(extern \"{}\" fn {} (",
                    interner.resolve(*abi),
                    interner.resolve(*name)
                );
                let slice = &self.params[params.as_usize_range()];
                for (i, p) in slice.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(interner.resolve(p.name));
                    out.push_str(": ");
                    self.dump_type(p.ty, interner, out);
                }
                if *is_variadic {
                    if !slice.is_empty() {
                        out.push_str(", ");
                    }
                    out.push_str("...");
                }
                out.push(')');
                if let Some(rt) = ret_type {
                    out.push_str(" -> ");
                    self.dump_type(*rt, interner, out);
                }
                out.push_str(")\n");
            }
            ItemKind::Struct {
                attrs,
                is_soa,
                name,
                fields,
            } => {
                out.push('(');
                self.dump_attrs(*attrs, interner, out);
                if *is_soa {
                    out.push_str("soa ");
                }
                let _ = writeln!(out, "struct {}", interner.resolve(*name));
                for f in &self.fields[fields.as_usize_range()] {
                    Self::push_indent(out, indent + 1);
                    let _ = write!(out, "(field {} ", interner.resolve(f.name));
                    self.dump_type(f.ty, interner, out);
                    out.push_str(")\n");
                }
                Self::push_indent(out, indent);
                out.push_str(")\n");
            }
            ItemKind::Fn {
                attrs,
                name,
                params,
                ret_type,
                body,
            } => {
                out.push('(');
                self.dump_attrs(*attrs, interner, out);
                let _ = write!(out, "fn {} (", interner.resolve(*name));
                let slice = &self.params[params.as_usize_range()];
                for (i, p) in slice.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(interner.resolve(p.name));
                    out.push_str(": ");
                    self.dump_type(p.ty, interner, out);
                }
                out.push(')');
                if let Some(rt) = ret_type {
                    out.push_str(" -> ");
                    self.dump_type(*rt, interner, out);
                }
                out.push('\n');
                self.dump_stmt(*body, interner, out, indent + 1);
                Self::push_indent(out, indent);
                out.push_str(")\n");
            }
            ItemKind::Const { name, ty, value } => {
                let _ = write!(out, "(const {}", interner.resolve(*name));
                if let Some(t) = ty {
                    out.push_str(": ");
                    self.dump_type(*t, interner, out);
                }
                out.push(' ');
                self.dump_expr(*value, interner, out);
                out.push_str(")\n");
            }
        }
    }

    fn dump_attrs(&self, range: IdRange, interner: &Interner, out: &mut String) {
        for a in &self.attrs[range.as_usize_range()] {
            out.push('@');
            out.push_str(interner.resolve(a.name));
            if !a.args.is_empty() {
                out.push('(');
                for (i, &arg) in self.extra_exprs[a.args.as_usize_range()].iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    self.dump_expr(arg, interner, out);
                }
                out.push(')');
            }
            out.push(' ');
        }
    }

    fn dump_type(&self, id: TypeNodeId, interner: &Interner, out: &mut String) {
        match &self.ty(id).kind {
            TypeNodeKind::Prim(p) => out.push_str(p.as_str()),
            TypeNodeKind::Named(s) => out.push_str(interner.resolve(*s)),
            TypeNodeKind::Pointer { is_volatile, inner } => {
                out.push('*');
                if *is_volatile {
                    out.push_str("volatile ");
                }
                self.dump_type(*inner, interner, out);
            }
            TypeNodeKind::Slice { inner } => {
                out.push_str("[]");
                self.dump_type(*inner, interner, out);
            }
            TypeNodeKind::Array { len, inner } => {
                let _ = write!(out, "[{len}]");
                self.dump_type(*inner, interner, out);
            }
            TypeNodeKind::Error => out.push_str("<error-type>"),
        }
    }

    fn dump_stmt(&self, id: StmtId, interner: &Interner, out: &mut String, indent: usize) {
        Self::push_indent(out, indent);
        match &self.stmt(id).kind {
            StmtKind::Block { stmts } => {
                out.push_str("(block\n");
                for &s in &self.extra_stmts[stmts.as_usize_range()] {
                    self.dump_stmt(s, interner, out, indent + 1);
                }
                Self::push_indent(out, indent);
                out.push_str(")\n");
            }
            StmtKind::VarDecl { name, ty, init } => {
                let _ = write!(out, "(var {}", interner.resolve(*name));
                if let Some(t) = ty {
                    out.push_str(": ");
                    self.dump_type(*t, interner, out);
                }
                out.push(' ');
                self.dump_expr(*init, interner, out);
                out.push_str(")\n");
            }
            StmtKind::ConstDecl { name, ty, init } => {
                let _ = write!(out, "(const {}", interner.resolve(*name));
                if let Some(t) = ty {
                    out.push_str(": ");
                    self.dump_type(*t, interner, out);
                }
                out.push(' ');
                self.dump_expr(*init, interner, out);
                out.push_str(")\n");
            }
            StmtKind::Arena { name, size, body } => {
                let _ = write!(out, "(arena {} ", interner.resolve(*name));
                self.dump_expr(*size, interner, out);
                out.push('\n');
                self.dump_stmt(*body, interner, out, indent + 1);
                Self::push_indent(out, indent);
                out.push_str(")\n");
            }
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                out.push_str("(if ");
                self.dump_expr(*cond, interner, out);
                out.push('\n');
                self.dump_stmt(*then_branch, interner, out, indent + 1);
                if let Some(eb) = else_branch {
                    self.dump_stmt(*eb, interner, out, indent + 1);
                }
                Self::push_indent(out, indent);
                out.push_str(")\n");
            }
            StmtKind::While { cond, body } => {
                out.push_str("(while ");
                self.dump_expr(*cond, interner, out);
                out.push('\n');
                self.dump_stmt(*body, interner, out, indent + 1);
                Self::push_indent(out, indent);
                out.push_str(")\n");
            }
            StmtKind::For {
                init,
                cond,
                step,
                body,
            } => {
                out.push_str("(for\n");
                if let Some(i) = init {
                    self.dump_stmt(*i, interner, out, indent + 1);
                }
                if let Some(c) = cond {
                    Self::push_indent(out, indent + 1);
                    out.push_str("(cond ");
                    self.dump_expr(*c, interner, out);
                    out.push_str(")\n");
                }
                if let Some(s) = step {
                    Self::push_indent(out, indent + 1);
                    out.push_str("(step ");
                    self.dump_expr(*s, interner, out);
                    out.push_str(")\n");
                }
                self.dump_stmt(*body, interner, out, indent + 1);
                Self::push_indent(out, indent);
                out.push_str(")\n");
            }
            StmtKind::Return { value } => {
                out.push_str("(return");
                if let Some(v) = value {
                    out.push(' ');
                    self.dump_expr(*v, interner, out);
                }
                out.push_str(")\n");
            }
            StmtKind::Break => out.push_str("(break)\n"),
            StmtKind::Continue => out.push_str("(continue)\n"),
            StmtKind::Expr(e) => {
                out.push_str("(expr ");
                self.dump_expr(*e, interner, out);
                out.push_str(")\n");
            }
            StmtKind::Error => out.push_str("(error-stmt)\n"),
        }
    }

    fn dump_expr(&self, id: ExprId, interner: &Interner, out: &mut String) {
        match &self.expr(id).kind {
            ExprKind::IntLit(v) => {
                let _ = write!(out, "{v}");
            }
            ExprKind::FloatLit(v) => {
                let _ = write!(out, "{v}");
            }
            ExprKind::MemSizeLit(v) => {
                let _ = write!(out, "{v}B");
            }
            ExprKind::StringLit(s) => {
                let _ = write!(out, "{:?}", interner.resolve(*s));
            }
            ExprKind::CharLit(c) => {
                let _ = write!(out, "'{}'", *c as char);
            }
            ExprKind::BoolLit(b) => out.push_str(if *b { "true" } else { "false" }),
            ExprKind::NullLit => out.push_str("null"),
            ExprKind::Ident(s) => out.push_str(interner.resolve(*s)),
            ExprKind::Binary { op, lhs, rhs } => {
                let _ = write!(out, "({} ", op.as_str());
                self.dump_expr(*lhs, interner, out);
                out.push(' ');
                self.dump_expr(*rhs, interner, out);
                out.push(')');
            }
            ExprKind::Assign { op, target, value } => {
                let _ = write!(out, "({} ", op.as_str());
                self.dump_expr(*target, interner, out);
                out.push(' ');
                self.dump_expr(*value, interner, out);
                out.push(')');
            }
            ExprKind::Unary { op, operand } => {
                let _ = write!(out, "(unary{} ", op.as_str());
                self.dump_expr(*operand, interner, out);
                out.push(')');
            }
            ExprKind::Postfix { op, operand } => {
                let _ = write!(out, "(post{} ", op.as_str());
                self.dump_expr(*operand, interner, out);
                out.push(')');
            }
            ExprKind::Cast { expr, ty } => {
                out.push_str("(as ");
                self.dump_expr(*expr, interner, out);
                out.push(' ');
                self.dump_type(*ty, interner, out);
                out.push(')');
            }
            ExprKind::Call { callee, args } => {
                out.push_str("(call ");
                self.dump_expr(*callee, interner, out);
                for &a in &self.extra_exprs[args.as_usize_range()] {
                    out.push(' ');
                    self.dump_expr(a, interner, out);
                }
                out.push(')');
            }
            ExprKind::ArenaAlloc { arena, ty, count } => {
                out.push_str("(arena-alloc ");
                self.dump_expr(*arena, interner, out);
                out.push(' ');
                self.dump_type(*ty, interner, out);
                if let Some(c) = count {
                    out.push(' ');
                    self.dump_expr(*c, interner, out);
                }
                out.push(')');
            }
            ExprKind::Index { target, index } => {
                out.push_str("(index ");
                self.dump_expr(*target, interner, out);
                out.push(' ');
                self.dump_expr(*index, interner, out);
                out.push(')');
            }
            ExprKind::Field { target, name } => {
                out.push_str("(field ");
                self.dump_expr(*target, interner, out);
                out.push(' ');
                out.push_str(interner.resolve(*name));
                out.push(')');
            }
            ExprKind::StructInit { name, fields } => {
                let _ = write!(out, "(struct-init {}", interner.resolve(*name));
                for f in &self.struct_init_fields[fields.as_usize_range()] {
                    let _ = write!(out, " ({} ", interner.resolve(f.name));
                    self.dump_expr(f.value, interner, out);
                    out.push(')');
                }
                out.push(')');
            }
            ExprKind::Error => out.push_str("<error-expr>"),
        }
    }
}
