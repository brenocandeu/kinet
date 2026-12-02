//! Recursive Descent + Pratt Parser producing a Flat AST.

use crate::ast::{
    AssignOp, Ast, Attribute, BinOp, Expr, ExprId, ExprKind, IdRange, Item, ItemId, ItemKind,
    Param, PostfixOp, PrimType, Stmt, StmtId, StmtKind, StructField, StructInitField, TypeNode,
    TypeNodeId, TypeNodeKind, UnaryOp,
};
use crate::diagnostics::DiagnosticBag;
use crate::interner::{Interner, SymbolId};
use crate::lexer;
use crate::source::{FileId, Span};
use crate::token::{Token, TokenKind};

const MAX_RECURSION_DEPTH: u32 = 256;

const PREFIX_R_BP: u8 = 25;
const CAST_L_BP: u8 = 23;
const POSTFIX_L_BP: u8 = 27;

/// Parses a token stream into a flat `Ast`.
pub fn parse(
    file_id: FileId,
    src: &str,
    tokens: &[Token],
    interner: &mut Interner,
    diags: &mut DiagnosticBag,
) -> Ast {
    let eof_span = if let Some(last) = tokens.last() {
        if last.kind == TokenKind::Eof {
            last.span
        } else {
            Span::new(last.span.end(), 0)
        }
    } else {
        Span::dummy()
    };
    let mut parser = Parser {
        file_id,
        src,
        tokens,
        pos: 0,
        eof_span,
        interner,
        diags,
        ast: Ast::with_capacity(file_id, tokens.len()),
        scratch_stmts: Vec::with_capacity(64),
        scratch_exprs: Vec::with_capacity(32),
        scratch_struct_init_fields: Vec::with_capacity(16),
        depth: 0,
        depth_error_count: 0,
    };
    parser.parse_program();
    parser.ast
}

struct Parser<'a> {
    file_id: FileId,
    src: &'a str,
    tokens: &'a [Token],
    pos: usize,
    eof_span: Span,
    interner: &'a mut Interner,
    diags: &'a mut DiagnosticBag,
    ast: Ast,
    scratch_stmts: Vec<StmtId>,
    scratch_exprs: Vec<ExprId>,
    scratch_struct_init_fields: Vec<StructInitField>,
    depth: u32,
    depth_error_count: u32,
}

impl<'a> Parser<'a> {
    #[inline]
    fn eof_span(&self) -> Span {
        self.eof_span
    }

    #[inline]
    fn peek(&self) -> Token {
        self.tokens
            .get(self.pos)
            .copied()
            .unwrap_or_else(|| Token::new(TokenKind::Eof, self.eof_span()))
    }

    #[inline]
    fn peek_kind(&self) -> TokenKind {
        self.peek().kind
    }

    #[inline]
    fn peek_at(&self, offset: usize) -> Token {
        self.pos
            .checked_add(offset)
            .and_then(|idx| self.tokens.get(idx))
            .copied()
            .unwrap_or_else(|| Token::new(TokenKind::Eof, self.eof_span()))
    }

    #[inline]
    fn peek_kind_at(&self, offset: usize) -> TokenKind {
        self.peek_at(offset).kind
    }

    #[inline]
    fn is_eof(&self) -> bool {
        self.peek_kind() == TokenKind::Eof
    }

    #[inline]
    fn prev_span(&self) -> Span {
        if self.pos > 0 {
            self.tokens
                .get(self.pos - 1)
                .map(|t| t.span)
                .unwrap_or_else(|| self.eof_span())
        } else {
            self.peek().span
        }
    }

    #[inline]
    fn advance(&mut self) -> Token {
        let tok = self.peek();
        if self.pos < self.tokens.len() && tok.kind != TokenKind::Eof {
            self.pos += 1;
        }
        tok
    }

    #[inline]
    fn eat(&mut self, kind: TokenKind) -> Option<Token> {
        if self.peek_kind() == kind {
            Some(self.advance())
        } else {
            None
        }
    }

    fn expect(&mut self, kind: TokenKind) -> Option<Token> {
        if self.peek_kind() == kind {
            Some(self.advance())
        } else {
            let tok = self.peek();
            self.emit_error(
                "E0202",
                tok.span,
                format!(
                    "expected `{}`, found `{}`",
                    kind.as_str(),
                    tok.kind.as_str()
                ),
                None,
            );
            None
        }
    }

    fn expect_ident(&mut self, what: &str) -> Option<(SymbolId, Span)> {
        if self.peek_kind() == TokenKind::Ident {
            let tok = self.advance();
            let sym = self.intern_span(tok.span);
            Some((sym, tok.span))
        } else {
            let tok = self.peek();
            self.emit_error(
                "E0202",
                tok.span,
                format!("expected {what}, found `{}`", tok.kind.as_str()),
                None,
            );
            None
        }
    }

    #[inline]
    fn slice(&self, span: Span) -> &'a str {
        let start = (span.start as usize).min(self.src.len());
        let end = (span.end() as usize).min(self.src.len());
        if start <= end && self.src.is_char_boundary(start) && self.src.is_char_boundary(end) {
            &self.src[start..end]
        } else {
            ""
        }
    }

    #[inline]
    fn intern_span(&mut self, span: Span) -> SymbolId {
        let text = self.slice(span);
        self.interner.intern(text)
    }

    #[inline]
    fn emit_error(
        &mut self,
        code: &'static str,
        span: Span,
        message: impl Into<String>,
        hint: Option<String>,
    ) {
        self.diags.error(code, self.file_id, span, message, hint);
    }

    fn emit_depth_error(&mut self, code: &'static str, span: Span, message: &'static str) {
        if self.depth_error_count < 4 {
            self.depth_error_count += 1;
            self.emit_error(code, span, message, None);
        }
    }

    fn commit_extra_stmts(&mut self, mark: usize) -> IdRange {
        let len = self.scratch_stmts.len().saturating_sub(mark);
        if len == 0 {
            return IdRange::empty();
        }
        let start = self.ast.extra_stmts.len() as u32;
        self.ast
            .extra_stmts
            .extend_from_slice(&self.scratch_stmts[mark..]);
        self.scratch_stmts.truncate(mark);
        IdRange::new(start, len as u32)
    }

    fn commit_extra_exprs(&mut self, mark: usize) -> IdRange {
        let len = self.scratch_exprs.len().saturating_sub(mark);
        if len == 0 {
            return IdRange::empty();
        }
        let start = self.ast.extra_exprs.len() as u32;
        self.ast
            .extra_exprs
            .extend_from_slice(&self.scratch_exprs[mark..]);
        self.scratch_exprs.truncate(mark);
        IdRange::new(start, len as u32)
    }

    fn push_params(&mut self, items: Vec<Param>) -> IdRange {
        if items.is_empty() {
            return IdRange::empty();
        }
        let start = self.ast.params.len() as u32;
        let len = items.len() as u32;
        self.ast.params.extend(items);
        IdRange::new(start, len)
    }

    fn push_fields(&mut self, items: Vec<StructField>) -> IdRange {
        if items.is_empty() {
            return IdRange::empty();
        }
        let start = self.ast.fields.len() as u32;
        let len = items.len() as u32;
        self.ast.fields.extend(items);
        IdRange::new(start, len)
    }

    fn push_attrs(&mut self, items: Vec<Attribute>) -> IdRange {
        if items.is_empty() {
            return IdRange::empty();
        }
        let start = self.ast.attrs.len() as u32;
        let len = items.len() as u32;
        self.ast.attrs.extend(items);
        IdRange::new(start, len)
    }

    fn commit_struct_init_fields(&mut self, mark: usize) -> IdRange {
        let len = self.scratch_struct_init_fields.len().saturating_sub(mark);
        if len == 0 {
            return IdRange::empty();
        }
        let start = self.ast.struct_init_fields.len() as u32;
        self.ast
            .struct_init_fields
            .extend(self.scratch_struct_init_fields.drain(mark..));
        IdRange::new(start, len as u32)
    }

    #[inline]
    fn is_top_level_start(kind: TokenKind) -> bool {
        matches!(
            kind,
            TokenKind::KwFn
                | TokenKind::KwStruct
                | TokenKind::KwSoa
                | TokenKind::KwExtern
                | TokenKind::KwImport
                | TokenKind::KwConst
                | TokenKind::At
        )
    }

    #[inline]
    fn is_non_stmt_top_level_start(kind: TokenKind) -> bool {
        matches!(
            kind,
            TokenKind::KwFn
                | TokenKind::KwStruct
                | TokenKind::KwSoa
                | TokenKind::KwExtern
                | TokenKind::KwImport
                | TokenKind::At
        )
    }

    #[inline]
    fn is_stmt_boundary(kind: TokenKind) -> bool {
        matches!(
            kind,
            TokenKind::RBrace
                | TokenKind::KwVar
                | TokenKind::KwConst
                | TokenKind::KwArena
                | TokenKind::KwIf
                | TokenKind::KwWhile
                | TokenKind::KwFor
                | TokenKind::KwReturn
                | TokenKind::KwBreak
                | TokenKind::KwContinue
                | TokenKind::KwFn
                | TokenKind::KwStruct
                | TokenKind::KwSoa
                | TokenKind::KwExtern
                | TokenKind::KwImport
                | TokenKind::At
                | TokenKind::Eof
        )
    }

    fn sync_top_level(&mut self) {
        while !self.is_eof() {
            match self.peek_kind() {
                TokenKind::Semi | TokenKind::RBrace => {
                    self.advance();
                    break;
                }
                k if Self::is_top_level_start(k) => break,
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn sync_stmt(&mut self) {
        while !self.is_eof() {
            match self.peek_kind() {
                TokenKind::Semi => {
                    self.advance();
                    break;
                }
                TokenKind::RBrace => break,
                k if Self::is_non_stmt_top_level_start(k) => break,
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn expect_semi_stmt(&mut self) -> Span {
        if let Some(tok) = self.eat(TokenKind::Semi) {
            tok.span
        } else {
            let tok = self.peek();
            self.emit_error(
                "E0202",
                tok.span,
                format!("expected `;`, found `{}`", tok.kind.as_str()),
                None,
            );
            if !Self::is_stmt_boundary(tok.kind) {
                self.sync_stmt();
            }
            self.prev_span()
        }
    }

    fn expect_semi_top_level(&mut self) -> Span {
        if let Some(tok) = self.eat(TokenKind::Semi) {
            tok.span
        } else {
            let tok = self.peek();
            self.emit_error(
                "E0202",
                tok.span,
                format!("expected `;`, found `{}`", tok.kind.as_str()),
                None,
            );
            if !Self::is_top_level_start(tok.kind) && !self.is_eof() {
                self.sync_top_level();
            }
            self.prev_span()
        }
    }

    fn parse_program(&mut self) {
        while !self.is_eof() {
            let before = self.pos;
            if let Some(item_id) = self.parse_top_level_item() {
                self.ast.top_items.push(item_id);
            }
            if self.pos == before {
                self.advance();
            }
        }
    }

    fn parse_top_level_item(&mut self) -> Option<ItemId> {
        match self.peek_kind() {
            TokenKind::KwImport => self.parse_import_item(),
            TokenKind::KwExtern => self.parse_extern_fn_item(),
            TokenKind::KwConst => self.parse_const_item(),
            TokenKind::At => {
                let (attrs, first_span) = self.parse_attributes();
                match self.peek_kind() {
                    TokenKind::KwFn => self.parse_fn_item(attrs, Some(first_span)),
                    TokenKind::KwStruct | TokenKind::KwSoa => {
                        self.parse_struct_item(attrs, Some(first_span))
                    }
                    other => {
                        let tok = self.peek();
                        self.emit_error(
                            "E0201",
                            tok.span,
                            format!(
                                "expected `fn`, `struct`, or `soa struct` after attributes, found `{}`",
                                other.as_str()
                            ),
                            None,
                        );
                        if !Self::is_top_level_start(other) {
                            self.sync_top_level();
                        }
                        None
                    }
                }
            }
            TokenKind::KwFn => self.parse_fn_item(Vec::new(), None),
            TokenKind::KwStruct | TokenKind::KwSoa => self.parse_struct_item(Vec::new(), None),
            other => {
                let tok = self.advance();
                self.emit_error(
                    "E0201",
                    tok.span,
                    format!("unexpected top-level token `{}`", other.as_str()),
                    None,
                );
                self.sync_top_level();
                None
            }
        }
    }

    fn parse_attributes(&mut self) -> (Vec<Attribute>, Span) {
        let first_span = self.peek().span;
        let mut attrs = Vec::new();
        while self.peek_kind() == TokenKind::At {
            let at_tok = self.advance();
            let Some((name, name_span)) = self.expect_ident("attribute name") else {
                continue;
            };
            let mut end_span = name_span;
            let args_mark = self.scratch_exprs.len();
            if self.eat(TokenKind::LParen).is_some() {
                while !self.is_eof() && self.peek_kind() != TokenKind::RParen {
                    let before = self.pos;
                    let arg = self.parse_expr();
                    self.scratch_exprs.push(arg);
                    if self.eat(TokenKind::Comma).is_none() && self.peek_kind() != TokenKind::RParen
                    {
                        let tok = self.peek();
                        self.emit_error(
                            "E0202",
                            tok.span,
                            format!("expected `,` or `)`, found `{}`", tok.kind.as_str()),
                            None,
                        );
                        break;
                    }
                    if self.pos == before {
                        self.advance();
                    }
                }
                end_span = self
                    .expect(TokenKind::RParen)
                    .map(|t| t.span)
                    .unwrap_or_else(|| self.prev_span());
            }
            let args = self.commit_extra_exprs(args_mark);
            attrs.push(Attribute {
                name,
                args,
                span: at_tok.span.merge(end_span),
            });
        }
        (attrs, first_span)
    }

    fn parse_import_item(&mut self) -> Option<ItemId> {
        let start = self.advance().span;
        let path_tok = self.peek();
        if path_tok.kind != TokenKind::StringLit {
            self.emit_error(
                "E0202",
                path_tok.span,
                format!(
                    "expected string literal path after `import`, found `{}`",
                    path_tok.kind.as_str()
                ),
                None,
            );
            self.sync_top_level();
            return None;
        }
        self.advance();
        let path = self.parse_string_symbol(path_tok.span);
        let end = self.expect_semi_top_level();
        Some(self.ast.alloc_item(Item {
            kind: ItemKind::Import { path },
            span: start.merge(end),
        }))
    }

    fn parse_extern_fn_item(&mut self) -> Option<ItemId> {
        let start = self.advance().span;
        let abi = if self.peek_kind() == TokenKind::StringLit {
            let tok = self.advance();
            self.parse_string_symbol(tok.span)
        } else {
            let tok = self.peek();
            self.emit_error(
                "E0202",
                tok.span,
                format!(
                    "expected ABI string literal after `extern`, found `{}`",
                    tok.kind.as_str()
                ),
                Some("example: extern \"C\" fn printf(fmt: *u8, ...) -> i32;".to_string()),
            );
            if tok.kind != TokenKind::KwFn {
                self.sync_top_level();
                return None;
            }
            self.interner.intern("")
        };

        if self.expect(TokenKind::KwFn).is_none() && self.peek_kind() != TokenKind::Ident {
            self.sync_top_level();
            return None;
        }
        let Some((name, _)) = self.expect_ident("extern function name") else {
            self.sync_top_level();
            return None;
        };
        let (params_vec, is_variadic) = self.parse_param_list(true);
        let ret_type = if self.eat(TokenKind::Arrow).is_some() {
            Some(self.parse_type())
        } else {
            None
        };
        let end = self.expect_semi_top_level();
        let params = self.push_params(params_vec);
        Some(self.ast.alloc_item(Item {
            kind: ItemKind::ExternFn {
                abi,
                name,
                params,
                ret_type,
                is_variadic,
            },
            span: start.merge(end),
        }))
    }

    fn parse_struct_item(
        &mut self,
        attrs_vec: Vec<Attribute>,
        attr_start: Option<Span>,
    ) -> Option<ItemId> {
        let start = attr_start.unwrap_or_else(|| self.peek().span);
        let is_soa = self.eat(TokenKind::KwSoa).is_some();
        if self.expect(TokenKind::KwStruct).is_none() {
            self.sync_top_level();
            return None;
        }
        let Some((name, _)) = self.expect_ident("struct name") else {
            self.sync_top_level();
            return None;
        };
        if self.expect(TokenKind::LBrace).is_none() {
            self.sync_top_level();
            return None;
        }

        let mut fields_vec = Vec::new();
        while !self.is_eof() && self.peek_kind() != TokenKind::RBrace {
            if Self::is_non_stmt_top_level_start(self.peek_kind()) {
                break;
            }
            let before = self.pos;
            if let Some((field_name, field_span)) = self.expect_ident("struct field name") {
                self.expect(TokenKind::Colon);
                let ty = self.parse_type();
                let ty_span = self.ast.ty(ty).span;
                let field_end = if let Some(semi) = self.eat(TokenKind::Semi) {
                    semi.span
                } else if self.peek_kind() == TokenKind::Comma {
                    let comma = self.advance();
                    self.emit_error(
                        "E0202",
                        comma.span,
                        "expected `;` after struct field, found `,`",
                        Some("struct fields in Kinet are terminated with `;`".to_string()),
                    );
                    comma.span
                } else {
                    self.expect(TokenKind::Semi)
                        .map(|t| t.span)
                        .unwrap_or(ty_span)
                };
                fields_vec.push(StructField {
                    name: field_name,
                    ty,
                    span: field_span.merge(field_end),
                });
            } else {
                self.sync_stmt();
            }
            if self.pos == before {
                self.advance();
            }
        }

        let end = self
            .expect(TokenKind::RBrace)
            .map(|t| t.span)
            .unwrap_or_else(|| self.prev_span());
        let attrs = self.push_attrs(attrs_vec);
        let fields = self.push_fields(fields_vec);
        Some(self.ast.alloc_item(Item {
            kind: ItemKind::Struct {
                attrs,
                is_soa,
                name,
                fields,
            },
            span: start.merge(end),
        }))
    }

    fn parse_fn_item(
        &mut self,
        attrs_vec: Vec<Attribute>,
        attr_start: Option<Span>,
    ) -> Option<ItemId> {
        let fn_tok = self.advance();
        let start = attr_start.unwrap_or(fn_tok.span);
        let Some((name, _)) = self.expect_ident("function name") else {
            self.sync_top_level();
            return None;
        };
        let (params_vec, _) = self.parse_param_list(false);
        let ret_type = if self.eat(TokenKind::Arrow).is_some() {
            Some(self.parse_type())
        } else {
            None
        };
        let body = self.parse_block();
        let end = self.ast.stmt(body).span;
        let attrs = self.push_attrs(attrs_vec);
        let params = self.push_params(params_vec);
        Some(self.ast.alloc_item(Item {
            kind: ItemKind::Fn {
                attrs,
                name,
                params,
                ret_type,
                body,
            },
            span: start.merge(end),
        }))
    }

    fn parse_const_item(&mut self) -> Option<ItemId> {
        let start = self.advance().span;
        let Some((name, _)) = self.expect_ident("constant name") else {
            self.sync_top_level();
            return None;
        };
        let ty = if self.eat(TokenKind::Colon).is_some() {
            Some(self.parse_type())
        } else {
            None
        };
        self.expect(TokenKind::Eq);
        let value = self.parse_expr();
        let end = self.expect_semi_top_level();
        Some(self.ast.alloc_item(Item {
            kind: ItemKind::Const { name, ty, value },
            span: start.merge(end),
        }))
    }

    fn parse_param_list(&mut self, allow_variadic: bool) -> (Vec<Param>, bool) {
        let mut params = Vec::new();
        let mut is_variadic = false;
        if self.expect(TokenKind::LParen).is_none() {
            return (params, false);
        }
        while !self.is_eof() && self.peek_kind() != TokenKind::RParen {
            if matches!(self.peek_kind(), TokenKind::LBrace | TokenKind::Semi) {
                break;
            }
            let before = self.pos;
            if self.peek_kind() == TokenKind::DotDotDot {
                let dots = self.advance();
                if allow_variadic {
                    is_variadic = true;
                } else {
                    self.emit_error(
                        "E0201",
                        dots.span,
                        "variadic parameters `...` are only allowed in `extern` functions",
                        None,
                    );
                }
                self.eat(TokenKind::Comma);
                break;
            }
            if let Some((pname, pspan)) = self.expect_ident("parameter name") {
                self.expect(TokenKind::Colon);
                let ty = self.parse_type();
                let ty_span = self.ast.ty(ty).span;
                params.push(Param {
                    name: pname,
                    ty,
                    span: pspan.merge(ty_span),
                });
            } else {
                while !self.is_eof()
                    && !matches!(
                        self.peek_kind(),
                        TokenKind::Comma | TokenKind::RParen | TokenKind::LBrace | TokenKind::Semi
                    )
                {
                    self.advance();
                }
            }
            if self.eat(TokenKind::Comma).is_none() && self.peek_kind() != TokenKind::RParen {
                let tok = self.peek();
                self.emit_error(
                    "E0202",
                    tok.span,
                    format!("expected `,` or `)`, found `{}`", tok.kind.as_str()),
                    None,
                );
                if !matches!(tok.kind, TokenKind::Ident | TokenKind::DotDotDot) {
                    break;
                }
            }
            if self.pos == before {
                self.advance();
            }
        }
        self.expect(TokenKind::RParen);
        (params, is_variadic)
    }

    fn parse_type(&mut self) -> TypeNodeId {
        if self.depth >= MAX_RECURSION_DEPTH {
            let tok = self.peek();
            self.emit_depth_error("E0204", tok.span, "maximum type nesting depth exceeded");
            if !self.is_eof()
                && !matches!(
                    tok.kind,
                    TokenKind::Semi
                        | TokenKind::RParen
                        | TokenKind::RBrace
                        | TokenKind::RBracket
                        | TokenKind::Comma
                )
            {
                self.advance();
            }
            return self.ast.alloc_type(TypeNode {
                kind: TypeNodeKind::Error,
                span: tok.span,
            });
        }
        self.depth += 1;
        let ty = self.parse_type_inner();
        self.depth -= 1;
        ty
    }

    fn parse_type_inner(&mut self) -> TypeNodeId {
        let tok = self.peek();
        if let Some(prim) = Self::token_to_prim_type(tok.kind) {
            self.advance();
            return self.ast.alloc_type(TypeNode {
                kind: TypeNodeKind::Prim(prim),
                span: tok.span,
            });
        }

        match tok.kind {
            TokenKind::Ident => {
                self.advance();
                let sym = self.intern_span(tok.span);
                self.ast.alloc_type(TypeNode {
                    kind: TypeNodeKind::Named(sym),
                    span: tok.span,
                })
            }
            TokenKind::Star => {
                let start = self.advance().span;
                let is_volatile = self.eat(TokenKind::KwVolatile).is_some();
                let inner = self.parse_type();
                let end = self.ast.ty(inner).span;
                self.ast.alloc_type(TypeNode {
                    kind: TypeNodeKind::Pointer { is_volatile, inner },
                    span: start.merge(end),
                })
            }
            TokenKind::LBracket => {
                let start = self.advance().span;
                if self.eat(TokenKind::RBracket).is_some() {
                    let inner = self.parse_type();
                    let end = self.ast.ty(inner).span;
                    self.ast.alloc_type(TypeNode {
                        kind: TypeNodeKind::Slice { inner },
                        span: start.merge(end),
                    })
                } else if self.peek_kind() == TokenKind::IntLit {
                    let len_tok = self.advance();
                    let raw = self.slice(len_tok.span);
                    let len = match lexer::parse_int_literal(raw) {
                        Ok(v) => v,
                        Err(msg) => {
                            self.emit_error(
                                "E0205",
                                len_tok.span,
                                format!("invalid array length literal `{raw}`: {msg}"),
                                None,
                            );
                            0
                        }
                    };
                    self.expect(TokenKind::RBracket);
                    let inner = self.parse_type();
                    let end = self.ast.ty(inner).span;
                    self.ast.alloc_type(TypeNode {
                        kind: TypeNodeKind::Array { len, inner },
                        span: start.merge(end),
                    })
                } else {
                    let bad = self.peek();
                    self.emit_error(
                        "E0204",
                        bad.span,
                        format!(
                            "expected `]` or integer literal for array type, found `{}`",
                            bad.kind.as_str()
                        ),
                        None,
                    );
                    if !matches!(
                        bad.kind,
                        TokenKind::Semi | TokenKind::RParen | TokenKind::RBrace | TokenKind::Comma
                    ) {
                        self.advance();
                    }
                    self.eat(TokenKind::RBracket);
                    self.ast.alloc_type(TypeNode {
                        kind: TypeNodeKind::Error,
                        span: start.merge(self.prev_span()),
                    })
                }
            }
            _ => {
                self.emit_error(
                    "E0204",
                    tok.span,
                    format!("expected type, found `{}`", tok.kind.as_str()),
                    None,
                );
                self.ast.alloc_type(TypeNode {
                    kind: TypeNodeKind::Error,
                    span: tok.span,
                })
            }
        }
    }

    #[inline]
    fn token_to_prim_type(kind: TokenKind) -> Option<PrimType> {
        match kind {
            TokenKind::TyI8 => Some(PrimType::I8),
            TokenKind::TyI16 => Some(PrimType::I16),
            TokenKind::TyI32 => Some(PrimType::I32),
            TokenKind::TyI64 => Some(PrimType::I64),
            TokenKind::TyU8 => Some(PrimType::U8),
            TokenKind::TyU16 => Some(PrimType::U16),
            TokenKind::TyU32 => Some(PrimType::U32),
            TokenKind::TyU64 => Some(PrimType::U64),
            TokenKind::TyF32 => Some(PrimType::F32),
            TokenKind::TyF64 => Some(PrimType::F64),
            TokenKind::TyBool => Some(PrimType::Bool),
            TokenKind::TyVoid => Some(PrimType::Void),
            TokenKind::TyUsize => Some(PrimType::Usize),
            _ => None,
        }
    }

    fn parse_block(&mut self) -> StmtId {
        if self.depth >= MAX_RECURSION_DEPTH {
            let tok = self.peek();
            self.emit_depth_error("E0201", tok.span, "maximum block nesting depth exceeded");
            if !self.is_eof() && tok.kind != TokenKind::RBrace {
                self.advance();
            }
            return self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Error,
                span: tok.span,
            });
        }
        self.depth += 1;
        let res = self.parse_block_inner();
        self.depth -= 1;
        res
    }

    fn parse_block_inner(&mut self) -> StmtId {
        let Some(open) = self.expect(TokenKind::LBrace) else {
            let span = self.peek().span;
            return self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Error,
                span,
            });
        };
        let stmts_mark = self.scratch_stmts.len();
        while !self.is_eof() && self.peek_kind() != TokenKind::RBrace {
            if Self::is_non_stmt_top_level_start(self.peek_kind()) {
                break;
            }
            let before = self.pos;
            let stmt = self.parse_stmt();
            self.scratch_stmts.push(stmt);
            if self.pos == before {
                self.advance();
            }
        }
        let end = self
            .expect(TokenKind::RBrace)
            .map(|t| t.span)
            .unwrap_or_else(|| self.prev_span());
        let stmts = self.commit_extra_stmts(stmts_mark);
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::Block { stmts },
            span: open.span.merge(end),
        })
    }

    fn parse_stmt(&mut self) -> StmtId {
        if self.depth >= MAX_RECURSION_DEPTH {
            let tok = self.peek();
            self.emit_depth_error(
                "E0201",
                tok.span,
                "maximum statement nesting depth exceeded",
            );
            if !self.is_eof() && tok.kind != TokenKind::RBrace {
                self.advance();
            }
            return self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Error,
                span: tok.span,
            });
        }
        self.depth += 1;
        let stmt = match self.peek_kind() {
            TokenKind::LBrace => self.parse_block(),
            TokenKind::KwVar => self.parse_var_decl(),
            TokenKind::KwConst => self.parse_const_decl(),
            TokenKind::KwArena => self.parse_arena_stmt(),
            TokenKind::KwIf => self.parse_if_stmt(),
            TokenKind::KwWhile => self.parse_while_stmt(),
            TokenKind::KwFor => self.parse_for_stmt(),
            TokenKind::KwReturn => self.parse_return_stmt(),
            TokenKind::KwBreak => self.parse_break_stmt(),
            TokenKind::KwContinue => self.parse_continue_stmt(),
            TokenKind::Semi => {
                let tok = self.advance();
                self.emit_error("E0201", tok.span, "unexpected `;`", None);
                self.ast.alloc_stmt(Stmt {
                    kind: StmtKind::Error,
                    span: tok.span,
                })
            }
            _ => self.parse_expr_stmt(),
        };
        self.depth -= 1;
        stmt
    }

    fn parse_var_decl(&mut self) -> StmtId {
        let start = self.advance().span;
        let Some((name, _)) = self.expect_ident("variable name") else {
            self.sync_stmt();
            return self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Error,
                span: start.merge(self.prev_span()),
            });
        };
        let ty = if self.eat(TokenKind::Colon).is_some() {
            Some(self.parse_type())
        } else {
            None
        };
        self.expect(TokenKind::Eq);
        let init = self.parse_expr();
        let end = self.expect_semi_stmt();
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::VarDecl { name, ty, init },
            span: start.merge(end),
        })
    }

    fn parse_const_decl(&mut self) -> StmtId {
        let start = self.advance().span;
        let Some((name, _)) = self.expect_ident("constant name") else {
            self.sync_stmt();
            return self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Error,
                span: start.merge(self.prev_span()),
            });
        };
        let ty = if self.eat(TokenKind::Colon).is_some() {
            Some(self.parse_type())
        } else {
            None
        };
        self.expect(TokenKind::Eq);
        let init = self.parse_expr();
        let end = self.expect_semi_stmt();
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::ConstDecl { name, ty, init },
            span: start.merge(end),
        })
    }

    fn parse_arena_stmt(&mut self) -> StmtId {
        let start = self.advance().span;
        let Some((name, _)) = self.expect_ident("arena name") else {
            self.sync_stmt();
            return self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Error,
                span: start.merge(self.prev_span()),
            });
        };
        self.expect(TokenKind::LParen);
        let size = self.parse_expr();
        self.expect(TokenKind::RParen);
        let body = self.parse_block();
        let end = self.ast.stmt(body).span;
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::Arena { name, size, body },
            span: start.merge(end),
        })
    }

    fn parse_if_stmt(&mut self) -> StmtId {
        let start = self.advance().span;
        self.expect(TokenKind::LParen);
        let cond = self.parse_expr();
        self.expect(TokenKind::RParen);
        let then_branch = self.parse_block();
        let else_branch = if self.eat(TokenKind::KwElse).is_some() {
            if self.peek_kind() == TokenKind::KwIf {
                Some(self.parse_stmt())
            } else {
                Some(self.parse_block())
            }
        } else {
            None
        };
        let end = else_branch
            .map(|id| self.ast.stmt(id).span)
            .unwrap_or_else(|| self.ast.stmt(then_branch).span);
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::If {
                cond,
                then_branch,
                else_branch,
            },
            span: start.merge(end),
        })
    }

    fn parse_while_stmt(&mut self) -> StmtId {
        let start = self.advance().span;
        self.expect(TokenKind::LParen);
        let cond = self.parse_expr();
        self.expect(TokenKind::RParen);
        let body = self.parse_block();
        let end = self.ast.stmt(body).span;
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::While { cond, body },
            span: start.merge(end),
        })
    }

    fn parse_for_stmt(&mut self) -> StmtId {
        let start = self.advance().span;
        self.expect(TokenKind::LParen);

        let init = if self.eat(TokenKind::Semi).is_some() {
            None
        } else if self.peek_kind() == TokenKind::KwVar {
            Some(self.parse_var_decl())
        } else if matches!(
            self.peek_kind(),
            TokenKind::RParen | TokenKind::LBrace | TokenKind::Eof
        ) {
            self.expect(TokenKind::Semi);
            None
        } else {
            let expr = self.parse_expr();
            let expr_span = self.ast.expr(expr).span;
            let semi_span = self
                .expect(TokenKind::Semi)
                .map(|t| t.span)
                .unwrap_or(expr_span);
            Some(self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Expr(expr),
                span: expr_span.merge(semi_span),
            }))
        };

        let cond = if !matches!(
            self.peek_kind(),
            TokenKind::Semi | TokenKind::RParen | TokenKind::LBrace | TokenKind::Eof
        ) {
            Some(self.parse_expr())
        } else {
            None
        };
        self.expect(TokenKind::Semi);

        let step = if !matches!(
            self.peek_kind(),
            TokenKind::RParen | TokenKind::LBrace | TokenKind::Eof
        ) {
            Some(self.parse_expr())
        } else {
            None
        };
        self.expect(TokenKind::RParen);

        let body = self.parse_block();
        let end = self.ast.stmt(body).span;
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::For {
                init,
                cond,
                step,
                body,
            },
            span: start.merge(end),
        })
    }

    fn parse_return_stmt(&mut self) -> StmtId {
        let start = self.advance().span;
        if let Some(semi) = self.eat(TokenKind::Semi) {
            return self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Return { value: None },
                span: start.merge(semi.span),
            });
        }
        if Self::is_stmt_boundary(self.peek_kind()) {
            let end = self.expect_semi_stmt();
            return self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Return { value: None },
                span: start.merge(end),
            });
        }
        let value = Some(self.parse_expr());
        let end = self.expect_semi_stmt();
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::Return { value },
            span: start.merge(end),
        })
    }

    fn parse_break_stmt(&mut self) -> StmtId {
        let start = self.advance().span;
        let end = self.expect_semi_stmt();
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::Break,
            span: start.merge(end),
        })
    }

    fn parse_continue_stmt(&mut self) -> StmtId {
        let start = self.advance().span;
        let end = self.expect_semi_stmt();
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::Continue,
            span: start.merge(end),
        })
    }

    fn parse_expr_stmt(&mut self) -> StmtId {
        let before = self.pos;
        let expr = self.parse_expr();
        let expr_span = self.ast.expr(expr).span;
        if self.pos == before {
            self.sync_stmt();
            if self.pos == before {
                self.advance();
            }
            return self.ast.alloc_stmt(Stmt {
                kind: StmtKind::Error,
                span: expr_span,
            });
        }
        let end = self.expect_semi_stmt();
        self.ast.alloc_stmt(Stmt {
            kind: StmtKind::Expr(expr),
            span: expr_span.merge(end),
        })
    }

    fn parse_expr(&mut self) -> ExprId {
        self.parse_expr_bp(1)
    }

    fn parse_expr_bp(&mut self, min_bp: u8) -> ExprId {
        if self.depth >= MAX_RECURSION_DEPTH {
            let tok = self.peek();
            self.emit_depth_error(
                "E0203",
                tok.span,
                "maximum expression nesting depth exceeded",
            );
            if !self.is_eof()
                && !matches!(
                    tok.kind,
                    TokenKind::Semi | TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket
                )
            {
                self.advance();
            }
            return self.ast.alloc_expr(Expr {
                kind: ExprKind::Error,
                span: tok.span,
            });
        }
        self.depth += 1;
        let result = self.parse_expr_bp_inner(min_bp);
        self.depth -= 1;
        result
    }

    fn parse_expr_bp_inner(&mut self, min_bp: u8) -> ExprId {
        let mut lhs = self.parse_prefix();
        let mut chain_depth: u32 = 0;

        loop {
            let kind = self.peek_kind();

            if Self::is_postfix_start(kind) {
                if POSTFIX_L_BP < min_bp {
                    break;
                }
                if matches!(self.ast.expr(lhs).kind, ExprKind::Error) {
                    break;
                }
                if self.depth.saturating_add(chain_depth) >= MAX_RECURSION_DEPTH {
                    let span = self.peek().span;
                    self.emit_depth_error(
                        "E0203",
                        span,
                        "maximum expression nesting depth exceeded",
                    );
                    self.skip_remaining_postfix();
                    break;
                }
                chain_depth += 1;
                lhs = self.parse_postfix(lhs);
                continue;
            }

            if kind == TokenKind::KwAs {
                if CAST_L_BP < min_bp {
                    break;
                }
                if self.depth.saturating_add(chain_depth) >= MAX_RECURSION_DEPTH {
                    let span = self.peek().span;
                    self.emit_depth_error(
                        "E0203",
                        span,
                        "maximum expression nesting depth exceeded",
                    );
                    break;
                }
                chain_depth += 1;
                self.advance();
                let ty = self.parse_type();
                let span = self.ast.expr(lhs).span.merge(self.ast.ty(ty).span);
                lhs = self.ast.alloc_expr(Expr {
                    kind: ExprKind::Cast { expr: lhs, ty },
                    span,
                });
                continue;
            }

            // Right-associative assignment.
            if let Some(assign_op) = Self::token_to_assign_op(kind) {
                let (l_bp, r_bp) = (2, 1);
                if l_bp < min_bp {
                    break;
                }
                if self.depth.saturating_add(chain_depth) >= MAX_RECURSION_DEPTH {
                    let span = self.peek().span;
                    self.emit_depth_error(
                        "E0203",
                        span,
                        "maximum expression nesting depth exceeded",
                    );
                    break;
                }
                chain_depth += 1;
                self.advance();
                let value = self.parse_expr_bp(r_bp);
                let span = self.ast.expr(lhs).span.merge(self.ast.expr(value).span);
                lhs = self.ast.alloc_expr(Expr {
                    kind: ExprKind::Assign {
                        op: assign_op,
                        target: lhs,
                        value,
                    },
                    span,
                });
                continue;
            }

            if let Some((bin_op, l_bp, r_bp)) = Self::token_to_bin_op(kind) {
                if l_bp < min_bp {
                    break;
                }
                if self.depth.saturating_add(chain_depth) >= MAX_RECURSION_DEPTH {
                    let span = self.peek().span;
                    self.emit_depth_error(
                        "E0203",
                        span,
                        "maximum expression nesting depth exceeded",
                    );
                    break;
                }
                chain_depth += 1;
                self.advance();
                let rhs = self.parse_expr_bp(r_bp);
                let span = self.ast.expr(lhs).span.merge(self.ast.expr(rhs).span);
                lhs = self.ast.alloc_expr(Expr {
                    kind: ExprKind::Binary {
                        op: bin_op,
                        lhs,
                        rhs,
                    },
                    span,
                });
                continue;
            }

            break;
        }

        lhs
    }

    fn skip_remaining_postfix(&mut self) {
        while !self.is_eof() && Self::is_postfix_start(self.peek_kind()) {
            match self.peek_kind() {
                TokenKind::LParen => {
                    self.advance();
                    let mut nest: u32 = 1;
                    while !self.is_eof() && nest > 0 {
                        match self.peek_kind() {
                            TokenKind::LParen => {
                                nest = nest.saturating_add(1);
                                self.advance();
                            }
                            TokenKind::RParen => {
                                nest -= 1;
                                self.advance();
                            }
                            TokenKind::Semi | TokenKind::RBrace => break,
                            _ => {
                                self.advance();
                            }
                        }
                    }
                }
                TokenKind::LBracket => {
                    self.advance();
                    let mut nest: u32 = 1;
                    while !self.is_eof() && nest > 0 {
                        match self.peek_kind() {
                            TokenKind::LBracket => {
                                nest = nest.saturating_add(1);
                                self.advance();
                            }
                            TokenKind::RBracket => {
                                nest -= 1;
                                self.advance();
                            }
                            TokenKind::Semi | TokenKind::RBrace => break,
                            _ => {
                                self.advance();
                            }
                        }
                    }
                }
                TokenKind::Dot => {
                    self.advance();
                    if self.peek_kind() == TokenKind::Ident {
                        self.advance();
                    }
                }
                TokenKind::PlusPlus | TokenKind::MinusMinus => {
                    self.advance();
                }
                _ => break,
            }
        }
    }

    fn parse_prefix(&mut self) -> ExprId {
        let tok = self.peek();

        if let Some(op) = Self::token_to_unary_op(tok.kind) {
            self.advance();
            let operand = self.parse_expr_bp(PREFIX_R_BP);
            let span = tok.span.merge(self.ast.expr(operand).span);
            return self.ast.alloc_expr(Expr {
                kind: ExprKind::Unary { op, operand },
                span,
            });
        }

        match tok.kind {
            TokenKind::IntLit => {
                self.advance();
                let raw = self.slice(tok.span);
                let kind = match lexer::parse_int_literal(raw) {
                    Ok(v) => ExprKind::IntLit(v),
                    Err(msg) => {
                        self.emit_error(
                            "E0205",
                            tok.span,
                            format!("invalid integer literal `{raw}`: {msg}"),
                            None,
                        );
                        ExprKind::Error
                    }
                };
                self.ast.alloc_expr(Expr {
                    kind,
                    span: tok.span,
                })
            }
            TokenKind::FloatLit => {
                self.advance();
                let raw = self.slice(tok.span);
                let kind = match lexer::parse_float_literal(raw) {
                    Ok(v) => ExprKind::FloatLit(v),
                    Err(msg) => {
                        self.emit_error(
                            "E0205",
                            tok.span,
                            format!("invalid float literal `{raw}`: {msg}"),
                            None,
                        );
                        ExprKind::Error
                    }
                };
                self.ast.alloc_expr(Expr {
                    kind,
                    span: tok.span,
                })
            }
            TokenKind::MemSizeLit => {
                self.advance();
                let raw = self.slice(tok.span);
                let kind = match lexer::parse_mem_size_literal(raw) {
                    Ok(v) => ExprKind::MemSizeLit(v),
                    Err(msg) => {
                        self.emit_error(
                            "E0205",
                            tok.span,
                            format!("invalid memory size literal `{raw}`: {msg}"),
                            None,
                        );
                        ExprKind::Error
                    }
                };
                self.ast.alloc_expr(Expr {
                    kind,
                    span: tok.span,
                })
            }
            TokenKind::StringLit => {
                self.advance();
                let kind = match self.intern_string_literal(tok.span) {
                    Ok(sym) => ExprKind::StringLit(sym),
                    Err(msg) => {
                        self.emit_error(
                            "E0205",
                            tok.span,
                            format!("invalid string literal: {msg}"),
                            None,
                        );
                        ExprKind::Error
                    }
                };
                self.ast.alloc_expr(Expr {
                    kind,
                    span: tok.span,
                })
            }
            TokenKind::CharLit => {
                self.advance();
                let raw = self.slice(tok.span);
                let kind = match lexer::unescape_char_literal(raw) {
                    Ok(b) => ExprKind::CharLit(b),
                    Err(msg) => {
                        self.emit_error(
                            "E0205",
                            tok.span,
                            format!("invalid char literal: {msg}"),
                            None,
                        );
                        ExprKind::Error
                    }
                };
                self.ast.alloc_expr(Expr {
                    kind,
                    span: tok.span,
                })
            }
            TokenKind::KwTrue => {
                self.advance();
                self.ast.alloc_expr(Expr {
                    kind: ExprKind::BoolLit(true),
                    span: tok.span,
                })
            }
            TokenKind::KwFalse => {
                self.advance();
                self.ast.alloc_expr(Expr {
                    kind: ExprKind::BoolLit(false),
                    span: tok.span,
                })
            }
            TokenKind::KwNull => {
                self.advance();
                self.ast.alloc_expr(Expr {
                    kind: ExprKind::NullLit,
                    span: tok.span,
                })
            }
            TokenKind::Ident => {
                self.advance();
                let name = self.intern_span(tok.span);
                if self.peek_kind() == TokenKind::LBrace && self.is_struct_init_lookahead() {
                    self.parse_struct_init(name, tok.span)
                } else {
                    self.ast.alloc_expr(Expr {
                        kind: ExprKind::Ident(name),
                        span: tok.span,
                    })
                }
            }
            TokenKind::LParen => {
                self.advance();
                let inner = self.parse_expr();
                self.expect(TokenKind::RParen);
                inner
            }
            _ => {
                self.emit_error(
                    "E0203",
                    tok.span,
                    format!("expected expression, found `{}`", tok.kind.as_str()),
                    None,
                );
                self.ast.alloc_expr(Expr {
                    kind: ExprKind::Error,
                    span: tok.span,
                })
            }
        }
    }

    #[inline]
    fn is_struct_init_lookahead(&self) -> bool {
        let after_brace = self.peek_kind_at(1);
        after_brace == TokenKind::RBrace
            || (after_brace == TokenKind::Ident && self.peek_kind_at(2) == TokenKind::Colon)
    }

    fn parse_struct_init(&mut self, name: SymbolId, name_span: Span) -> ExprId {
        self.advance();
        let fields_mark = self.scratch_struct_init_fields.len();
        while !self.is_eof() && self.peek_kind() != TokenKind::RBrace {
            if Self::is_non_stmt_top_level_start(self.peek_kind()) {
                break;
            }
            let before = self.pos;
            if let Some((field_name, field_span)) = self.expect_ident("field name") {
                self.expect(TokenKind::Colon);
                let value = self.parse_expr();
                let val_span = self.ast.expr(value).span;
                self.scratch_struct_init_fields.push(StructInitField {
                    name: field_name,
                    value,
                    span: field_span.merge(val_span),
                });
            } else {
                while !self.is_eof()
                    && !matches!(
                        self.peek_kind(),
                        TokenKind::Comma | TokenKind::RBrace | TokenKind::Semi
                    )
                {
                    self.advance();
                }
            }
            if self.eat(TokenKind::Comma).is_none() && self.peek_kind() != TokenKind::RBrace {
                let tok = self.peek();
                self.emit_error(
                    "E0202",
                    tok.span,
                    format!("expected `,` or `}}`, found `{}`", tok.kind.as_str()),
                    None,
                );
                if !(tok.kind == TokenKind::Ident && self.peek_kind_at(1) == TokenKind::Colon) {
                    break;
                }
            }
            if self.pos == before {
                self.advance();
            }
        }
        let end = self
            .expect(TokenKind::RBrace)
            .map(|t| t.span)
            .unwrap_or_else(|| self.prev_span());
        let fields = self.commit_struct_init_fields(fields_mark);
        self.ast.alloc_expr(Expr {
            kind: ExprKind::StructInit { name, fields },
            span: name_span.merge(end),
        })
    }

    #[inline]
    fn is_postfix_start(kind: TokenKind) -> bool {
        matches!(
            kind,
            TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::Dot
                | TokenKind::PlusPlus
                | TokenKind::MinusMinus
        )
    }

    fn parse_postfix(&mut self, lhs: ExprId) -> ExprId {
        let lhs_span = self.ast.expr(lhs).span;
        match self.peek_kind() {
            TokenKind::LParen => {
                self.advance();
                let args_mark = self.scratch_exprs.len();
                while !self.is_eof() && self.peek_kind() != TokenKind::RParen {
                    if matches!(self.peek_kind(), TokenKind::Semi | TokenKind::RBrace) {
                        break;
                    }
                    let before = self.pos;
                    let arg = self.parse_expr();
                    self.scratch_exprs.push(arg);
                    if self.eat(TokenKind::Comma).is_none() && self.peek_kind() != TokenKind::RParen
                    {
                        let tok = self.peek();
                        self.emit_error(
                            "E0202",
                            tok.span,
                            format!("expected `,` or `)`, found `{}`", tok.kind.as_str()),
                            None,
                        );
                        break;
                    }
                    if self.pos == before {
                        self.advance();
                    }
                }
                let end = self
                    .expect(TokenKind::RParen)
                    .map(|t| t.span)
                    .unwrap_or_else(|| self.prev_span());
                let args = self.commit_extra_exprs(args_mark);
                self.ast.alloc_expr(Expr {
                    kind: ExprKind::Call { callee: lhs, args },
                    span: lhs_span.merge(end),
                })
            }
            TokenKind::LBracket => {
                self.advance();
                let index = self.parse_expr();
                let end = self
                    .expect(TokenKind::RBracket)
                    .map(|t| t.span)
                    .unwrap_or_else(|| self.prev_span());
                self.ast.alloc_expr(Expr {
                    kind: ExprKind::Index { target: lhs, index },
                    span: lhs_span.merge(end),
                })
            }
            TokenKind::Dot => {
                self.advance();
                // `arena.alloc(Type[, count])` takes a type as first argument, not an expr.
                if self.peek_kind() == TokenKind::Ident
                    && self.slice(self.peek().span) == "alloc"
                    && self.peek_kind_at(1) == TokenKind::LParen
                {
                    self.advance();
                    self.advance();
                    let ty = self.parse_type();
                    let count = if self.eat(TokenKind::Comma).is_some() {
                        Some(self.parse_expr())
                    } else {
                        None
                    };
                    let end = self
                        .expect(TokenKind::RParen)
                        .map(|t| t.span)
                        .unwrap_or_else(|| self.prev_span());
                    return self.ast.alloc_expr(Expr {
                        kind: ExprKind::ArenaAlloc {
                            arena: lhs,
                            ty,
                            count,
                        },
                        span: lhs_span.merge(end),
                    });
                }

                if let Some((name, field_span)) = self.expect_ident("field name") {
                    self.ast.alloc_expr(Expr {
                        kind: ExprKind::Field { target: lhs, name },
                        span: lhs_span.merge(field_span),
                    })
                } else {
                    self.ast.alloc_expr(Expr {
                        kind: ExprKind::Error,
                        span: lhs_span.merge(self.prev_span()),
                    })
                }
            }
            TokenKind::PlusPlus => {
                let op_tok = self.advance();
                self.ast.alloc_expr(Expr {
                    kind: ExprKind::Postfix {
                        op: PostfixOp::Inc,
                        operand: lhs,
                    },
                    span: lhs_span.merge(op_tok.span),
                })
            }
            TokenKind::MinusMinus => {
                let op_tok = self.advance();
                self.ast.alloc_expr(Expr {
                    kind: ExprKind::Postfix {
                        op: PostfixOp::Dec,
                        operand: lhs,
                    },
                    span: lhs_span.merge(op_tok.span),
                })
            }
            _ => lhs,
        }
    }

    fn intern_string_literal(&mut self, span: Span) -> Result<SymbolId, &'static str> {
        let raw = self.slice(span);
        if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            if !inner.as_bytes().contains(&b'\\') {
                return Ok(self.interner.intern(inner));
            }
        }
        let unescaped = lexer::unescape_string_literal(raw)?;
        Ok(self.interner.intern(&unescaped))
    }

    fn parse_string_symbol(&mut self, span: Span) -> SymbolId {
        match self.intern_string_literal(span) {
            Ok(sym) => sym,
            Err(msg) => {
                self.emit_error(
                    "E0205",
                    span,
                    format!("invalid string literal: {msg}"),
                    None,
                );
                self.interner.intern("")
            }
        }
    }

    #[inline]
    fn token_to_unary_op(kind: TokenKind) -> Option<UnaryOp> {
        match kind {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Bang => Some(UnaryOp::Not),
            TokenKind::Tilde => Some(UnaryOp::BitNot),
            TokenKind::Star => Some(UnaryOp::Deref),
            TokenKind::Amp => Some(UnaryOp::AddrOf),
            _ => None,
        }
    }

    #[inline]
    fn token_to_assign_op(kind: TokenKind) -> Option<AssignOp> {
        match kind {
            TokenKind::Eq => Some(AssignOp::Assign),
            TokenKind::PlusEq => Some(AssignOp::AddAssign),
            TokenKind::MinusEq => Some(AssignOp::SubAssign),
            TokenKind::StarEq => Some(AssignOp::MulAssign),
            TokenKind::SlashEq => Some(AssignOp::DivAssign),
            _ => None,
        }
    }

    #[inline]
    fn token_to_bin_op(kind: TokenKind) -> Option<(BinOp, u8, u8)> {
        match kind {
            TokenKind::PipePipe => Some((BinOp::Or, 3, 4)),
            TokenKind::AmpAmp => Some((BinOp::And, 5, 6)),
            TokenKind::Pipe => Some((BinOp::BitOr, 7, 8)),
            TokenKind::Caret => Some((BinOp::BitXor, 9, 10)),
            TokenKind::Amp => Some((BinOp::BitAnd, 11, 12)),
            TokenKind::EqEq => Some((BinOp::Eq, 13, 14)),
            TokenKind::BangEq => Some((BinOp::Ne, 13, 14)),
            TokenKind::Lt => Some((BinOp::Lt, 15, 16)),
            TokenKind::LtEq => Some((BinOp::Le, 15, 16)),
            TokenKind::Gt => Some((BinOp::Gt, 15, 16)),
            TokenKind::GtEq => Some((BinOp::Ge, 15, 16)),
            TokenKind::Shl => Some((BinOp::Shl, 17, 18)),
            TokenKind::Shr => Some((BinOp::Shr, 17, 18)),
            TokenKind::Plus => Some((BinOp::Add, 19, 20)),
            TokenKind::Minus => Some((BinOp::Sub, 19, 20)),
            TokenKind::Star => Some((BinOp::Mul, 21, 22)),
            TokenKind::Slash => Some((BinOp::Div, 21, 22)),
            TokenKind::Percent => Some((BinOp::Mod, 21, 22)),
            _ => None,
        }
    }
}
