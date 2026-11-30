use logos::Logos;
use std::fmt;
use std::ops::Range;

/// Byte-Bereich (Start..Ende) eines Tokens im Eingabetext.
pub type Span = Range<usize>;

#[derive(Debug, Clone, PartialEq)]
pub struct SpannedToken {
    pub token: Token,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LexError {
    pub span: Span,
    pub slice: String,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Ungültiges Token '{}' an Position {}..{}",
            self.slice, self.span.start, self.span.end
        )
    }
}

impl std::error::Error for LexError {}

/// Gemeinsame Tokens für SDL (Schema) und EdgeQL (Queries).
#[derive(Logos, Debug, Clone, PartialEq)]
#[logos(skip r"[ \t\r\n\f]+")]
#[logos(skip(r"#[^\n]*", allow_greedy = true))]
pub enum Token {
    // --- EdgeQL Query-Keywords ---
    #[regex("(?i)select")]
    Select,
    #[regex("(?i)insert")]
    Insert,
    #[regex("(?i)update")]
    Update,
    #[regex("(?i)delete")]
    Delete,
    #[regex("(?i)filter")]
    Filter,
    #[regex("(?i)set")]
    Set,
    #[regex("(?i)order")]
    Order,
    #[regex("(?i)by")]
    By,
    #[regex("(?i)asc")]
    Asc,
    #[regex("(?i)desc")]
    Desc,
    #[regex("(?i)limit")]
    Limit,
    #[regex("(?i)offset")]
    Offset,

    // --- SDL Schema-Keywords ---
    #[regex("(?i)module")]
    Module,
    #[regex("(?i)type")]
    Type,
    #[regex("(?i)property")]
    Property,
    #[regex("(?i)link")]
    Link,
    #[regex("(?i)required")]
    Required,
    #[regex("(?i)optional")]
    Optional,
    #[regex("(?i)single")]
    Single,
    #[regex("(?i)multi")]
    Multi,
    #[regex("(?i)constraint")]
    Constraint,
    #[regex("(?i)exclusive")]
    Exclusive,
    #[regex("(?i)default")]
    Default,

    // --- Logik & Literale ---
    #[regex("(?i)and")]
    And,
    #[regex("(?i)or")]
    Or,
    #[regex("(?i)not")]
    Not,
    #[regex("(?i)in")]
    In,
    #[regex("(?i)exists")]
    Exists,
    #[regex("(?i)true")]
    True,
    #[regex("(?i)false")]
    False,

    // --- Klammern & Satzzeichen ---
    #[token("{")]
    LBrace,
    #[token("}")]
    RBrace,
    #[token("(")]
    LParen,
    #[token(")")]
    RParen,
    #[token("[")]
    LBracket,
    #[token("]")]
    RBracket,
    #[token(",")]
    Comma,
    #[token(";")]
    Semicolon,
    #[token(":")]
    Colon,
    #[token(".")]
    Dot,

    // --- Operatoren (mehrzeichen vor einzeichen) ---
    #[token(":=")]
    Assign,
    #[token("+=")]
    PlusAssign,
    #[token("-=")]
    MinusAssign,
    #[token("!=")]
    NotEq,
    #[token("<=")]
    LtEq,
    #[token(">=")]
    GtEq,
    #[token("->")]
    Arrow,
    #[token("=")]
    Eq,
    #[token("<")]
    Lt,
    #[token(">")]
    Gt,
    #[token("+")]
    Plus,
    #[token("-")]
    Minus,
    #[token("*")]
    Star,
    #[token("/")]
    Slash,

    // --- Werte & Bezeichner ---
    #[regex(r"[0-9]+\.[0-9]+", |lex| lex.slice().parse::<f64>().ok())]
    Float(f64),

    #[regex(r"[0-9]+", |lex| lex.slice().parse::<i64>().ok())]
    Int(i64),

    #[regex(r"'([^'\\]|\\.)*'", parse_string)]
    #[regex(r#""([^"\\]|\\.)*""#, parse_string)]
    String(String),

    #[regex(r"`[^`]+`", parse_quoted_ident)]
    #[regex(r"[a-zA-Z_][a-zA-Z0-9_]*", |lex| lex.slice().to_string())]
    Ident(String),
}

fn parse_string(lex: &mut logos::Lexer<Token>) -> Option<String> {
    let slice = lex.slice();
    // Äußere Quotes ('...' oder "...") entfernen
    let inner = &slice[1..slice.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();

    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                '"' => out.push('"'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else {
            out.push(c);
        }
    }

    Some(out)
}

fn parse_quoted_ident(lex: &mut logos::Lexer<Token>) -> String {
    let slice = lex.slice();
    slice[1..slice.len() - 1].to_string()
}

/// Zerlegt SDL- oder EdgeQL-Quelltext in eine Liste von Tokens inklusive Byte-Spans.
pub fn tokenize(input: &str) -> Result<Vec<SpannedToken>, LexError> {
    let mut lexer = Token::lexer(input);
    let mut tokens = Vec::new();

    while let Some(res) = lexer.next() {
        let span = lexer.span();
        match res {
            Ok(token) => tokens.push(SpannedToken { token, span }),
            Err(()) => {
                return Err(LexError {
                    slice: lexer.slice().to_string(),
                    span,
                });
            }
        }
    }

    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(input: &str) -> Vec<Token> {
        tokenize(input)
            .expect("Tokenisierung sollte erfolgreich sein")
            .into_iter()
            .map(|t| t.token)
            .collect()
    }

    #[test]
    fn lex_sdl_schema() {
        let sdl = r#"
            # Benutzer-Typ
            type User {
                required name: str {
                    constraint exclusive;
                };
                multi tags: str;
                multi friends: User;
            }
        "#;

        assert_eq!(
            kinds(sdl),
            vec![
                Token::Type,
                Token::Ident("User".into()),
                Token::LBrace,
                Token::Required,
                Token::Ident("name".into()),
                Token::Colon,
                Token::Ident("str".into()),
                Token::LBrace,
                Token::Constraint,
                Token::Exclusive,
                Token::Semicolon,
                Token::RBrace,
                Token::Semicolon,
                Token::Multi,
                Token::Ident("tags".into()),
                Token::Colon,
                Token::Ident("str".into()),
                Token::Semicolon,
                Token::Multi,
                Token::Ident("friends".into()),
                Token::Colon,
                Token::Ident("User".into()),
                Token::Semicolon,
                Token::RBrace,
            ]
        );
    }

    #[test]
    fn lex_edgeql_select_with_shapes() {
        let query = r#"
            SELECT User {
                name,
                friends: { name }
            }
            FILTER .name = 'Alice' AND .age >= 18
            LIMIT 10;
        "#;

        assert_eq!(
            kinds(query),
            vec![
                Token::Select,
                Token::Ident("User".into()),
                Token::LBrace,
                Token::Ident("name".into()),
                Token::Comma,
                Token::Ident("friends".into()),
                Token::Colon,
                Token::LBrace,
                Token::Ident("name".into()),
                Token::RBrace,
                Token::RBrace,
                Token::Filter,
                Token::Dot,
                Token::Ident("name".into()),
                Token::Eq,
                Token::String("Alice".into()),
                Token::And,
                Token::Dot,
                Token::Ident("age".into()),
                Token::GtEq,
                Token::Int(18),
                Token::Limit,
                Token::Int(10),
                Token::Semicolon,
            ]
        );
    }

    #[test]
    fn lex_update_operators_and_strings() {
        let query = r#"UPDATE User SET { tags += 'rust\'s', score := 3.14 };"#;

        assert_eq!(
            kinds(query),
            vec![
                Token::Update,
                Token::Ident("User".into()),
                Token::Set,
                Token::LBrace,
                Token::Ident("tags".into()),
                Token::PlusAssign,
                Token::String("rust's".into()),
                Token::Comma,
                Token::Ident("score".into()),
                Token::Assign,
                Token::Float(3.14),
                Token::RBrace,
                Token::Semicolon,
            ]
        );
    }

    #[test]
    fn lex_identifiers_and_quoted_keywords() {
        assert_eq!(
            kinds("selected type_name `type` SELECT"),
            vec![
                Token::Ident("selected".into()),
                Token::Ident("type_name".into()),
                Token::Ident("type".into()),
                Token::Select,
            ]
        );
    }

    #[test]
    fn lex_invalid_token_returns_error() {
        let err = tokenize("SELECT @").unwrap_err();
        assert_eq!(err.slice, "@");
        assert_eq!(err.span, 7..8);
    }
}
