use crate::sdl::{Cardinality, Literal, ObjectType, Property, ScalarType, Schema, SdlError};
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum DdlError {
    InvalidSchema(SdlError),
    TypeMismatch {
        type_name: String,
        field_name: String,
        message: String,
    },
}

impl From<SdlError> for DdlError {
    fn from(err: SdlError) -> Self {
        Self::InvalidSchema(err)
    }
}

impl fmt::Display for DdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSchema(err) => write!(f, "{err}"),
            Self::TypeMismatch {
                type_name,
                field_name,
                message,
            } => write!(f, "DDL-Fehler in '{type_name}.{field_name}': {message}"),
        }
    }
}

impl std::error::Error for DdlError {}

/// Quotet einen PostgreSQL-Identifier sicher (z. B. `User` -> `"User"`).
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Tabellenname für einen ObjectType.
pub fn object_table_name(type_name: &str) -> String {
    type_name.to_string()
}

/// Spaltenname für einen `single link` in der Haupttabelle.
pub fn single_link_col_name(link_name: &str) -> String {
    format!("{link_name}_id")
}

/// Hilfstabellenname für eine `multi property` oder einen `multi link`.
pub fn multi_table_name(type_name: &str, field_name: &str) -> String {
    format!("{type_name}__{field_name}")
}

/// Übersetzt einen SDL-Skalartyp in den entsprechenden PostgreSQL-Datentyp.
pub fn scalar_to_pg(ty: ScalarType) -> &'static str {
    match ty {
        ScalarType::Str => "TEXT",
        ScalarType::Int64 => "BIGINT",
        ScalarType::Float64 => "DOUBLE PRECISION",
        ScalarType::Bool => "BOOLEAN",
        ScalarType::Uuid => "UUID",
    }
}

/// Erzeugt eine geordnete Liste von PostgreSQL-DDL-Statements für das gesamte Schema:
/// 1. Haupttabellen für alle ObjectTypes (inkl. `single property` und `single link`-Spalten)
/// 2. Foreign-Key-Constraints für alle `single link`-Spalten (erlaubt zyklische Referenzen)
/// 3. Hilfstabellen für alle `multi property` und `multi link` Felder (inkl. Indizes)
pub fn generate_ddl(schema: &Schema) -> Result<Vec<String>, DdlError> {
    schema.validate()?;

    let mut statements = Vec::new();

    // Phase 1: Haupttabellen
    for obj in &schema.types {
        statements.push(generate_object_table(obj)?);
    }

    // Phase 2: Foreign Keys für single links (idempotent & erlaubt zyklische Referenzen)
    for obj in &schema.types {
        for link in &obj.links {
            if link.cardinality == Cardinality::Single {
                let table = quote_ident(&object_table_name(&obj.name));
                let target_table = quote_ident(&object_table_name(&link.target));
                let col = quote_ident(&single_link_col_name(&link.name));
                let constraint_raw = format!("fk_{}__{}", obj.name, link.name);
                let constraint = quote_ident(&constraint_raw);
                let constraint_lit = constraint_raw.replace('\'', "''");

                statements.push(format!(
                    "DO $$\nBEGIN\n    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = '{constraint_lit}') THEN\n        ALTER TABLE {table}\n            ADD CONSTRAINT {constraint}\n            FOREIGN KEY ({col}) REFERENCES {target_table}(\"id\") ON DELETE RESTRICT;\n    END IF;\nEND $$;"
                ));
            }
        }
    }

    // Phase 3: Hilfstabellen für multi properties & multi links
    for obj in &schema.types {
        let src_table = quote_ident(&object_table_name(&obj.name));

        for prop in &obj.properties {
            if prop.cardinality == Cardinality::Multi {
                if prop.default.is_some() {
                    return Err(DdlError::TypeMismatch {
                        type_name: obj.name.clone(),
                        field_name: prop.name.clone(),
                        message: "default-Wert auf multi property wird im MVP nicht unterstützt"
                            .into(),
                    });
                }

                let aux_table = quote_ident(&multi_table_name(&obj.name, &prop.name));
                let pg_ty = scalar_to_pg(prop.scalar_type);

                let mut lines = vec![
                    format!(
                        "    \"source_id\" UUID NOT NULL REFERENCES {src_table}(\"id\") ON DELETE CASCADE"
                    ),
                    format!("    \"target\" {pg_ty} NOT NULL"),
                    "    PRIMARY KEY (\"source_id\", \"target\")".to_string(),
                ];

                if prop.exclusive {
                    lines.push("    UNIQUE (\"target\")".to_string());
                }

                statements.push(format!(
                    "CREATE TABLE IF NOT EXISTS {aux_table} (\n{}\n);",
                    lines.join(",\n")
                ));
            }
        }

        for link in &obj.links {
            if link.cardinality == Cardinality::Multi {
                let aux_name = multi_table_name(&obj.name, &link.name);
                let aux_table = quote_ident(&aux_name);
                let target_table = quote_ident(&object_table_name(&link.target));

                let mut lines = vec![
                    format!(
                        "    \"source_id\" UUID NOT NULL REFERENCES {src_table}(\"id\") ON DELETE CASCADE"
                    ),
                    format!(
                        "    \"target_id\" UUID NOT NULL REFERENCES {target_table}(\"id\") ON DELETE RESTRICT"
                    ),
                    "    PRIMARY KEY (\"source_id\", \"target_id\")".to_string(),
                ];

                if link.exclusive {
                    lines.push("    UNIQUE (\"target_id\")".to_string());
                }

                statements.push(format!(
                    "CREATE TABLE IF NOT EXISTS {aux_table} (\n{}\n);",
                    lines.join(",\n")
                ));

                let idx_name = quote_ident(&format!("idx_{aux_name}_target"));
                statements.push(format!(
                    "CREATE INDEX IF NOT EXISTS {idx_name} ON {aux_table} (\"target_id\");"
                ));
            }
        }
    }

    Ok(statements)
}

/// Erzeugt ein zusammenhängendes SQL-Skript für das Schema.
pub fn generate_ddl_script(schema: &Schema) -> Result<String, DdlError> {
    Ok(generate_ddl(schema)?.join("\n\n"))
}

fn generate_object_table(obj: &ObjectType) -> Result<String, DdlError> {
    let table = quote_ident(&object_table_name(&obj.name));
    let mut columns = vec!["    \"id\" UUID PRIMARY KEY DEFAULT gen_random_uuid()".to_string()];

    for prop in &obj.properties {
        if prop.cardinality == Cardinality::Single {
            columns.push(format_single_property_column(&obj.name, prop)?);
        }
    }

    for link in &obj.links {
        if link.cardinality == Cardinality::Single {
            let col = quote_ident(&single_link_col_name(&link.name));
            let mut def = format!("    {col} UUID");
            if link.required {
                def.push_str(" NOT NULL");
            }
            if link.exclusive {
                def.push_str(" UNIQUE");
            }
            columns.push(def);
        }
    }

    Ok(format!(
        "CREATE TABLE IF NOT EXISTS {table} (\n{}\n);",
        columns.join(",\n")
    ))
}

fn format_single_property_column(type_name: &str, prop: &Property) -> Result<String, DdlError> {
    let col = quote_ident(&prop.name);
    let pg_ty = scalar_to_pg(prop.scalar_type);
    let mut def = format!("    {col} {pg_ty}");

    if prop.required {
        def.push_str(" NOT NULL");
    }
    if prop.exclusive {
        def.push_str(" UNIQUE");
    }
    if let Some(lit) = &prop.default {
        let sql_lit = format_default_literal(type_name, prop, lit)?;
        def.push_str(&format!(" DEFAULT {sql_lit}"));
    }

    Ok(def)
}

fn format_default_literal(
    type_name: &str,
    prop: &Property,
    lit: &Literal,
) -> Result<String, DdlError> {
    match (prop.scalar_type, lit) {
        (ScalarType::Str, Literal::Str(s)) => Ok(format!("'{}'", s.replace('\'', "''"))),
        (ScalarType::Int64, Literal::Int(n)) => Ok(n.to_string()),
        (ScalarType::Float64, Literal::Float(f)) => Ok(f.to_string()),
        (ScalarType::Float64, Literal::Int(n)) => Ok(format!("{n}.0")),
        (ScalarType::Bool, Literal::Bool(b)) => Ok(if *b { "TRUE" } else { "FALSE" }.to_string()),
        (ScalarType::Uuid, Literal::Str(s)) => Ok(format!("'{}'::uuid", s.replace('\'', "''"))),
        _ => Err(DdlError::TypeMismatch {
            type_name: type_name.to_string(),
            field_name: prop.name.clone(),
            message: format!(
                "default-Wert {lit:?} passt nicht zum Typ {:?}",
                prop.scalar_type
            ),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sdl::parse_sdl;

    #[test]
    fn generate_postgres_ddl_for_cyclic_types_and_multi_fields() {
        let sdl = r#"
            module default {
                type User {
                    required name: str;
                    required email: str { constraint exclusive; };
                    age: int64 { default := 0; };
                    multi tags: str;
                    best_friend: User;
                    pinned_post: Post;
                    multi friends: User;
                }

                type Post {
                    required title: str;
                    required author: User;
                    multi labels: str { constraint exclusive; };
                }
            }
        "#;

        let schema = parse_sdl(sdl).unwrap();
        let stmts = generate_ddl(&schema).unwrap();

        // Phase 1: beide Haupttabellen
        assert!(stmts[0].contains("CREATE TABLE IF NOT EXISTS \"User\""));
        assert!(stmts[0].contains("\"id\" UUID PRIMARY KEY DEFAULT gen_random_uuid()"));
        assert!(stmts[0].contains("\"name\" TEXT NOT NULL"));
        assert!(stmts[0].contains("\"email\" TEXT NOT NULL UNIQUE"));
        assert!(stmts[0].contains("\"age\" BIGINT DEFAULT 0"));
        assert!(stmts[0].contains("\"best_friend_id\" UUID"));
        assert!(stmts[0].contains("\"pinned_post_id\" UUID"));
        // multi-Felder dürfen NICHT als Spalten in der Haupttabelle landen
        assert!(!stmts[0].contains("\"tags\""));
        assert!(!stmts[0].contains("\"friends\""));

        assert!(stmts[1].contains("CREATE TABLE IF NOT EXISTS \"Post\""));
        assert!(stmts[1].contains("\"author_id\" UUID NOT NULL"));

        let full = stmts.join("\n\n");

        // Phase 2: Foreign Keys für single links (inkl. zyklischer Referenz User <-> Post)
        assert!(full.contains("conname = 'fk_User__pinned_post'"));
        assert!(full.contains(
            "FOREIGN KEY (\"pinned_post_id\") REFERENCES \"Post\"(\"id\") ON DELETE RESTRICT;"
        ));
        assert!(full.contains("conname = 'fk_Post__author'"));
        assert!(full.contains(
            "FOREIGN KEY (\"author_id\") REFERENCES \"User\"(\"id\") ON DELETE RESTRICT;"
        ));

        // Phase 3: Hilfstabellen für multi property & multi link
        assert!(full.contains("CREATE TABLE IF NOT EXISTS \"User__tags\""));
        assert!(full.contains("PRIMARY KEY (\"source_id\", \"target\")"));
        assert!(full.contains("CREATE TABLE IF NOT EXISTS \"Post__labels\""));
        assert!(full.contains("UNIQUE (\"target\")"));
        assert!(full.contains("CREATE TABLE IF NOT EXISTS \"User__friends\""));
        assert!(full.contains("PRIMARY KEY (\"source_id\", \"target_id\")"));
        assert!(full.contains(
            "CREATE INDEX IF NOT EXISTS \"idx_User__friends_target\" ON \"User__friends\" (\"target_id\");"
        ));
    }

    #[test]
    fn reject_mismatched_default_literal_type() {
        let sdl = r#"
            type User {
                age: int64 { default := 'not_a_number'; };
            }
        "#;

        let schema = parse_sdl(sdl).unwrap();
        let err = generate_ddl(&schema).unwrap_err();
        assert!(matches!(err, DdlError::TypeMismatch { .. }));
    }

    #[test]
    fn escape_single_quotes_in_string_default() {
        let sdl = r#"
            type User {
                bio: str { default := 'O\'Reilly'; };
            }
        "#;

        let schema = parse_sdl(sdl).unwrap();
        let script = generate_ddl_script(&schema).unwrap();
        assert!(script.contains("\"bio\" TEXT DEFAULT 'O''Reilly'"));
    }
}
