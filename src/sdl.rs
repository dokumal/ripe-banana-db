use crate::lexer::{LexError, Span, SpannedToken, Token, tokenize};
use std::collections::HashSet;
use std::fmt;

/// Geparstes EdgeDB-Schema (SDL-AST).
#[derive(Debug, Clone, PartialEq)]
pub struct Schema {
    pub module: String,
    pub types: Vec<ObjectType>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObjectType {
    pub name: String,
    pub properties: Vec<Property>,
    pub links: Vec<Link>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cardinality {
    Single,
    Multi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarType {
    Str,
    Int64,
    Float64,
    Bool,
    Uuid,
}

impl ScalarType {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "str" => Some(Self::Str),
            "int64" => Some(Self::Int64),
            "float64" => Some(Self::Float64),
            "bool" => Some(Self::Bool),
            "uuid" => Some(Self::Uuid),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub name: String,
    pub scalar_type: ScalarType,
    pub required: bool,
    pub cardinality: Cardinality,
    pub exclusive: bool,
    pub default: Option<Literal>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub name: String,
    pub target: String,
    pub required: bool,
    pub cardinality: Cardinality,
    pub exclusive: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SdlError {
    Lex(LexError),
    UnexpectedToken {
        expected: String,
        found: Token,
        span: Span,
    },
    UnexpectedEof {
        expected: String,
    },
    Semantic {
        message: String,
        span: Span,
    },
}

impl From<LexError> for SdlError {
    fn from(err: LexError) -> Self {
        Self::Lex(err)
    }
}

impl fmt::Display for SdlError {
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
                write!(f, "Unerwartetes Dateiende: erwartet {expected}")
            }
            Self::Semantic { message, span } => {
                write!(
                    f,
                    "Schema-Fehler an {}..{}: {message}",
                    span.start, span.end
                )
            }
        }
    }
}

impl std::error::Error for SdlError {}

impl Schema {
    /// Prüft das Schema auf doppelte Typen/Felder, reservierte Namen (`id`) und gültige Link-Ziele.
    pub fn validate(&self) -> Result<(), SdlError> {
        let mut type_names = HashSet::new();
        for obj in &self.types {
            if !type_names.insert(obj.name.as_str()) {
                return Err(SdlError::Semantic {
                    message: format!("Typ '{}' ist doppelt definiert", obj.name),
                    span: obj.span.clone(),
                });
            }
        }

        for obj in &self.types {
            let mut member_names = HashSet::new();
            for prop in &obj.properties {
                if prop.name == "id" {
                    return Err(SdlError::Semantic {
                        message: format!(
                            "Typ '{}': Feldname 'id' ist reserviert und wird automatisch angelegt",
                            obj.name
                        ),
                        span: prop.span.clone(),
                    });
                }
                if !member_names.insert(prop.name.as_str()) {
                    return Err(SdlError::Semantic {
                        message: format!(
                            "Typ '{}': Feld '{}' ist doppelt definiert",
                            obj.name, prop.name
                        ),
                        span: prop.span.clone(),
                    });
                }
            }

            for link in &obj.links {
                if link.name == "id" {
                    return Err(SdlError::Semantic {
                        message: format!(
                            "Typ '{}': Feldname 'id' ist reserviert und wird automatisch angelegt",
                            obj.name
                        ),
                        span: link.span.clone(),
                    });
                }
                if !member_names.insert(link.name.as_str()) {
                    return Err(SdlError::Semantic {
                        message: format!(
                            "Typ '{}': Feld '{}' ist doppelt definiert",
                            obj.name, link.name
                        ),
                        span: link.span.clone(),
                    });
                }
                if !type_names.contains(link.target.as_str()) {
                    return Err(SdlError::Semantic {
                        message: format!(
                            "Typ '{}': Link '{}' verweist auf unbekannten Typ '{}'",
                            obj.name, link.name, link.target
                        ),
                        span: link.span.clone(),
                    });
                }
            }
        }

        Ok(())
    }

    pub fn get_type(&self, name: &str) -> Option<&ObjectType> {
        self.types.iter().find(|t| t.name == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExplicitKind {
    Property,
    Link,
}

/// Parst einen SDL-Text in ein `Schema` (inklusive Tokenisierung).
pub fn parse_sdl(input: &str) -> Result<Schema, SdlError> {
    let tokens = tokenize(input)?;
    let mut parser = SdlParser::new(&tokens);
    parser.parse_schema()
}

struct SdlParser<'a> {
    tokens: &'a [SpannedToken],
    pos: usize,
}

impl<'a> SdlParser<'a> {
    fn new(tokens: &'a [SpannedToken]) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&'a SpannedToken> {
        self.tokens.get(self.pos)
    }

    fn peek_token(&self) -> Option<&'a Token> {
        self.peek().map(|t| &t.token)
    }

    fn advance(&mut self) -> Option<&'a SpannedToken> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn expect(&mut self, expected: Token) -> Result<&'a SpannedToken, SdlError> {
        match self.advance() {
            Some(tok) if tok.token == expected => Ok(tok),
            Some(tok) => Err(SdlError::UnexpectedToken {
                expected: format!("{expected:?}"),
                found: tok.token.clone(),
                span: tok.span.clone(),
            }),
            None => Err(SdlError::UnexpectedEof {
                expected: format!("{expected:?}"),
            }),
        }
    }

    fn eat(&mut self, expected: &Token) -> bool {
        if self.peek_token() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_ident(&mut self, what: &str) -> Result<(String, Span), SdlError> {
        match self.advance() {
            Some(SpannedToken {
                token: Token::Ident(name),
                span,
            }) => Ok((name.clone(), span.clone())),
            // Einige unreservierte Keywords auch als Modul-/Feldnamen zulassen
            Some(SpannedToken { token, span }) if unreserved_ident(token).is_some() => {
                Ok((unreserved_ident(token).unwrap().to_string(), span.clone()))
            }
            Some(tok) => Err(SdlError::UnexpectedToken {
                expected: what.to_string(),
                found: tok.token.clone(),
                span: tok.span.clone(),
            }),
            None => Err(SdlError::UnexpectedEof {
                expected: what.to_string(),
            }),
        }
    }

    fn parse_schema(&mut self) -> Result<Schema, SdlError> {
        // Optionaler `module <name> { ... }` Wrapper
        let (module, in_module_block) = if self.eat(&Token::Module) {
            let (name, _) = self.expect_ident("Modulname")?;
            self.expect(Token::LBrace)?;
            (name, true)
        } else {
            ("default".to_string(), false)
        };

        let mut types = Vec::new();
        while let Some(tok) = self.peek_token() {
            if in_module_block && *tok == Token::RBrace {
                break;
            }
            types.push(self.parse_object_type()?);
            // Optionales Semikolon nach `type Foo { ... };`
            self.eat(&Token::Semicolon);
        }

        if in_module_block {
            self.expect(Token::RBrace)?;
            self.eat(&Token::Semicolon);
        }

        if let Some(extra) = self.peek() {
            return Err(SdlError::UnexpectedToken {
                expected: "Dateiende".to_string(),
                found: extra.token.clone(),
                span: extra.span.clone(),
            });
        }

        Ok(Schema { module, types })
    }

    fn parse_object_type(&mut self) -> Result<ObjectType, SdlError> {
        let start = self.expect(Token::Type)?.span.start;
        let (name, _) = self.expect_ident("Typname")?;
        self.expect(Token::LBrace)?;

        let mut properties = Vec::new();
        let mut links = Vec::new();

        while let Some(tok) = self.peek_token() {
            if *tok == Token::RBrace {
                break;
            }
            match self.parse_member()? {
                Member::Property(p) => properties.push(p),
                Member::Link(l) => links.push(l),
            }
        }

        let end = self.expect(Token::RBrace)?.span.end;
        Ok(ObjectType {
            name,
            properties,
            links,
            span: start..end,
        })
    }

    fn parse_member(&mut self) -> Result<Member, SdlError> {
        let start = self
            .peek()
            .ok_or_else(|| SdlError::UnexpectedEof {
                expected: "Felddefinition".to_string(),
            })?
            .span
            .start;

        let mut required: Option<bool> = None;
        let mut cardinality: Option<Cardinality> = None;
        let mut explicit_kind: Option<ExplicitKind> = None;

        // Modifier-Schleife: [required|optional] [single|multi] [property|link]
        loop {
            match self.peek_token() {
                Some(Token::Required) => {
                    let span = self.advance().unwrap().span.clone();
                    if required.is_some() {
                        return Err(SdlError::Semantic {
                            message: "Modifier 'required'/'optional' darf nur einmal angegeben werden".into(),
                            span,
                        });
                    }
                    required = Some(true);
                }
                Some(Token::Optional) => {
                    let span = self.advance().unwrap().span.clone();
                    if required.is_some() {
                        return Err(SdlError::Semantic {
                            message: "Modifier 'required'/'optional' darf nur einmal angegeben werden".into(),
                            span,
                        });
                    }
                    required = Some(false);
                }
                Some(Token::Single) => {
                    let span = self.advance().unwrap().span.clone();
                    if cardinality.is_some() {
                        return Err(SdlError::Semantic {
                            message: "Kardinalität 'single'/'multi' darf nur einmal angegeben werden".into(),
                            span,
                        });
                    }
                    cardinality = Some(Cardinality::Single);
                }
                Some(Token::Multi) => {
                    let span = self.advance().unwrap().span.clone();
                    if cardinality.is_some() {
                        return Err(SdlError::Semantic {
                            message: "Kardinalität 'single'/'multi' darf nur einmal angegeben werden".into(),
                            span,
                        });
                    }
                    cardinality = Some(Cardinality::Multi);
                }
                Some(Token::Property) => {
                    self.advance();
                    explicit_kind = Some(ExplicitKind::Property);
                    break;
                }
                Some(Token::Link) => {
                    self.advance();
                    explicit_kind = Some(ExplicitKind::Link);
                    break;
                }
                _ => break,
            }
        }

        let (name, _) = self.expect_ident("Feldname")?;

        // Trenner `:` (EdgeDB >= 3) oder `->` (klassisches SDL)
        match self.peek_token() {
            Some(Token::Colon) | Some(Token::Arrow) => {
                self.advance();
            }
            Some(tok) => {
                let span = self.peek().unwrap().span.clone();
                return Err(SdlError::UnexpectedToken {
                    expected: "':' oder '->'".to_string(),
                    found: tok.clone(),
                    span,
                });
            }
            None => {
                return Err(SdlError::UnexpectedEof {
                    expected: "':' oder '->'".to_string(),
                });
            }
        }

        let (target_name, target_span) = self.expect_ident("Datentyp oder Ziel-Typ")?;

        // Optionaler Block `{ constraint exclusive; default := ...; }`
        let mut exclusive = false;
        let mut default = None;

        let end = if self.eat(&Token::LBrace) {
            while let Some(tok) = self.peek_token() {
                if *tok == Token::RBrace {
                    break;
                }
                match tok {
                    Token::Constraint => {
                        self.advance();
                        self.expect(Token::Exclusive)?;
                        self.expect(Token::Semicolon)?;
                        exclusive = true;
                    }
                    Token::Default => {
                        self.advance();
                        self.expect(Token::Assign)?;
                        default = Some(self.parse_literal()?);
                        self.expect(Token::Semicolon)?;
                    }
                    other => {
                        let span = self.peek().unwrap().span.clone();
                        return Err(SdlError::UnexpectedToken {
                            expected: "'constraint' oder 'default'".to_string(),
                            found: other.clone(),
                            span,
                        });
                    }
                }
            }
            let rbrace_end = self.expect(Token::RBrace)?.span.end;
            if let Some(semi) = self.peek()
                && semi.token == Token::Semicolon
            {
                self.advance().unwrap().span.end
            } else {
                rbrace_end
            }
        } else {
            self.expect(Token::Semicolon)?.span.end
        };

        let required = required.unwrap_or(false);
        let cardinality = cardinality.unwrap_or(Cardinality::Single);
        let span = start..end;

        let scalar = ScalarType::from_name(&target_name);
        match (explicit_kind, scalar) {
            (Some(ExplicitKind::Property), Some(scalar_type)) | (None, Some(scalar_type)) => {
                Ok(Member::Property(Property {
                    name,
                    scalar_type,
                    required,
                    cardinality,
                    exclusive,
                    default,
                    span,
                }))
            }
            (Some(ExplicitKind::Property), None) => Err(SdlError::Semantic {
                message: format!(
                    "Property '{name}' benötigt einen Skalar-Typ (str, int64, float64, bool, uuid), nicht '{target_name}'"
                ),
                span: target_span,
            }),
            (Some(ExplicitKind::Link), Some(_)) => Err(SdlError::Semantic {
                message: format!(
                    "Link '{name}' darf nicht auf Skalar-Typ '{target_name}' zeigen"
                ),
                span: target_span,
            }),
            (Some(ExplicitKind::Link), None) | (None, None) => {
                if default.is_some() {
                    return Err(SdlError::Semantic {
                        message: format!("Link '{name}' unterstützt aktuell keinen default-Wert"),
                        span,
                    });
                }
                Ok(Member::Link(Link {
                    name,
                    target: target_name,
                    required,
                    cardinality,
                    exclusive,
                    span,
                }))
            }
        }
    }

    fn parse_literal(&mut self) -> Result<Literal, SdlError> {
        match self.advance() {
            Some(SpannedToken {
                token: Token::String(s),
                ..
            }) => Ok(Literal::Str(s.clone())),
            Some(SpannedToken {
                token: Token::Int(n),
                ..
            }) => Ok(Literal::Int(*n)),
            Some(SpannedToken {
                token: Token::Float(f),
                ..
            }) => Ok(Literal::Float(*f)),
            Some(SpannedToken {
                token: Token::True, ..
            }) => Ok(Literal::Bool(true)),
            Some(SpannedToken {
                token: Token::False,
                ..
            }) => Ok(Literal::Bool(false)),
            Some(SpannedToken {
                token: Token::Minus,
                ..
            }) => match self.advance() {
                Some(SpannedToken {
                    token: Token::Int(n),
                    ..
                }) => Ok(Literal::Int(-*n)),
                Some(SpannedToken {
                    token: Token::Float(f),
                    ..
                }) => Ok(Literal::Float(-*f)),
                Some(tok) => Err(SdlError::UnexpectedToken {
                    expected: "Zahl nach '-'".to_string(),
                    found: tok.token.clone(),
                    span: tok.span.clone(),
                }),
                None => Err(SdlError::UnexpectedEof {
                    expected: "Zahl nach '-'".to_string(),
                }),
            },
            Some(tok) => Err(SdlError::UnexpectedToken {
                expected: "Literal (String, Zahl oder Bool)".to_string(),
                found: tok.token.clone(),
                span: tok.span.clone(),
            }),
            None => Err(SdlError::UnexpectedEof {
                expected: "Literal".to_string(),
            }),
        }
    }
}

enum Member {
    Property(Property),
    Link(Link),
}

fn unreserved_ident(token: &Token) -> Option<&'static str> {
    match token {
        Token::Default => Some("default"),
        Token::Order => Some("order"),
        Token::Limit => Some("limit"),
        Token::Offset => Some("offset"),
        Token::Filter => Some("filter"),
        Token::Set => Some("set"),
        Token::Asc => Some("asc"),
        Token::Desc => Some("desc"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_full_module_with_multi_links_and_properties() {
        let input = r#"
            module default {
                type User {
                    required name: str;
                    required email: str {
                        constraint exclusive;
                    };
                    age: int64 {
                        default := 0;
                    };
                    multi tags: str;
                    best_friend: User;
                    multi friends: User;
                }

                type Post {
                    required property title -> str;
                    required link author -> User;
                    multi property keywords -> str;
                }
            }
        "#;

        let schema = parse_sdl(input).expect("SDL sollte fehlerfrei geparst werden");
        schema.validate().expect("Schema sollte valide sein");

        assert_eq!(schema.module, "default");
        assert_eq!(schema.types.len(), 2);

        let user = schema.get_type("User").unwrap();
        assert_eq!(user.properties.len(), 4);
        assert_eq!(user.links.len(), 2);

        assert_eq!(user.properties[0].name, "name");
        assert!(user.properties[0].required);
        assert_eq!(user.properties[0].cardinality, Cardinality::Single);
        assert_eq!(user.properties[0].scalar_type, ScalarType::Str);

        assert_eq!(user.properties[1].name, "email");
        assert!(user.properties[1].exclusive);

        assert_eq!(user.properties[2].name, "age");
        assert_eq!(user.properties[2].default, Some(Literal::Int(0)));

        assert_eq!(user.properties[3].name, "tags");
        assert_eq!(user.properties[3].cardinality, Cardinality::Multi);
        assert!(!user.properties[3].required);

        assert_eq!(user.links[0].name, "best_friend");
        assert_eq!(user.links[0].target, "User");
        assert_eq!(user.links[0].cardinality, Cardinality::Single);

        assert_eq!(user.links[1].name, "friends");
        assert_eq!(user.links[1].target, "User");
        assert_eq!(user.links[1].cardinality, Cardinality::Multi);

        let post = schema.get_type("Post").unwrap();
        assert_eq!(post.properties.len(), 2);
        assert_eq!(post.links.len(), 1);
        assert_eq!(post.links[0].target, "User");
        assert!(post.links[0].required);
    }

    #[test]
    fn parse_top_level_types_without_module_wrapper() {
        let input = r#"
            type Tag {
                required label: str { constraint exclusive; }
            }
        "#;

        let schema = parse_sdl(input).unwrap();
        schema.validate().unwrap();
        assert_eq!(schema.module, "default");
        assert_eq!(schema.types.len(), 1);
        assert_eq!(schema.types[0].name, "Tag");
    }

    #[test]
    fn reject_unknown_link_target() {
        let input = r#"
            type User {
                multi posts: Post;
            }
        "#;

        let schema = parse_sdl(input).unwrap();
        let err = schema.validate().unwrap_err();
        assert!(matches!(err, SdlError::Semantic { .. }));
        assert!(err.to_string().contains("unbekannten Typ 'Post'"));
    }

    #[test]
    fn reject_property_with_object_type() {
        let input = r#"
            type User {
                property friend: User;
            }
        "#;

        let err = parse_sdl(input).unwrap_err();
        assert!(matches!(err, SdlError::Semantic { .. }));
    }

    #[test]
    fn reject_reserved_id_field() {
        let input = r#"
            type User {
                required id: uuid;
            }
        "#;

        let schema = parse_sdl(input).unwrap();
        let err = schema.validate().unwrap_err();
        assert!(matches!(err, SdlError::Semantic { .. }));
        assert!(err.to_string().contains("reserviert"));
    }
}
