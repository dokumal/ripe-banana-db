use crate::lexer::{LexError, Span, SpannedToken, Token, tokenize};
use std::fmt;

/// Oberster AST-Knoten für eine einzelne EdgeQL-Abfrage.
#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    Select(SelectQuery),
    Insert(InsertQuery),
    Update(UpdateQuery),
    Delete(DeleteQuery),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectQuery {
    pub target: String,
    pub shape: Option<Vec<ShapeElement>>,
    pub filter: Option<Expr>,
    pub order_by: Vec<OrderBy>,
    pub offset: Option<u64>,
    pub limit: Option<u64>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShapeElement {
    pub name: String,
    /// Wenn gesetzt, handelt es sich um einen verschachtelten Link-Shape (`friends: { name }`).
    pub shape: Option<Vec<ShapeElement>>,
    pub filter: Option<Expr>,
    pub order_by: Vec<OrderBy>,
    pub offset: Option<u64>,
    pub limit: Option<u64>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderBy {
    pub expr: Expr,
    pub direction: SortDirection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InsertQuery {
    pub target: String,
    pub assignments: Vec<Assignment>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateQuery {
    pub target: String,
    pub filter: Option<Expr>,
    pub assignments: Vec<Assignment>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeleteQuery {
    pub target: String,
    pub filter: Option<Expr>,
    pub order_by: Vec<OrderBy>,
    pub offset: Option<u64>,
    pub limit: Option<u64>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    pub field: String,
    pub op: AssignOp,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    /// `:=` (setzen / ersetzen)
    Set,
    /// `+=` (Elemente zu `multi`-Property oder `multi`-Link hinzufügen)
    Add,
    /// `-=` (Elemente aus `multi`-Property oder `multi`-Link entfernen)
    Remove,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    /// Relativer Pfad wie `.name` oder `.friends.best_friend.name`.
    Path(Vec<String>),
    /// Set-Literal wie `{'rust', 'postgres'}` oder `{}`.
    Set(Vec<Expr>),
    /// Geklammerte Subquery wie `(SELECT User FILTER .name = 'Bob')`.
    Subquery(Box<SelectQuery>),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        left: Box<Expr>,
        op: BinaryOp,
        right: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Neg,
    Exists,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Or,
    And,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    In,
    NotIn,
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParseError {
    Lex(LexError),
    UnexpectedToken {
        expected: String,
        found: Token,
        span: Span,
    },
    UnexpectedEof {
        expected: String,
    },
    InvalidSyntax {
        message: String,
        span: Span,
    },
}

impl From<LexError> for ParseError {
    fn from(err: LexError) -> Self {
        Self::Lex(err)
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lex(err) => write!(f, "Lexer-Fehler: {err}"),
            Self::UnexpectedToken {
                expected,
                found,
                span,
            } => write!(
                f,
                "Syntaxfehler an {}..{}: erwartet {expected}, gefunden {found:?}",
                span.start, span.end
            ),
            Self::UnexpectedEof { expected } => {
                write!(f, "Unerwartetes Ende der Query: erwartet {expected}")
            }
            Self::InvalidSyntax { message, span } => {
                write!(
                    f,
                    "Syntaxfehler an {}..{}: {message}",
                    span.start, span.end
                )
            }
        }
    }
}

impl std::error::Error for ParseError {}

/// Parst eine einzelne EdgeQL-Query in den Query-AST.
pub fn parse_query(input: &str) -> Result<Query, ParseError> {
    let tokens = tokenize(input)?;
    let mut parser = EdgeQlParser::new(&tokens);
    let query = parser.parse_query()?;
    parser.eat(&Token::Semicolon);

    if let Some(extra) = parser.peek() {
        return Err(ParseError::UnexpectedToken {
            expected: "Ende der Query".to_string(),
            found: extra.token.clone(),
            span: extra.span.clone(),
        });
    }

    Ok(query)
}

struct EdgeQlParser<'a> {
    tokens: &'a [SpannedToken],
    pos: usize,
}

impl<'a> EdgeQlParser<'a> {
    fn new(tokens: &'a [SpannedToken]) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&'a SpannedToken> {
        self.tokens.get(self.pos)
    }

    fn peek_token(&self) -> Option<&'a Token> {
        self.peek().map(|t| &t.token)
    }

    fn peek_next_token(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos + 1).map(|t| &t.token)
    }

    fn advance(&mut self) -> Option<&'a SpannedToken> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn last_end(&self) -> usize {
        self.pos
            .checked_sub(1)
            .and_then(|i| self.tokens.get(i))
            .map(|t| t.span.end)
            .unwrap_or(0)
    }

    fn eat(&mut self, expected: &Token) -> bool {
        if self.peek_token() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: Token) -> Result<&'a SpannedToken, ParseError> {
        match self.advance() {
            Some(tok) if tok.token == expected => Ok(tok),
            Some(tok) => Err(ParseError::UnexpectedToken {
                expected: format!("{expected:?}"),
                found: tok.token.clone(),
                span: tok.span.clone(),
            }),
            None => Err(ParseError::UnexpectedEof {
                expected: format!("{expected:?}"),
            }),
        }
    }

    fn expect_ident(&mut self, what: &str) -> Result<(String, Span), ParseError> {
        match self.advance() {
            Some(SpannedToken {
                token: Token::Ident(name),
                span,
            }) => Ok((name.clone(), span.clone())),
            Some(SpannedToken { token, span }) if unreserved_field_name(token).is_some() => {
                Ok((unreserved_field_name(token).unwrap().to_string(), span.clone()))
            }
            Some(tok) => Err(ParseError::UnexpectedToken {
                expected: what.to_string(),
                found: tok.token.clone(),
                span: tok.span.clone(),
            }),
            None => Err(ParseError::UnexpectedEof {
                expected: what.to_string(),
            }),
        }
    }

    fn expect_u64(&mut self, what: &str) -> Result<u64, ParseError> {
        match self.advance() {
            Some(SpannedToken {
                token: Token::Int(n),
                span,
            }) => u64::try_from(*n).map_err(|_| ParseError::InvalidSyntax {
                message: format!("{what} darf nicht negativ sein"),
                span: span.clone(),
            }),
            Some(tok) => Err(ParseError::UnexpectedToken {
                expected: what.to_string(),
                found: tok.token.clone(),
                span: tok.span.clone(),
            }),
            None => Err(ParseError::UnexpectedEof {
                expected: what.to_string(),
            }),
        }
    }

    fn parse_query(&mut self) -> Result<Query, ParseError> {
        match self.peek_token() {
            Some(Token::Select) => Ok(Query::Select(self.parse_select()?)),
            Some(Token::Insert) => Ok(Query::Insert(self.parse_insert()?)),
            Some(Token::Update) => Ok(Query::Update(self.parse_update()?)),
            Some(Token::Delete) => Ok(Query::Delete(self.parse_delete()?)),
            Some(tok) => Err(ParseError::UnexpectedToken {
                expected: "SELECT, INSERT, UPDATE oder DELETE".to_string(),
                found: tok.clone(),
                span: self.peek().unwrap().span.clone(),
            }),
            None => Err(ParseError::UnexpectedEof {
                expected: "SELECT, INSERT, UPDATE oder DELETE".to_string(),
            }),
        }
    }

    fn parse_select(&mut self) -> Result<SelectQuery, ParseError> {
        let start = self.expect(Token::Select)?.span.start;
        let (target, _) = self.expect_ident("Typname")?;

        let shape = if self.peek_token() == Some(&Token::LBrace) {
            Some(self.parse_shape()?)
        } else {
            None
        };

        let clauses = self.parse_query_clauses()?;
        let end = self.last_end();

        Ok(SelectQuery {
            target,
            shape,
            filter: clauses.filter,
            order_by: clauses.order_by,
            offset: clauses.offset,
            limit: clauses.limit,
            span: start..end,
        })
    }

    fn parse_shape(&mut self) -> Result<Vec<ShapeElement>, ParseError> {
        self.expect(Token::LBrace)?;
        let mut elements = Vec::new();

        while let Some(tok) = self.peek_token() {
            if *tok == Token::RBrace {
                break;
            }
            elements.push(self.parse_shape_element()?);
            if !self.eat(&Token::Comma) {
                break;
            }
        }

        self.expect(Token::RBrace)?;
        Ok(elements)
    }

    fn parse_shape_element(&mut self) -> Result<ShapeElement, ParseError> {
        let (name, name_span) = self.expect_ident("Feldname im Shape")?;

        let (shape, clauses) = if self.eat(&Token::Colon) {
            let nested = self.parse_shape()?;
            let clauses = self.parse_query_clauses()?;
            (Some(nested), clauses)
        } else {
            (None, QueryClauses::default())
        };

        let end = self.last_end().max(name_span.end);
        Ok(ShapeElement {
            name,
            shape,
            filter: clauses.filter,
            order_by: clauses.order_by,
            offset: clauses.offset,
            limit: clauses.limit,
            span: name_span.start..end,
        })
    }

    fn parse_insert(&mut self) -> Result<InsertQuery, ParseError> {
        let start = self.expect(Token::Insert)?.span.start;
        let (target, _) = self.expect_ident("Typname")?;
        let assignments = self.parse_assignment_block(false)?;
        let end = self.last_end();

        Ok(InsertQuery {
            target,
            assignments,
            span: start..end,
        })
    }

    fn parse_update(&mut self) -> Result<UpdateQuery, ParseError> {
        let start = self.expect(Token::Update)?.span.start;
        let (target, _) = self.expect_ident("Typname")?;

        let filter = if self.eat(&Token::Filter) {
            Some(self.parse_expr(0)?)
        } else {
            None
        };

        self.expect(Token::Set)?;
        let assignments = self.parse_assignment_block(true)?;
        let end = self.last_end();

        Ok(UpdateQuery {
            target,
            filter,
            assignments,
            span: start..end,
        })
    }

    fn parse_delete(&mut self) -> Result<DeleteQuery, ParseError> {
        let start = self.expect(Token::Delete)?.span.start;
        let (target, _) = self.expect_ident("Typname")?;
        let clauses = self.parse_query_clauses()?;
        let end = self.last_end();

        Ok(DeleteQuery {
            target,
            filter: clauses.filter,
            order_by: clauses.order_by,
            offset: clauses.offset,
            limit: clauses.limit,
            span: start..end,
        })
    }

    fn parse_assignment_block(
        &mut self,
        allow_multi_ops: bool,
    ) -> Result<Vec<Assignment>, ParseError> {
        self.expect(Token::LBrace)?;
        let mut assignments = Vec::new();

        while let Some(tok) = self.peek_token() {
            if *tok == Token::RBrace {
                break;
            }
            let (field, field_span) = self.expect_ident("Feldname")?;
            let op = match self.advance() {
                Some(SpannedToken {
                    token: Token::Assign,
                    ..
                }) => AssignOp::Set,
                Some(SpannedToken {
                    token: Token::PlusAssign,
                    ..
                }) if allow_multi_ops => AssignOp::Add,
                Some(SpannedToken {
                    token: Token::MinusAssign,
                    ..
                }) if allow_multi_ops => AssignOp::Remove,
                Some(SpannedToken {
                    token: tok @ (Token::PlusAssign | Token::MinusAssign),
                    span,
                }) => {
                    return Err(ParseError::InvalidSyntax {
                        message: format!(
                            "Operator {tok:?} ist nur in UPDATE ... SET erlaubt, nicht in INSERT"
                        ),
                        span: span.clone(),
                    });
                }
                Some(tok) => {
                    return Err(ParseError::UnexpectedToken {
                        expected: if allow_multi_ops {
                            "':=', '+=' oder '-='".to_string()
                        } else {
                            "':='".to_string()
                        },
                        found: tok.token.clone(),
                        span: tok.span.clone(),
                    });
                }
                None => {
                    return Err(ParseError::UnexpectedEof {
                        expected: "Zuweisungsoperator".to_string(),
                    });
                }
            };

            let value = self.parse_expr(0)?;
            let end = self.last_end();
            assignments.push(Assignment {
                field,
                op,
                value,
                span: field_span.start..end,
            });

            if !self.eat(&Token::Comma) {
                break;
            }
        }

        self.expect(Token::RBrace)?;
        Ok(assignments)
    }

    fn parse_query_clauses(&mut self) -> Result<QueryClauses, ParseError> {
        let mut clauses = QueryClauses::default();

        if self.eat(&Token::Filter) {
            clauses.filter = Some(self.parse_expr(0)?);
        }

        if self.eat(&Token::Order) {
            self.expect(Token::By)?;
            loop {
                let expr = self.parse_expr(0)?;
                let direction = if self.eat(&Token::Desc) {
                    SortDirection::Desc
                } else {
                    self.eat(&Token::Asc);
                    SortDirection::Asc
                };
                clauses.order_by.push(OrderBy { expr, direction });
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }

        if self.eat(&Token::Offset) {
            clauses.offset = Some(self.expect_u64("OFFSET-Wert")?);
        }

        if self.eat(&Token::Limit) {
            clauses.limit = Some(self.expect_u64("LIMIT-Wert")?);
        }

        Ok(clauses)
    }

    // --- Pratt-Parser für Ausdrücke ---

    fn parse_expr(&mut self, min_bp: u8) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_prefix()?;

        loop {
            let Some((op, l_bp, r_bp)) = self.peek_infix_op() else {
                break;
            };
            if l_bp < min_bp {
                break;
            }

            // Operator-Token(s) konsumieren (`NOT IN` sind zwei Tokens)
            if op == BinaryOp::NotIn {
                self.advance();
                self.advance();
            } else {
                self.advance();
            }

            let rhs = self.parse_expr(r_bp)?;
            lhs = Expr::Binary {
                left: Box::new(lhs),
                op,
                right: Box::new(rhs),
            };
        }

        Ok(lhs)
    }

    fn parse_prefix(&mut self) -> Result<Expr, ParseError> {
        match self.peek_token() {
            Some(Token::Not) => {
                self.advance();
                let expr = self.parse_expr(30)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(expr),
                })
            }
            Some(Token::Exists) => {
                self.advance();
                let expr = self.parse_expr(35)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Exists,
                    expr: Box::new(expr),
                })
            }
            Some(Token::Minus) => {
                self.advance();
                let expr = self.parse_expr(70)?;
                Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(expr),
                })
            }
            Some(Token::String(_)) => {
                if let Some(SpannedToken {
                    token: Token::String(s),
                    ..
                }) = self.advance()
                {
                    Ok(Expr::Str(s.clone()))
                } else {
                    unreachable!()
                }
            }
            Some(Token::Int(_)) => {
                if let Some(SpannedToken {
                    token: Token::Int(n),
                    ..
                }) = self.advance()
                {
                    Ok(Expr::Int(*n))
                } else {
                    unreachable!()
                }
            }
            Some(Token::Float(_)) => {
                if let Some(SpannedToken {
                    token: Token::Float(f),
                    ..
                }) = self.advance()
                {
                    Ok(Expr::Float(*f))
                } else {
                    unreachable!()
                }
            }
            Some(Token::True) => {
                self.advance();
                Ok(Expr::Bool(true))
            }
            Some(Token::False) => {
                self.advance();
                Ok(Expr::Bool(false))
            }
            Some(Token::Dot) => self.parse_path(),
            Some(Token::LBrace) => self.parse_set_literal(),
            Some(Token::LParen) => {
                self.advance();
                let expr = if self.peek_token() == Some(&Token::Select) {
                    Expr::Subquery(Box::new(self.parse_select()?))
                } else {
                    self.parse_expr(0)?
                };
                self.expect(Token::RParen)?;
                Ok(expr)
            }
            Some(tok) => Err(ParseError::UnexpectedToken {
                expected: "Ausdruck".to_string(),
                found: tok.clone(),
                span: self.peek().unwrap().span.clone(),
            }),
            None => Err(ParseError::UnexpectedEof {
                expected: "Ausdruck".to_string(),
            }),
        }
    }

    fn parse_path(&mut self) -> Result<Expr, ParseError> {
        let mut segments = Vec::new();
        while self.eat(&Token::Dot) {
            let (seg, _) = self.expect_ident("Feldname im Pfad")?;
            segments.push(seg);
        }
        Ok(Expr::Path(segments))
    }

    fn parse_set_literal(&mut self) -> Result<Expr, ParseError> {
        self.expect(Token::LBrace)?;
        let mut items = Vec::new();
        while let Some(tok) = self.peek_token() {
            if *tok == Token::RBrace {
                break;
            }
            items.push(self.parse_expr(0)?);
            if !self.eat(&Token::Comma) {
                break;
            }
        }
        self.expect(Token::RBrace)?;
        Ok(Expr::Set(items))
    }

    fn peek_infix_op(&self) -> Option<(BinaryOp, u8, u8)> {
        match self.peek_token()? {
            Token::Or => Some((BinaryOp::Or, 10, 11)),
            Token::And => Some((BinaryOp::And, 20, 21)),
            Token::Eq => Some((BinaryOp::Eq, 40, 41)),
            Token::NotEq => Some((BinaryOp::NotEq, 40, 41)),
            Token::Lt => Some((BinaryOp::Lt, 40, 41)),
            Token::LtEq => Some((BinaryOp::LtEq, 40, 41)),
            Token::Gt => Some((BinaryOp::Gt, 40, 41)),
            Token::GtEq => Some((BinaryOp::GtEq, 40, 41)),
            Token::In => Some((BinaryOp::In, 40, 41)),
            Token::Not if self.peek_next_token() == Some(&Token::In) => {
                Some((BinaryOp::NotIn, 40, 41))
            }
            Token::Plus => Some((BinaryOp::Add, 50, 51)),
            Token::Minus => Some((BinaryOp::Sub, 50, 51)),
            Token::Star => Some((BinaryOp::Mul, 60, 61)),
            Token::Slash => Some((BinaryOp::Div, 60, 61)),
            _ => None,
        }
    }
}

#[derive(Default)]
struct QueryClauses {
    filter: Option<Expr>,
    order_by: Vec<OrderBy>,
    offset: Option<u64>,
    limit: Option<u64>,
}

fn unreserved_field_name(token: &Token) -> Option<&'static str> {
    match token {
        Token::Type => Some("type"),
        Token::Property => Some("property"),
        Token::Link => Some("link"),
        Token::Required => Some("required"),
        Token::Optional => Some("optional"),
        Token::Single => Some("single"),
        Token::Multi => Some("multi"),
        Token::Constraint => Some("constraint"),
        Token::Exclusive => Some("exclusive"),
        Token::Default => Some("default"),
        Token::Module => Some("module"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_select_with_nested_shapes_and_clauses() {
        let q = parse_query(
            r#"
            SELECT User {
                id,
                name,
                tags,
                friends: {
                    name,
                    best_friend: { name }
                } FILTER .age >= 18 ORDER BY .name ASC LIMIT 5
            }
            FILTER .name = 'Alice' AND 'rust' IN .tags
            ORDER BY .name DESC
            OFFSET 2
            LIMIT 10;
            "#,
        )
        .expect("SELECT sollte geparst werden");

        let Query::Select(sel) = q else {
            panic!("Erwartete SelectQuery");
        };

        assert_eq!(sel.target, "User");
        assert_eq!(sel.offset, Some(2));
        assert_eq!(sel.limit, Some(10));
        assert_eq!(sel.order_by.len(), 1);
        assert_eq!(sel.order_by[0].direction, SortDirection::Desc);

        let shape = sel.shape.unwrap();
        assert_eq!(shape.len(), 4);
        assert_eq!(shape[3].name, "friends");
        assert_eq!(shape[3].limit, Some(5));
        assert!(shape[3].filter.is_some());

        let nested = shape[3].shape.as_ref().unwrap();
        assert_eq!(nested.len(), 2);
        assert_eq!(nested[1].name, "best_friend");
        assert_eq!(nested[1].shape.as_ref().unwrap()[0].name, "name");
    }

    #[test]
    fn parse_insert_with_multi_set_and_link_subquery() {
        let q = parse_query(
            r#"
            INSERT User {
                name := 'Alice',
                tags := {'rust', 'postgres'},
                friends := (SELECT User FILTER .name = 'Bob')
            };
            "#,
        )
        .expect("INSERT sollte geparst werden");

        let Query::Insert(ins) = q else {
            panic!("Erwartete InsertQuery");
        };

        assert_eq!(ins.target, "User");
        assert_eq!(ins.assignments.len(), 3);
        assert_eq!(ins.assignments[0].op, AssignOp::Set);
        assert_eq!(
            ins.assignments[1].value,
            Expr::Set(vec![Expr::Str("rust".into()), Expr::Str("postgres".into())])
        );
        assert!(matches!(ins.assignments[2].value, Expr::Subquery(_)));
    }

    #[test]
    fn parse_update_with_multi_operators() {
        let q = parse_query(
            r#"
            UPDATE User
            FILTER .name = 'Alice'
            SET {
                tags += 'edgedb',
                tags -= 'legacy',
                friends += (SELECT User FILTER .name = 'Charlie')
            };
            "#,
        )
        .expect("UPDATE sollte geparst werden");

        let Query::Update(upd) = q else {
            panic!("Erwartete UpdateQuery");
        };

        assert_eq!(upd.target, "User");
        assert!(upd.filter.is_some());
        assert_eq!(upd.assignments[0].op, AssignOp::Add);
        assert_eq!(upd.assignments[1].op, AssignOp::Remove);
        assert_eq!(upd.assignments[2].op, AssignOp::Add);
    }

    #[test]
    fn parse_delete_with_filter() {
        let q = parse_query("DELETE User FILTER NOT EXISTS .friends AND .age < 18;")
            .expect("DELETE sollte geparst werden");

        let Query::Delete(del) = q else {
            panic!("Erwartete DeleteQuery");
        };
        assert_eq!(del.target, "User");
        assert_eq!(
            del.filter,
            Some(Expr::Binary {
                left: Box::new(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(Expr::Unary {
                        op: UnaryOp::Exists,
                        expr: Box::new(Expr::Path(vec!["friends".into()])),
                    }),
                }),
                op: BinaryOp::And,
                right: Box::new(Expr::Binary {
                    left: Box::new(Expr::Path(vec!["age".into()])),
                    op: BinaryOp::Lt,
                    right: Box::new(Expr::Int(18)),
                }),
            })
        );
    }

    #[test]
    fn pratt_precedence_and_not_in() {
        let q = parse_query(
            "SELECT User FILTER .a + 1 * 2 = 3 OR 'x' NOT IN .tags AND NOT .active = false;",
        )
        .unwrap();

        let Query::Select(sel) = q else {
            panic!("Erwartete SelectQuery");
        };

        // Erwartete Struktur: ((.a + (1 * 2)) = 3) OR (('x' NOT IN .tags) AND (NOT (.active = false)))
        assert_eq!(
            sel.filter,
            Some(Expr::Binary {
                left: Box::new(Expr::Binary {
                    left: Box::new(Expr::Binary {
                        left: Box::new(Expr::Path(vec!["a".into()])),
                        op: BinaryOp::Add,
                        right: Box::new(Expr::Binary {
                            left: Box::new(Expr::Int(1)),
                            op: BinaryOp::Mul,
                            right: Box::new(Expr::Int(2)),
                        }),
                    }),
                    op: BinaryOp::Eq,
                    right: Box::new(Expr::Int(3)),
                }),
                op: BinaryOp::Or,
                right: Box::new(Expr::Binary {
                    left: Box::new(Expr::Binary {
                        left: Box::new(Expr::Str("x".into())),
                        op: BinaryOp::NotIn,
                        right: Box::new(Expr::Path(vec!["tags".into()])),
                    }),
                    op: BinaryOp::And,
                    right: Box::new(Expr::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(Expr::Binary {
                            left: Box::new(Expr::Path(vec!["active".into()])),
                            op: BinaryOp::Eq,
                            right: Box::new(Expr::Bool(false)),
                        }),
                    }),
                }),
            })
        );
    }

    #[test]
    fn reject_plus_assign_in_insert() {
        let err = parse_query("INSERT User { tags += 'rust' };").unwrap_err();
        assert!(matches!(err, ParseError::InvalidSyntax { .. }));
    }
}
