use logos::{FilterResult, Lexer, Logos};
use std::fmt;
use std::ops::Range;

pub type Span = Range<usize>;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LexError {
    #[default]
    UnexpectedToken,
    InvalidInteger,
    InvalidFloat,
    UnterminatedString,
    InvalidEscapeSequence(String),
    UnterminatedBlockComment,
    InvalidQuotedIdent,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LexError::UnexpectedToken => write!(f, "unexpected token"),
            LexError::InvalidInteger => write!(f, "invalid integer literal"),
            LexError::InvalidFloat => write!(f, "invalid float literal"),
            LexError::UnterminatedString => write!(f, "unterminated string literal"),
            LexError::InvalidEscapeSequence(seq) => write!(f, "invalid escape sequence: {seq}"),
            LexError::UnterminatedBlockComment => write!(f, "unterminated block comment"),
            LexError::InvalidQuotedIdent => write!(f, "invalid or unterminated quoted identifier"),
        }
    }
}

impl std::error::Error for LexError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpannedLexError {
    pub error: LexError,
    pub span: Span,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for SpannedLexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "lex error at {}:{}: {}",
            self.line, self.column, self.error
        )
    }
}

impl std::error::Error for SpannedLexError {}

#[derive(Debug, Clone, PartialEq)]
pub struct SpannedToken {
    pub token: Token,
    pub span: Span,
}

#[derive(Logos, Debug, Clone, PartialEq)]
#[logos(error = LexError)]
#[logos(skip r"[ \t\r\n\f]+")]
#[logos(skip(r"//[^\r\n]*", allow_greedy = true))]
pub enum Token {
    // --- Block comments (supports nesting, skipped via FilterResult::Skip) ---
    #[token("/*", lex_block_comment)]
    BlockComment,

    // --- SDL keywords ---
    #[token("schema")]
    Schema,
    #[token("type")]
    Type,
    #[token("mixin")]
    Mixin,
    #[token("struct")]
    Struct,
    #[token("enum")]
    Enum,
    #[token("with")]
    With,
    #[token("via")]
    Via,
    #[token("policy")]
    Policy,

    // --- EdgeQL (Variant 2) query & mutation keywords ---
    #[token("from")]
    From,
    #[token("in")]
    In,
    #[token("where")]
    Where,
    #[token("order")]
    Order,
    #[token("by")]
    By,
    #[token("asc")]
    Asc,
    #[token("desc")]
    Desc,
    #[token("limit")]
    Limit,
    #[token("offset")]
    Offset,
    #[token("select")]
    Select,
    #[token("group")]
    Group,
    #[token("distinct")]
    Distinct,
    #[token("as")]
    As,
    #[token("let")]
    Let,
    #[token("recurse")]
    Recurse,
    #[token("insert")]
    Insert,
    #[token("update")]
    Update,
    #[token("upsert")]
    Upsert,
    #[token("delete")]
    Delete,
    #[token("set")]
    Set,
    #[token("returning")]
    Returning,
    #[token("on")]
    On,

    // --- Special value / scope keywords ---
    #[token("true", |_| true)]
    #[token("false", |_| false)]
    Bool(bool),
    #[token("null")]
    Null,
    #[token("self")]
    SelfKw,

    // --- Literals ---
    #[regex(r"[0-9][0-9_]*", lex_int)]
    Int(i64),

    #[regex(
        r"[0-9][0-9_]*(\.[0-9][0-9_]*([eE][+-]?[0-9][0-9_]*)?|[eE][+-]?[0-9][0-9_]*)",
        lex_float
    )]
    Float(f64),

    #[token("\"", lex_string)]
    String(String),

    // --- Parameters ($name) ---
    #[regex(r"\$[a-zA-Z_][a-zA-Z0-9_]*", |lex| lex.slice()[1..].to_owned())]
    Param(String),

    // --- Identifiers (plain or backtick-escaped) ---
    #[regex(r"[a-zA-Z_][a-zA-Z0-9_]*", |lex| lex.slice().to_owned())]
    Ident(String),

    #[token("`", lex_quoted_ident)]
    QuotedIdent(String),

    // --- Multi-character operators ---
    #[token("=>")]
    FatArrow,
    #[token("?.")]
    QuestionDot,
    #[token("??")]
    DoubleQuestion,
    #[token("==")]
    EqEq,
    #[token("!=")]
    BangEq,
    #[token("<=")]
    LtEq,
    #[token(">=")]
    GtEq,
    #[token("&&")]
    AndAnd,
    #[token("||")]
    OrOr,

    // --- Single-character operators & delimiters ---
    #[token("=")]
    Eq,
    #[token("<")]
    Lt,
    #[token(">")]
    Gt,
    #[token("!")]
    Bang,
    #[token("?")]
    Question,
    #[token("+")]
    Plus,
    #[token("-")]
    Minus,
    #[token("*")]
    Star,
    #[token("/")]
    Slash,
    #[token("%")]
    Percent,
    #[token(".")]
    Dot,
    #[token(",")]
    Comma,
    #[token(":")]
    Colon,
    #[token(";")]
    Semicolon,
    #[token("@")]
    At,
    #[token("(")]
    LParen,
    #[token(")")]
    RParen,
    #[token("{")]
    LBrace,
    #[token("}")]
    RBrace,
    #[token("[")]
    LBracket,
    #[token("]")]
    RBracket,
}

impl Token {
    /// Returns the identifier string for `Ident`, `QuotedIdent`, or contextual keywords
    /// that the parser may choose to accept as field/attribute names.
    pub fn as_ident_like(&self) -> Option<&str> {
        match self {
            Token::Ident(s) | Token::QuotedIdent(s) => Some(s.as_str()),
            Token::Schema => Some("schema"),
            Token::Type => Some("type"),
            Token::Mixin => Some("mixin"),
            Token::Struct => Some("struct"),
            Token::Enum => Some("enum"),
            Token::With => Some("with"),
            Token::Via => Some("via"),
            Token::Policy => Some("policy"),
            Token::From => Some("from"),
            Token::In => Some("in"),
            Token::Where => Some("where"),
            Token::Order => Some("order"),
            Token::By => Some("by"),
            Token::Asc => Some("asc"),
            Token::Desc => Some("desc"),
            Token::Limit => Some("limit"),
            Token::Offset => Some("offset"),
            Token::Select => Some("select"),
            Token::Group => Some("group"),
            Token::Distinct => Some("distinct"),
            Token::As => Some("as"),
            Token::Let => Some("let"),
            Token::Recurse => Some("recurse"),
            Token::Insert => Some("insert"),
            Token::Update => Some("update"),
            Token::Upsert => Some("upsert"),
            Token::Delete => Some("delete"),
            Token::Set => Some("set"),
            Token::Returning => Some("returning"),
            Token::On => Some("on"),
            _ => None,
        }
    }
}

fn lex_int(lex: &mut Lexer<Token>) -> Result<i64, LexError> {
    let raw = lex.slice();
    if raw.contains('_') {
        raw.replace('_', "")
            .parse::<i64>()
            .map_err(|_| LexError::InvalidInteger)
    } else {
        raw.parse::<i64>().map_err(|_| LexError::InvalidInteger)
    }
}

fn lex_float(lex: &mut Lexer<Token>) -> Result<f64, LexError> {
    let raw = lex.slice();
    if raw.contains('_') {
        raw.replace('_', "")
            .parse::<f64>()
            .map_err(|_| LexError::InvalidFloat)
    } else {
        raw.parse::<f64>().map_err(|_| LexError::InvalidFloat)
    }
}

fn lex_block_comment(lex: &mut Lexer<Token>) -> FilterResult<(), LexError> {
    let rem = lex.remainder().as_bytes();
    let mut depth = 1usize;
    let mut i = 0;

    while i + 1 < rem.len() {
        if rem[i] == b'/' && rem[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if rem[i] == b'*' && rem[i + 1] == b'/' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                lex.bump(i);
                return FilterResult::Skip;
            }
        } else {
            i += 1;
        }
    }

    lex.bump(rem.len());
    FilterResult::Error(LexError::UnterminatedBlockComment)
}

fn lex_string(lex: &mut Lexer<Token>) -> Result<String, LexError> {
    let rem = lex.remainder();
    let mut chars = rem.char_indices();
    let mut out = String::new();

    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => {
                lex.bump(idx + 1);
                return Ok(out);
            }
            '\\' => {
                let Some((esc_idx, esc)) = chars.next() else {
                    lex.bump(rem.len());
                    return Err(LexError::UnterminatedString);
                };
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '0' => out.push('\0'),
                    'u' => {
                        let Some((brace_idx, '{')) = chars.next() else {
                            lex.bump(esc_idx + esc.len_utf8());
                            return Err(LexError::InvalidEscapeSequence("\\u".to_owned()));
                        };
                        let mut hex = String::new();
                        let mut end_idx = brace_idx + 1;
                        let mut closed = false;
                        for (h_idx, h) in chars.by_ref() {
                            end_idx = h_idx + h.len_utf8();
                            if h == '}' {
                                closed = true;
                                break;
                            }
                            hex.push(h);
                            if hex.len() > 6 {
                                break;
                            }
                        }
                        if !closed || hex.is_empty() {
                            lex.bump(end_idx);
                            return Err(LexError::InvalidEscapeSequence(format!("\\u{{{hex}")));
                        }
                        let code = u32::from_str_radix(&hex, 16).map_err(|_| {
                            lex.bump(end_idx);
                            LexError::InvalidEscapeSequence(format!("\\u{{{hex}}}"))
                        })?;
                        let unicode_ch = char::from_u32(code).ok_or_else(|| {
                            lex.bump(end_idx);
                            LexError::InvalidEscapeSequence(format!("\\u{{{hex}}}"))
                        })?;
                        out.push(unicode_ch);
                    }
                    other => {
                        lex.bump(esc_idx + other.len_utf8());
                        return Err(LexError::InvalidEscapeSequence(format!("\\{other}")));
                    }
                }
            }
            other => out.push(other),
        }
    }

    lex.bump(rem.len());
    Err(LexError::UnterminatedString)
}

fn lex_quoted_ident(lex: &mut Lexer<Token>) -> Result<String, LexError> {
    let rem = lex.remainder();
    for (idx, ch) in rem.char_indices() {
        if ch == '`' {
            let ident = &rem[..idx];
            lex.bump(idx + 1);
            if ident.is_empty() {
                return Err(LexError::InvalidQuotedIdent);
            }
            return Ok(ident.to_owned());
        }
        if ch == '\n' || ch == '\r' {
            lex.bump(idx);
            return Err(LexError::InvalidQuotedIdent);
        }
    }

    lex.bump(rem.len());
    Err(LexError::InvalidQuotedIdent)
}

/// Computes 1-based `(line, column)` for a byte offset in `source`.
pub fn line_col(source: &str, byte_offset: usize) -> (usize, usize) {
    let offset = byte_offset.min(source.len());
    let prefix = &source[..offset];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = match prefix.rfind('\n') {
        Some(pos) => prefix[pos + 1..].chars().count() + 1,
        None => prefix.chars().count() + 1,
    };
    (line, col)
}

/// Tokenizes an SDL or EdgeQL source string into spanned tokens.
pub fn tokenize(source: &str) -> Result<Vec<SpannedToken>, SpannedLexError> {
    let mut tokens = Vec::new();
    for (result, span) in Token::lexer(source).spanned() {
        match result {
            Ok(token) => tokens.push(SpannedToken { token, span }),
            Err(error) => {
                let (line, column) = line_col(source, span.start);
                return Err(SpannedLexError {
                    error,
                    span,
                    line,
                    column,
                });
            }
        }
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex_tokens(input: &str) -> Vec<Token> {
        tokenize(input)
            .expect("lexing failed")
            .into_iter()
            .map(|t| t.token)
            .collect()
    }

    #[test]
    fn lexes_modern_sdl() {
        let sdl = r#"
            // Compile-time mixin
            mixin Timestamps {
                created_at: timestamptz = now()
            }

            enum Role {
                User,
                Admin,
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
                posts: [Post] via Post.author
                is_adult => self.age >= 18
                @check(self.age >= 0)
            }
        "#;

        let tokens = lex_tokens(sdl);
        assert_eq!(tokens[0], Token::Mixin);
        assert_eq!(tokens[1], Token::Ident("Timestamps".into()));
        assert!(tokens.contains(&Token::Enum));
        assert!(tokens.contains(&Token::Struct));
        assert!(tokens.contains(&Token::Type));
        assert!(tokens.contains(&Token::With));
        assert!(tokens.contains(&Token::Via));
        assert!(tokens.contains(&Token::At));
        assert!(tokens.contains(&Token::Question));
        assert!(tokens.contains(&Token::FatArrow));
        assert!(tokens.contains(&Token::SelfKw));
    }

    #[test]
    fn lexes_edgeql_variant_2_deep_graph() {
        let query = r#"
            from u in User
            where u.id == $me && "rust" in u.tags
            order by u.created_at desc
            limit 20
            select {
                id,
                name,
                friend_name: u.best_friend?.name ?? "none",
                top_posts: from p in u.posts
                    where p.published && !p.archived
                    order by p.views desc
                    limit 3
                    select {
                        title,
                        views,
                        friend_comments: from c in p.comments
                            where c.author in u.friends
                            limit 5
                            select {
                                body,
                                author: { id, name }
                            }
                    },
                draft_count: (from p in u.posts where !p.published).count()
            }
        "#;

        let tokens = lex_tokens(query);
        assert_eq!(
            &tokens[..10],
            &[
                Token::From,
                Token::Ident("u".into()),
                Token::In,
                Token::Ident("User".into()),
                Token::Where,
                Token::Ident("u".into()),
                Token::Dot,
                Token::Ident("id".into()),
                Token::EqEq,
                Token::Param("me".into()),
            ]
        );
        assert!(tokens.contains(&Token::AndAnd));
        assert!(tokens.contains(&Token::QuestionDot));
        assert!(tokens.contains(&Token::DoubleQuestion));
        assert!(tokens.contains(&Token::Bang));
        assert!(tokens.contains(&Token::Order));
        assert!(tokens.contains(&Token::By));
        assert!(tokens.contains(&Token::Desc));
        assert!(tokens.contains(&Token::Limit));
        assert!(tokens.contains(&Token::Select));
    }

    #[test]
    fn lexes_numbers_strings_and_escapes() {
        let input = r#"42 1_000_000 3.14 2_0.5e-2 1e10 "hello\n\"world\"\u{2764}" true false null"#;
        let tokens = lex_tokens(input);
        assert_eq!(
            tokens,
            vec![
                Token::Int(42),
                Token::Int(1_000_000),
                Token::Float(3.14),
                Token::Float(20.5e-2),
                Token::Float(1e10),
                Token::String("hello\n\"world\"\u{2764}".into()),
                Token::Bool(true),
                Token::Bool(false),
                Token::Null,
            ]
        );
    }

    #[test]
    fn lexes_method_call_on_int_without_consuming_dot() {
        let tokens = lex_tokens("42.to_str()");
        assert_eq!(
            tokens,
            vec![
                Token::Int(42),
                Token::Dot,
                Token::Ident("to_str".into()),
                Token::LParen,
                Token::RParen,
            ]
        );
    }

    #[test]
    fn lexes_nested_block_comments_and_quoted_idents() {
        let input = "/* outer /* nested */ still comment */ `order` / 2";
        let tokens = lex_tokens(input);
        assert_eq!(
            tokens,
            vec![
                Token::QuotedIdent("order".into()),
                Token::Slash,
                Token::Int(2),
            ]
        );
    }

    #[test]
    fn lexes_mutations_grouping_and_policies() {
        let input = r#"
            policy read(p, ctx) => p.published || p.author.id == ctx.user_id

            update u in User
            where u.id == $user_id
            set { age: u.age + 1 }
            returning { id, age }

            from p in Post
            group by p.author.name
            select { author: p.key }
        "#;

        let tokens = lex_tokens(input);
        assert!(tokens.contains(&Token::Policy));
        assert!(tokens.contains(&Token::OrOr));
        assert!(tokens.contains(&Token::Update));
        assert!(tokens.contains(&Token::Set));
        assert!(tokens.contains(&Token::Returning));
        assert!(tokens.contains(&Token::Group));
        assert!(tokens.contains(&Token::By));
    }

    #[test]
    fn reports_lex_errors_with_line_and_column() {
        let err = tokenize("from u in User\nwhere u.name == \"unterminated").unwrap_err();
        assert_eq!(err.error, LexError::UnterminatedString);
        assert_eq!(err.line, 2);
        assert_eq!(err.column, 17);

        let err = tokenize("/* unterminated /* nested */").unwrap_err();
        assert_eq!(err.error, LexError::UnterminatedBlockComment);

        let err = tokenize(r#""bad \q escape""#).unwrap_err();
        assert_eq!(err.error, LexError::InvalidEscapeSequence("\\q".into()));

        let err = tokenize("``").unwrap_err();
        assert_eq!(err.error, LexError::InvalidQuotedIdent);
    }
}
