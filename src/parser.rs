use crate::ast::*;
use crate::lexer::{Span, SpannedLexError, SpannedToken, Token, line_col, tokenize};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "parse error at {}:{}: {}",
            self.line, self.column, self.message
        )
    }
}

impl std::error::Error for ParseError {}

impl From<SpannedLexError> for ParseError {
    fn from(err: SpannedLexError) -> Self {
        Self {
            message: err.error.to_string(),
            span: err.span,
            line: err.line,
            column: err.column,
        }
    }
}

/// Parses an SDL schema file.
pub fn parse_schema(source: &str) -> Result<SchemaFile, ParseError> {
    let tokens = tokenize(source)?;
    let mut parser = Parser::new(source, tokens);
    parser.parse_schema_file()
}

/// Parses a single EdgeQL (Variant 2) statement (query, mutation, let, or expression).
pub fn parse_query(source: &str) -> Result<Statement, ParseError> {
    let tokens = tokenize(source)?;
    let mut parser = Parser::new(source, tokens);
    let stmt = parser.parse_statement()?;
    parser.eat(&Token::Semicolon);
    if !parser.is_eof() {
        return Err(parser.error_here(format!(
            "unexpected trailing token {:?}",
            parser.peek().unwrap()
        )));
    }
    Ok(stmt)
}

/// Parses a script containing one or more EdgeQL statements (e.g. `let` bindings + query).
pub fn parse_script(source: &str) -> Result<Vec<Statement>, ParseError> {
    let tokens = tokenize(source)?;
    let mut parser = Parser::new(source, tokens);
    let mut stmts = Vec::new();
    while !parser.is_eof() {
        if parser.eat(&Token::Semicolon) {
            continue;
        }
        stmts.push(parser.parse_statement()?);
        parser.eat(&Token::Semicolon);
    }
    Ok(stmts)
}

/// Parses a standalone expression (useful for defaults, filters, and testing).
pub fn parse_expr(source: &str) -> Result<Spanned<Expr>, ParseError> {
    let tokens = tokenize(source)?;
    let mut parser = Parser::new(source, tokens);
    let expr = parser.parse_expr_bp(0)?;
    if !parser.is_eof() {
        return Err(parser.error_here(format!(
            "unexpected trailing token {:?}",
            parser.peek().unwrap()
        )));
    }
    Ok(expr)
}

pub struct Parser<'a> {
    source: &'a str,
    tokens: Vec<SpannedToken>,
    pos: usize,
}

impl<'a> Parser<'a> {
    pub fn new(source: &'a str, tokens: Vec<SpannedToken>) -> Self {
        Self {
            source,
            tokens,
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos).map(|t| &t.token)
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset).map(|t| &t.token)
    }

    fn peek_span(&self) -> Span {
        self.tokens
            .get(self.pos)
            .map(|t| t.span.clone())
            .unwrap_or_else(|| self.source.len()..self.source.len())
    }

    fn prev_span(&self) -> Span {
        if self.pos > 0 {
            self.tokens[self.pos - 1].span.clone()
        } else {
            0..0
        }
    }

    fn advance(&mut self) -> Option<&SpannedToken> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn eat(&mut self, expected: &Token) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &Token) -> Result<Span, ParseError> {
        if self.peek() == Some(expected) {
            let span = self.peek_span();
            self.pos += 1;
            Ok(span)
        } else {
            let found = self
                .peek()
                .map(|t| format!("{t:?}"))
                .unwrap_or_else(|| "end of input".to_owned());
            Err(self.error_here(format!("expected {expected:?}, found {found}")))
        }
    }

    fn expect_ident(&mut self) -> Result<(String, Span), ParseError> {
        match self.peek().cloned() {
            Some(Token::Ident(name)) | Some(Token::QuotedIdent(name)) => {
                let span = self.peek_span();
                self.pos += 1;
                Ok((name, span))
            }
            other => {
                let found = other
                    .map(|t| format!("{t:?}"))
                    .unwrap_or_else(|| "end of input".to_owned());
                Err(self.error_here(format!("expected identifier, found {found}")))
            }
        }
    }

    fn expect_ident_like(&mut self) -> Result<(String, Span), ParseError> {
        if let Some(name) = self.peek().and_then(Token::as_ident_like) {
            let name = name.to_owned();
            let span = self.peek_span();
            self.pos += 1;
            Ok((name, span))
        } else {
            let found = self
                .peek()
                .map(|t| format!("{t:?}"))
                .unwrap_or_else(|| "end of input".to_owned());
            Err(self.error_here(format!("expected identifier, found {found}")))
        }
    }

    fn has_newline_before_current(&self) -> bool {
        if self.pos == 0 || self.pos >= self.tokens.len() {
            return true;
        }
        let prev_end = self.tokens[self.pos - 1].span.end;
        let curr_start = self.tokens[self.pos].span.start;
        self.source[prev_end..curr_start].contains('\n')
    }

    fn error_here(&self, message: impl Into<String>) -> ParseError {
        let span = self.peek_span();
        self.error_at(span, message)
    }

    fn error_at(&self, span: Span, message: impl Into<String>) -> ParseError {
        let (line, column) = line_col(self.source, span.start);
        ParseError {
            message: message.into(),
            span,
            line,
            column,
        }
    }

    // ========================================================================
    // SDL Parsing
    // ========================================================================

    pub fn parse_schema_file(&mut self) -> Result<SchemaFile, ParseError> {
        let mut schema_name = None;

        while self.eat(&Token::Semicolon) {}

        if self.eat(&Token::Schema) {
            let (name, _) = self.expect_ident_like()?;
            schema_name = Some(name);
            self.eat(&Token::Semicolon);
        }

        let mut items = Vec::new();
        while !self.is_eof() {
            if self.eat(&Token::Semicolon) {
                continue;
            }
            let start = self.peek_span().start;
            let item = match self.peek() {
                Some(Token::Mixin) => SchemaItem::Mixin(self.parse_mixin_def()?),
                Some(Token::Enum) => SchemaItem::Enum(self.parse_enum_def()?),
                Some(Token::Struct) => SchemaItem::Struct(self.parse_struct_def()?),
                Some(Token::Type) => SchemaItem::Type(self.parse_type_def()?),
                other => {
                    return Err(self.error_here(format!(
                        "expected `mixin`, `enum`, `struct`, or `type`, found {other:?}"
                    )));
                }
            };
            let end = self.prev_span().end;
            items.push(Spanned::new(item, start..end));
        }

        Ok(SchemaFile { schema_name, items })
    }

    fn parse_mixin_def(&mut self) -> Result<MixinDef, ParseError> {
        self.expect(&Token::Mixin)?;
        let (name, _) = self.expect_ident_like()?;
        let members = self.parse_type_members()?;
        Ok(MixinDef { name, members })
    }

    fn parse_enum_def(&mut self) -> Result<EnumDef, ParseError> {
        self.expect(&Token::Enum)?;
        let (name, _) = self.expect_ident_like()?;
        self.expect(&Token::LBrace)?;
        let mut variants = Vec::new();
        while !self.is_eof() && self.peek() != Some(&Token::RBrace) {
            let (variant, _) = self.expect_ident_like()?;
            variants.push(variant);
            self.eat(&Token::Comma);
        }
        self.expect(&Token::RBrace)?;
        Ok(EnumDef { name, variants })
    }

    fn parse_struct_def(&mut self) -> Result<StructDef, ParseError> {
        self.expect(&Token::Struct)?;
        let (name, _) = self.expect_ident_like()?;
        self.expect(&Token::LBrace)?;
        let mut fields = Vec::new();
        while !self.is_eof() && self.peek() != Some(&Token::RBrace) {
            if self.eat(&Token::Semicolon) || self.eat(&Token::Comma) {
                continue;
            }
            let start = self.peek_span().start;
            let (field_name, _) = self.expect_ident_like()?;
            let field = self.parse_field_def_after_name(field_name)?;
            let end = self.prev_span().end;
            fields.push(Spanned::new(field, start..end));
            self.eat(&Token::Semicolon);
            self.eat(&Token::Comma);
        }
        self.expect(&Token::RBrace)?;
        Ok(StructDef { name, fields })
    }

    fn parse_type_def(&mut self) -> Result<TypeDef, ParseError> {
        self.expect(&Token::Type)?;
        let (name, _) = self.expect_ident_like()?;
        let mut mixins = Vec::new();
        if self.eat(&Token::With) {
            loop {
                let (mixin, _) = self.expect_ident_like()?;
                mixins.push(mixin);
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }
        let members = self.parse_type_members()?;
        Ok(TypeDef {
            name,
            mixins,
            members,
        })
    }

    fn parse_type_members(&mut self) -> Result<Vec<Spanned<TypeMember>>, ParseError> {
        self.expect(&Token::LBrace)?;
        let mut members = Vec::new();
        while !self.is_eof() && self.peek() != Some(&Token::RBrace) {
            if self.eat(&Token::Semicolon) || self.eat(&Token::Comma) {
                continue;
            }
            let start = self.peek_span().start;
            let member = match self.peek() {
                Some(Token::At) => TypeMember::Attribute(self.parse_attribute(true)?),
                Some(Token::Policy) => TypeMember::Policy(self.parse_policy_def()?),
                _ => {
                    let (name, _) = self.expect_ident_like()?;
                    if self.eat(&Token::FatArrow) {
                        let expr = self.parse_expr_bp(0)?;
                        TypeMember::Computed(ComputedFieldDef { name, expr })
                    } else {
                        TypeMember::Field(self.parse_field_def_after_name(name)?)
                    }
                }
            };
            let end = self.prev_span().end;
            members.push(Spanned::new(member, start..end));
            self.eat(&Token::Semicolon);
            self.eat(&Token::Comma);
        }
        self.expect(&Token::RBrace)?;
        Ok(members)
    }

    fn parse_field_def_after_name(&mut self, name: String) -> Result<FieldDef, ParseError> {
        self.expect(&Token::Colon)?;
        let ty = self.parse_type_ref()?;

        let default = if self.eat(&Token::Eq) {
            Some(self.parse_expr_bp(0)?)
        } else {
            None
        };

        let via = if self.eat(&Token::Via) {
            let start = self.peek_span().start;
            let (target_type, _) = self.expect_ident_like()?;
            self.expect(&Token::Dot)?;
            let (target_field, end_span) = self.expect_ident_like()?;
            Some(ViaLink {
                target_type,
                target_field,
                span: start..end_span.end,
            })
        } else {
            None
        };

        // Inline field attributes must appear on the same line so a newline-separated
        // type-level directive (e.g. `@check(...)` or `@index(...)`) stays attached to the type.
        let mut attributes = Vec::new();
        while self.peek() == Some(&Token::At) && !self.has_newline_before_current() {
            let start = self.peek_span().start;
            let attr = self.parse_attribute(false)?;
            let end = self.prev_span().end;
            attributes.push(Spanned::new(attr, start..end));
        }

        Ok(FieldDef {
            name,
            ty,
            default,
            via,
            attributes,
        })
    }

    fn parse_policy_def(&mut self) -> Result<PolicyDef, ParseError> {
        self.expect(&Token::Policy)?;
        let (action, _) = self.expect_ident_like()?;
        self.expect(&Token::LParen)?;
        let mut params = Vec::new();
        while !self.is_eof() && self.peek() != Some(&Token::RParen) {
            let (param, _) = self.expect_ident()?;
            params.push(param);
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(&Token::RParen)?;
        self.expect(&Token::FatArrow)?;
        let expr = self.parse_expr_bp(0)?;
        Ok(PolicyDef {
            action,
            params,
            expr,
        })
    }

    fn parse_attribute(&mut self, allow_where: bool) -> Result<Attribute, ParseError> {
        self.expect(&Token::At)?;
        let (name, _) = self.expect_ident_like()?;

        let mut args = Vec::new();
        if self.eat(&Token::LParen) {
            while !self.is_eof() && self.peek() != Some(&Token::RParen) {
                let expr = self.parse_expr_bp(0)?;
                let direction = if self.eat(&Token::Asc) {
                    Some(SortDir::Asc)
                } else if self.eat(&Token::Desc) {
                    Some(SortDir::Desc)
                } else {
                    None
                };
                args.push(AttrArg { expr, direction });
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
            self.expect(&Token::RParen)?;
        }

        let where_clause = if allow_where && self.eat(&Token::Where) {
            Some(self.parse_expr_bp(0)?)
        } else {
            None
        };

        Ok(Attribute {
            name,
            args,
            where_clause,
        })
    }

    fn parse_type_ref(&mut self) -> Result<TypeRef, ParseError> {
        let mut ty = if self.eat(&Token::LBracket) {
            let inner = self.parse_type_ref()?;
            self.expect(&Token::RBracket)?;
            TypeRef::List(Box::new(inner))
        } else {
            let (name, _) = self.expect_ident_like()?;
            TypeRef::Named(name)
        };

        if self.eat(&Token::Question) {
            ty = TypeRef::Optional(Box::new(ty));
        }

        Ok(ty)
    }

    // ========================================================================
    // EdgeQL (Variant 2) Statements & Queries
    // ========================================================================

    pub fn parse_statement(&mut self) -> Result<Statement, ParseError> {
        match self.peek() {
            Some(Token::Let) => self.parse_let_stmt(),
            Some(Token::From) => {
                let start = self.peek_span().start;
                let query = self.parse_query()?;
                let end = self.prev_span().end;
                Ok(Statement::Query(Spanned::new(query, start..end)))
            }
            Some(Token::Insert) => {
                let start = self.peek_span().start;
                let stmt = self.parse_insert_stmt()?;
                let end = self.prev_span().end;
                Ok(Statement::Insert(Spanned::new(stmt, start..end)))
            }
            Some(Token::Update) => {
                let start = self.peek_span().start;
                let stmt = self.parse_update_stmt()?;
                let end = self.prev_span().end;
                Ok(Statement::Update(Spanned::new(stmt, start..end)))
            }
            Some(Token::Upsert) => {
                let start = self.peek_span().start;
                let stmt = self.parse_upsert_stmt()?;
                let end = self.prev_span().end;
                Ok(Statement::Upsert(Spanned::new(stmt, start..end)))
            }
            Some(Token::Delete) => {
                let start = self.peek_span().start;
                let stmt = self.parse_delete_stmt()?;
                let end = self.prev_span().end;
                Ok(Statement::Delete(Spanned::new(stmt, start..end)))
            }
            _ => Ok(Statement::Expr(self.parse_expr_bp(0)?)),
        }
    }

    fn parse_let_stmt(&mut self) -> Result<Statement, ParseError> {
        let start = self.expect(&Token::Let)?.start;
        let (name, _) = self.expect_ident()?;
        self.expect(&Token::Eq)?;
        let value = self.parse_expr_bp(0)?;
        let end = value.span.end;
        Ok(Statement::Let {
            name,
            value,
            span: start..end,
        })
    }

    fn parse_query(&mut self) -> Result<Query, ParseError> {
        self.expect(&Token::From)?;
        let mut distinct = self.eat(&Token::Distinct);
        let (binding, _) = self.expect_ident()?;
        self.expect(&Token::In)?;
        let source = self.parse_expr_bp(0)?;

        let mut filters = Vec::new();
        let mut recurse = None;
        let mut group_by = Vec::new();
        let mut order_by = Vec::new();
        let mut limit = None;
        let mut offset = None;
        let mut select = None;

        loop {
            match self.peek() {
                Some(Token::Where) => {
                    self.advance();
                    filters.push(self.parse_expr_bp(0)?);
                }
                Some(Token::Recurse) => {
                    if recurse.is_some() {
                        return Err(self.error_here("duplicate `recurse` clause"));
                    }
                    self.advance();
                    recurse = Some(self.parse_recurse_clause()?);
                }
                Some(Token::Group) => {
                    self.advance();
                    self.expect(&Token::By)?;
                    loop {
                        group_by.push(self.parse_expr_bp(0)?);
                        if self.peek() == Some(&Token::Comma) && !self.is_next_shape_field_after_comma() {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                }
                Some(Token::Order) => {
                    self.advance();
                    self.expect(&Token::By)?;
                    loop {
                        let expr = self.parse_expr_bp(0)?;
                        let direction = if self.eat(&Token::Desc) {
                            SortDir::Desc
                        } else {
                            self.eat(&Token::Asc);
                            SortDir::Asc
                        };
                        order_by.push(OrderItem { expr, direction });
                        if self.peek() == Some(&Token::Comma) && !self.is_next_shape_field_after_comma() {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                }
                Some(Token::Limit) => {
                    if limit.is_some() {
                        return Err(self.error_here("duplicate `limit` clause"));
                    }
                    self.advance();
                    limit = Some(self.parse_expr_bp(0)?);
                }
                Some(Token::Offset) => {
                    if offset.is_some() {
                        return Err(self.error_here("duplicate `offset` clause"));
                    }
                    self.advance();
                    offset = Some(self.parse_expr_bp(0)?);
                }
                Some(Token::Select) => {
                    self.advance();
                    if self.eat(&Token::Distinct) {
                        distinct = true;
                    }
                    select = Some(self.parse_select_clause()?);
                    break;
                }
                _ => break,
            }
        }

        Ok(Query {
            distinct,
            binding,
            source,
            filters,
            recurse,
            group_by,
            order_by,
            limit,
            offset,
            select,
        })
    }

    fn parse_recurse_clause(&mut self) -> Result<RecurseClause, ParseError> {
        if self.eat(&Token::LParen) {
            let relation = self.parse_expr_bp(0)?;
            let max_depth = if self.eat(&Token::Comma) {
                // Support both `recurse(c.replies, 5)` and `recurse(c.replies, max_depth: 5)`
                if matches!(self.peek(), Some(Token::Ident(s)) if s == "max_depth")
                    && self.peek_at(1) == Some(&Token::Colon)
                {
                    self.advance();
                    self.advance();
                }
                Some(self.parse_expr_bp(0)?)
            } else {
                None
            };
            self.expect(&Token::RParen)?;
            Ok(RecurseClause {
                relation,
                max_depth,
            })
        } else {
            let relation = self.parse_expr_bp(0)?;
            Ok(RecurseClause {
                relation,
                max_depth: None,
            })
        }
    }

    /// Guard so a nested `from ... order by x, next_shape_field: ...` stops before the outer comma.
    fn is_next_shape_field_after_comma(&self) -> bool {
        matches!(self.peek_at(1), Some(Token::RBrace))
            || (self.peek_at(1).and_then(Token::as_ident_like).is_some()
                && self.peek_at(2) == Some(&Token::Colon))
    }

    fn parse_select_clause(&mut self) -> Result<SelectClause, ParseError> {
        if self.peek() == Some(&Token::LBrace) {
            Ok(SelectClause::Shape(self.parse_shape()?))
        } else {
            Ok(SelectClause::Expr(self.parse_expr_bp(0)?))
        }
    }

    fn parse_shape(&mut self) -> Result<Shape, ParseError> {
        let start = self.expect(&Token::LBrace)?.start;
        let mut fields = Vec::new();

        while !self.is_eof() && self.peek() != Some(&Token::RBrace) {
            let field_start = self.peek_span().start;
            let field = if self.eat(&Token::Star) {
                ShapeField::Wildcard
            } else {
                let (name, _) = self.expect_ident_like()?;
                if self.eat(&Token::Colon) {
                    if self.peek() == Some(&Token::LBrace) {
                        let shape = self.parse_shape()?;
                        ShapeField::Nested { name, shape }
                    } else {
                        let expr = self.parse_expr_bp(0)?;
                        ShapeField::Computed { alias: name, expr }
                    }
                } else {
                    ShapeField::Field(name)
                }
            };
            let field_end = self.prev_span().end;
            fields.push(Spanned::new(field, field_start..field_end));

            if !self.eat(&Token::Comma) {
                break;
            }
        }

        let end = self.expect(&Token::RBrace)?.end;
        Ok(Shape {
            fields,
            span: start..end,
        })
    }

    fn parse_field_assign_block(&mut self) -> Result<Vec<FieldAssign>, ParseError> {
        self.expect(&Token::LBrace)?;
        let mut assigns = Vec::new();
        while !self.is_eof() && self.peek() != Some(&Token::RBrace) {
            let start = self.peek_span().start;
            let (name, _) = self.expect_ident_like()?;
            self.expect(&Token::Colon)?;
            let value = self.parse_expr_bp(0)?;
            let end = value.span.end;
            assigns.push(FieldAssign {
                name,
                value,
                span: start..end,
            });
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(&Token::RBrace)?;
        Ok(assigns)
    }

    fn parse_optional_returning(&mut self) -> Result<Option<SelectClause>, ParseError> {
        if self.eat(&Token::Returning) {
            Ok(Some(self.parse_select_clause()?))
        } else {
            Ok(None)
        }
    }

    fn parse_insert_stmt(&mut self) -> Result<InsertStmt, ParseError> {
        self.expect(&Token::Insert)?;
        let (target, _) = self.expect_ident_like()?;
        let fields = self.parse_field_assign_block()?;
        let returning = self.parse_optional_returning()?;
        Ok(InsertStmt {
            target,
            fields,
            returning,
        })
    }

    fn parse_update_stmt(&mut self) -> Result<UpdateStmt, ParseError> {
        self.expect(&Token::Update)?;
        let (binding, _) = self.expect_ident()?;
        self.expect(&Token::In)?;
        let source = self.parse_expr_bp(0)?;

        let mut filters = Vec::new();
        while self.eat(&Token::Where) {
            filters.push(self.parse_expr_bp(0)?);
        }

        self.expect(&Token::Set)?;
        let set = self.parse_field_assign_block()?;
        let returning = self.parse_optional_returning()?;
        Ok(UpdateStmt {
            binding,
            source,
            filters,
            set,
            returning,
        })
    }

    fn parse_upsert_stmt(&mut self) -> Result<UpsertStmt, ParseError> {
        self.expect(&Token::Upsert)?;
        let (target, _) = self.expect_ident_like()?;
        let fields = self.parse_field_assign_block()?;

        self.expect(&Token::On)?;
        self.expect(&Token::LParen)?;
        let mut conflict_fields = Vec::new();
        while !self.is_eof() && self.peek() != Some(&Token::RParen) {
            let (col, _) = self.expect_ident_like()?;
            conflict_fields.push(col);
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(&Token::RParen)?;

        self.expect(&Token::Set)?;
        let set = self.parse_field_assign_block()?;
        let returning = self.parse_optional_returning()?;
        Ok(UpsertStmt {
            target,
            fields,
            conflict_fields,
            set,
            returning,
        })
    }

    fn parse_delete_stmt(&mut self) -> Result<DeleteStmt, ParseError> {
        self.expect(&Token::Delete)?;
        let (binding, _) = self.expect_ident()?;
        self.expect(&Token::In)?;
        let source = self.parse_expr_bp(0)?;

        let mut filters = Vec::new();
        while self.eat(&Token::Where) {
            filters.push(self.parse_expr_bp(0)?);
        }

        let returning = self.parse_optional_returning()?;
        Ok(DeleteStmt {
            binding,
            source,
            filters,
            returning,
        })
    }

    // ========================================================================
    // Pratt Expression Parser
    // ========================================================================

    pub fn parse_expr_bp(&mut self, min_bp: u8) -> Result<Spanned<Expr>, ParseError> {
        let mut lhs = self.parse_prefix()?;

        loop {
            // Postfix operators (highest precedence: bp 80)
            if min_bp <= 80 {
                match self.peek() {
                    Some(Token::Dot) | Some(Token::QuestionDot) => {
                        let optional = self.peek() == Some(&Token::QuestionDot);
                        self.advance();
                        let (field, field_span) = self.expect_ident_like()?;
                        if self.peek() == Some(&Token::LParen) && !self.has_newline_before_current() {
                            let args = self.parse_arg_list()?;
                            let end = self.prev_span().end;
                            let start = lhs.span.start;
                            lhs = Spanned::new(
                                Expr::MethodCall {
                                    target: Box::new(lhs),
                                    method: field,
                                    args,
                                    optional,
                                },
                                start..end,
                            );
                        } else {
                            let start = lhs.span.start;
                            lhs = Spanned::new(
                                Expr::FieldAccess {
                                    target: Box::new(lhs),
                                    field,
                                    optional,
                                },
                                start..field_span.end,
                            );
                        }
                        continue;
                    }
                    Some(Token::LParen) if !self.has_newline_before_current() => {
                        let args = self.parse_arg_list()?;
                        let start = lhs.span.start;
                        let end = self.prev_span().end;
                        lhs = Spanned::new(
                            Expr::Call {
                                callee: Box::new(lhs),
                                args,
                            },
                            start..end,
                        );
                        continue;
                    }
                    Some(Token::LBracket) if !self.has_newline_before_current() => {
                        self.advance();
                        let index = self.parse_expr_bp(0)?;
                        let end = self.expect(&Token::RBracket)?.end;
                        let start = lhs.span.start;
                        lhs = Spanned::new(
                            Expr::Index {
                                target: Box::new(lhs),
                                index: Box::new(index),
                            },
                            start..end,
                        );
                        continue;
                    }
                    Some(Token::Bang) if !self.has_newline_before_current() => {
                        let end = self.advance().unwrap().span.end;
                        let start = lhs.span.start;
                        lhs = Spanned::new(Expr::Unwrap(Box::new(lhs)), start..end);
                        continue;
                    }
                    _ => {}
                }
            }

            // Type cast `expr as Type` (bp 60)
            if self.peek() == Some(&Token::As) && min_bp <= 60 {
                self.advance();
                let ty = self.parse_type_ref()?;
                let start = lhs.span.start;
                let end = self.prev_span().end;
                lhs = Spanned::new(
                    Expr::Cast {
                        expr: Box::new(lhs),
                        ty,
                    },
                    start..end,
                );
                continue;
            }

            // Infix binary operators
            let Some((op, l_bp, r_bp)) = self.peek().and_then(infix_binding_power) else {
                break;
            };

            if l_bp < min_bp {
                break;
            }

            self.advance();
            let rhs = self.parse_expr_bp(r_bp)?;
            let span = lhs.span.start..rhs.span.end;
            lhs = Spanned::new(
                Expr::Binary {
                    left: Box::new(lhs),
                    op,
                    right: Box::new(rhs),
                },
                span,
            );
        }

        Ok(lhs)
    }

    fn parse_prefix(&mut self) -> Result<Spanned<Expr>, ParseError> {
        let start = self.peek_span().start;
        match self.peek().cloned() {
            Some(Token::Int(v)) => {
                let span = self.advance().unwrap().span.clone();
                Ok(Spanned::new(Expr::Literal(Literal::Int(v)), span))
            }
            Some(Token::Float(v)) => {
                let span = self.advance().unwrap().span.clone();
                Ok(Spanned::new(Expr::Literal(Literal::Float(v)), span))
            }
            Some(Token::String(s)) => {
                let span = self.advance().unwrap().span.clone();
                Ok(Spanned::new(Expr::Literal(Literal::String(s)), span))
            }
            Some(Token::Bool(b)) => {
                let span = self.advance().unwrap().span.clone();
                Ok(Spanned::new(Expr::Literal(Literal::Bool(b)), span))
            }
            Some(Token::Null) => {
                let span = self.advance().unwrap().span.clone();
                Ok(Spanned::new(Expr::Literal(Literal::Null), span))
            }
            Some(Token::SelfKw) => {
                let span = self.advance().unwrap().span.clone();
                Ok(Spanned::new(Expr::SelfRef, span))
            }
            Some(Token::Param(name)) => {
                let span = self.advance().unwrap().span.clone();
                Ok(Spanned::new(Expr::Param(name), span))
            }
            Some(Token::From) => {
                let query = self.parse_query()?;
                let end = self.prev_span().end;
                Ok(Spanned::new(Expr::Query(Box::new(query)), start..end))
            }
            Some(Token::Ident(name)) | Some(Token::QuotedIdent(name)) => {
                let span = self.advance().unwrap().span.clone();
                if self.eat(&Token::FatArrow) {
                    let body = self.parse_expr_bp(0)?;
                    let end = body.span.end;
                    Ok(Spanned::new(
                        Expr::Lambda {
                            params: vec![name],
                            body: Box::new(body),
                        },
                        start..end,
                    ))
                } else {
                    Ok(Spanned::new(Expr::Ident(name), span))
                }
            }
            Some(Token::Bang) => {
                self.advance();
                let expr = self.parse_expr_bp(70)?;
                let end = expr.span.end;
                Ok(Spanned::new(
                    Expr::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(expr),
                    },
                    start..end,
                ))
            }
            Some(Token::Minus) => {
                self.advance();
                let expr = self.parse_expr_bp(70)?;
                let end = expr.span.end;
                Ok(Spanned::new(
                    Expr::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(expr),
                    },
                    start..end,
                ))
            }
            Some(Token::LParen) => {
                if self.is_lambda_paren() {
                    self.advance(); // `(`
                    let mut params = Vec::new();
                    while self.peek() != Some(&Token::RParen) {
                        let (param, _) = self.expect_ident()?;
                        params.push(param);
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                    self.expect(&Token::RParen)?;
                    self.expect(&Token::FatArrow)?;
                    let body = self.parse_expr_bp(0)?;
                    let end = body.span.end;
                    Ok(Spanned::new(
                        Expr::Lambda {
                            params,
                            body: Box::new(body),
                        },
                        start..end,
                    ))
                } else {
                    self.advance(); // `(`
                    let inner = self.parse_expr_bp(0)?;
                    let end = self.expect(&Token::RParen)?.end;
                    Ok(Spanned::new(inner.node, start..end))
                }
            }
            Some(Token::LBracket) => {
                self.advance();
                let mut items = Vec::new();
                while !self.is_eof() && self.peek() != Some(&Token::RBracket) {
                    items.push(self.parse_expr_bp(0)?);
                    if !self.eat(&Token::Comma) {
                        break;
                    }
                }
                let end = self.expect(&Token::RBracket)?.end;
                Ok(Spanned::new(Expr::List(items), start..end))
            }
            Some(Token::LBrace) => {
                let fields = self.parse_field_assign_block()?;
                let end = self.prev_span().end;
                Ok(Spanned::new(Expr::Object(fields), start..end))
            }
            other => {
                let found = other
                    .map(|t| format!("{t:?}"))
                    .unwrap_or_else(|| "end of input".to_owned());
                Err(self.error_here(format!("expected expression, found {found}")))
            }
        }
    }

    fn parse_arg_list(&mut self) -> Result<Vec<Spanned<Expr>>, ParseError> {
        self.expect(&Token::LParen)?;
        let mut args = Vec::new();
        while !self.is_eof() && self.peek() != Some(&Token::RParen) {
            args.push(self.parse_expr_bp(0)?);
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(&Token::RParen)?;
        Ok(args)
    }

    /// Lookahead to distinguish `(a, b) => expr` / `() => expr` from `(expr)`.
    fn is_lambda_paren(&self) -> bool {
        if self.peek() != Some(&Token::LParen) {
            return false;
        }
        let mut offset = 1;
        if self.peek_at(offset) == Some(&Token::RParen) {
            return self.peek_at(offset + 1) == Some(&Token::FatArrow);
        }
        loop {
            match self.peek_at(offset) {
                Some(Token::Ident(_)) | Some(Token::QuotedIdent(_)) => offset += 1,
                _ => return false,
            }
            match self.peek_at(offset) {
                Some(Token::Comma) => {
                    offset += 1;
                    if self.peek_at(offset) == Some(&Token::RParen) {
                        return self.peek_at(offset + 1) == Some(&Token::FatArrow);
                    }
                }
                Some(Token::RParen) => {
                    return self.peek_at(offset + 1) == Some(&Token::FatArrow);
                }
                _ => return false,
            }
        }
    }
}

fn infix_binding_power(token: &Token) -> Option<(BinaryOp, u8, u8)> {
    match token {
        Token::OrOr => Some((BinaryOp::Or, 10, 11)),
        Token::AndAnd => Some((BinaryOp::And, 20, 21)),
        Token::EqEq => Some((BinaryOp::Eq, 30, 31)),
        Token::BangEq => Some((BinaryOp::NotEq, 30, 31)),
        Token::Lt => Some((BinaryOp::Lt, 30, 31)),
        Token::LtEq => Some((BinaryOp::LtEq, 30, 31)),
        Token::Gt => Some((BinaryOp::Gt, 30, 31)),
        Token::GtEq => Some((BinaryOp::GtEq, 30, 31)),
        Token::In => Some((BinaryOp::In, 30, 31)),
        // Right-associative `??`, tighter than comparisons so `a ?? 0 > 1` parses as `(a ?? 0) > 1`
        Token::DoubleQuestion => Some((BinaryOp::Coalesce, 36, 35)),
        Token::Plus => Some((BinaryOp::Add, 40, 41)),
        Token::Minus => Some((BinaryOp::Sub, 40, 41)),
        Token::Star => Some((BinaryOp::Mul, 50, 51)),
        Token::Slash => Some((BinaryOp::Div, 50, 51)),
        Token::Percent => Some((BinaryOp::Mod, 50, 51)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_modern_sdl() {
        let sdl = r#"
            schema app

            mixin Timestamps {
                created_at: timestamptz = now()
                updated_at: timestamptz = now()
            }

            enum Role {
                User,
                Admin,
                Mod,
            }

            struct Address {
                city: str
                zip: str
            }

            type User with Timestamps {
                name: str
                email: str @unique
                age: int = 0
                role: Role = Role.User
                address: Address?

                tags: [str] @index(gin)
                best_friend: User? @on_delete(set_null)
                friends: [User]
                posts: [Post] via Post.author

                is_adult => self.age >= 18

                policy read(u, ctx) => u.id == ctx.user_id

                @check(self.age >= 0)
                @unique(email) where self.deleted_at == null
            }

            type Post with Timestamps {
                title: str
                published: bool = false
                views: int = 0
                author: User @on_delete(cascade)
                keywords: [str] @index(gin)

                @index(author, views desc) where self.published
            }
        "#;

        let file = parse_schema(sdl).expect("schema parse failed");
        assert_eq!(file.schema_name.as_deref(), Some("app"));
        assert_eq!(file.items.len(), 5);

        let SchemaItem::Type(user) = &file.items[3].node else {
            panic!("expected User type");
        };
        assert_eq!(user.name, "User");
        assert_eq!(user.mixins, vec!["Timestamps"]);
        // 9 fields + 1 computed + 1 policy + 2 type-level directives = 13 members
        assert_eq!(user.members.len(), 13);

        // Verify inline attribute `@unique` attached to `email`
        let TypeMember::Field(email_field) = &user.members[1].node else {
            panic!("expected email field");
        };
        assert_eq!(email_field.attributes.len(), 1);
        assert_eq!(email_field.attributes[0].node.name, "unique");

        // Verify `posts: [Post] via Post.author`
        let TypeMember::Field(posts_field) = &user.members[8].node else {
            panic!("expected posts field");
        };
        assert_eq!(posts_field.name, "posts");
        assert_eq!(
            posts_field.ty,
            TypeRef::List(Box::new(TypeRef::Named("Post".into())))
        );
        let via = posts_field.via.as_ref().expect("expected via link");
        assert_eq!(via.target_type, "Post");
        assert_eq!(via.target_field, "author");

        // Verify `@check(self.age >= 0)` did NOT attach to the previous member
        assert!(matches!(user.members[11].node, TypeMember::Attribute(ref a) if a.name == "check"));
        assert!(matches!(
            user.members[12].node,
            TypeMember::Attribute(ref a) if a.name == "unique" && a.where_clause.is_some()
        ));

        // Verify Post partial index `@index(author, views desc) where self.published`
        let SchemaItem::Type(post) = &file.items[4].node else {
            panic!("expected Post type");
        };
        let TypeMember::Attribute(idx) = &post.members[5].node else {
            panic!("expected index directive");
        };
        assert_eq!(idx.name, "index");
        assert_eq!(idx.args.len(), 2);
        assert_eq!(idx.args[0].direction, None);
        assert_eq!(idx.args[1].direction, Some(SortDir::Desc));
        assert!(idx.where_clause.is_some());
    }

    #[test]
    fn parses_deep_graph_query_variant_2() {
        let query = r#"
            from u in User
            where u.id == $me
            where u.posts.any(p => p.published && p.views > 100)
            order by u.created_at desc
            limit 20
            select {
                *,
                best_friend: {
                    name,
                    email
                },
                friend_name: u.best_friend?.name ?? "none",
                top_posts: from p in u.posts
                    where p.published
                    order by p.views desc
                    limit 3
                    select {
                        title,
                        views,
                        friend_comments: from c in p.comments
                            where c.author in u.friends
                            order by c.created_at desc
                            limit 5
                            select {
                                body,
                                author: { id, name }
                            },
                        total_comments: p.comments.count()
                    },
                draft_count: (from p in u.posts where !p.published).count()
            }
        "#;

        let Statement::Query(q) = parse_query(query).expect("query parse failed") else {
            panic!("expected query statement");
        };
        let q = q.node;
        assert_eq!(q.binding, "u");
        assert_eq!(q.filters.len(), 2);
        assert_eq!(q.order_by.len(), 1);
        assert_eq!(q.order_by[0].direction, SortDir::Desc);
        assert!(q.limit.is_some());

        let Some(SelectClause::Shape(shape)) = q.select else {
            panic!("expected shape select");
        };
        assert_eq!(shape.fields.len(), 5);
        assert_eq!(shape.fields[0].node, ShapeField::Wildcard);
        assert!(matches!(
            &shape.fields[1].node,
            ShapeField::Nested { name, shape } if name == "best_friend" && shape.fields.len() == 2
        ));
        assert!(matches!(
            &shape.fields[3].node,
            ShapeField::Computed { alias, expr }
                if alias == "top_posts" && matches!(expr.node, Expr::Query(_))
        ));
    }

    #[test]
    fn parses_operator_precedence_and_lambdas() {
        let expr = parse_expr(r#"u.best_friend?.age ?? 0 >= 18 && !u.banned && "rust" in u.tags"#)
            .expect("expr parse failed");

        // Top-level should be `((...) && (!u.banned)) && ("rust" in u.tags)`
        let Expr::Binary { left, op, right } = expr.node else {
            panic!("expected top-level binary");
        };
        assert_eq!(op, BinaryOp::And);
        assert!(matches!(right.node, Expr::Binary { op: BinaryOp::In, .. }));

        let Expr::Binary { left: l2, op: op2, .. } = left.node else {
            panic!("expected nested binary");
        };
        assert_eq!(op2, BinaryOp::And);
        // `(u.best_friend?.age ?? 0) >= 18`
        let Expr::Binary { left: cmp_lhs, op: cmp_op, .. } = l2.node else {
            panic!("expected comparison");
        };
        assert_eq!(cmp_op, BinaryOp::GtEq);
        assert!(matches!(
            cmp_lhs.node,
            Expr::Binary { op: BinaryOp::Coalesce, .. }
        ));

        // Multi-param lambda
        let lam = parse_expr("(p, ctx) => p.published || p.author.id == ctx.user_id")
            .expect("lambda parse failed");
        let Expr::Lambda { params, .. } = lam.node else {
            panic!("expected lambda");
        };
        assert_eq!(params, vec!["p", "ctx"]);
    }

    #[test]
    fn parses_mutations_and_let_script() {
        let script = r#"
            let author = (from u in User where u.email == $email).first!

            insert Post {
                title: $title,
                keywords: ["rust", "postgres"],
                author: author
            }
            returning {
                id,
                title,
                author: { name }
            }

            update u in User
            where u.id == $user_id
            set {
                age: u.age + 1,
                friends: add(from f in User where f.id == $friend_id)
            }
            returning { id, age }

            upsert User {
                email: $email,
                name: $name
            }
            on (email)
            set {
                name: $name
            }
            returning { id, email }

            delete u in User
            where u.id == $user_id
            returning { id }
        "#;

        let stmts = parse_script(script).expect("script parse failed");
        assert_eq!(stmts.len(), 5);
        assert!(matches!(stmts[0], Statement::Let { ref name, .. } if name == "author"));
        assert!(matches!(stmts[1], Statement::Insert(_)));
        assert!(matches!(stmts[2], Statement::Update(_)));
        assert!(matches!(stmts[3], Statement::Upsert(_)));
        assert!(matches!(stmts[4], Statement::Delete(_)));
    }

    #[test]
    fn parses_group_by_and_recurse() {
        let q1 = r#"
            from p in Post
            where p.published
            group by p.author.name
            select {
                author: p.key,
                total_views: p.items.sum(x => x.views)
            }
        "#;
        let Statement::Query(q1) = parse_query(q1).expect("group by failed") else {
            panic!("expected query");
        };
        assert_eq!(q1.node.group_by.len(), 1);

        let q2 = r#"
            from c in Comment
            where c.id == $root_id
            recurse(c.replies, max_depth: 5)
            select { id, body }
        "#;
        let Statement::Query(q2) = parse_query(q2).expect("recurse failed") else {
            panic!("expected query");
        };
        let rec = q2.node.recurse.expect("expected recurse clause");
        assert!(rec.max_depth.is_some());
    }

    #[test]
    fn reports_helpful_parse_errors() {
        let err = parse_query("from u User select { id }").unwrap_err();
        assert_eq!(err.line, 1);
        assert!(err.message.contains("In"));

        let err = parse_schema("type User { age int }").unwrap_err();
        assert!(err.message.contains("Colon"));
    }
}
