use crate::ddl::{DdlError, generate_ddl, multi_table_name, object_table_name, quote_ident};
use crate::edgeql::{ParseError, parse_query};
use crate::ir::{IrError, lower_query};
use crate::sdl::{Cardinality, Schema, SdlError, parse_sdl};
use crate::sqlgen::{CompiledSql, SqlGenError, SqlParam, generate_sql};
use postgres::types::ToSql;
use postgres::{Client, NoTls};
use serde_json::Value;
use std::fmt;
use uuid::Uuid;

const META_TABLE_DDL: &str = r#"
DO $$
BEGIN
    IF to_regprocedure('gen_random_uuid()') IS NULL THEN
        CREATE EXTENSION IF NOT EXISTS pgcrypto;
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS "_edgedb_schema" (
    "id" INTEGER PRIMARY KEY CHECK ("id" = 1),
    "sdl" TEXT NOT NULL
);
"#;

#[derive(Debug)]
pub enum DbError {
    Postgres(postgres::Error),
    Sdl(SdlError),
    Ddl(DdlError),
    Parse(ParseError),
    Ir(IrError),
    SqlGen(SqlGenError),
    InvalidUuid { value: String, err: uuid::Error },
    NoSchemaLoaded,
}

impl From<postgres::Error> for DbError {
    fn from(err: postgres::Error) -> Self {
        Self::Postgres(err)
    }
}

impl From<SdlError> for DbError {
    fn from(err: SdlError) -> Self {
        Self::Sdl(err)
    }
}

impl From<DdlError> for DbError {
    fn from(err: DdlError) -> Self {
        Self::Ddl(err)
    }
}

impl From<ParseError> for DbError {
    fn from(err: ParseError) -> Self {
        Self::Parse(err)
    }
}

impl From<IrError> for DbError {
    fn from(err: IrError) -> Self {
        Self::Ir(err)
    }
}

impl From<SqlGenError> for DbError {
    fn from(err: SqlGenError) -> Self {
        Self::SqlGen(err)
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Postgres(e) => write!(f, "PostgreSQL-Fehler: {e}"),
            Self::Sdl(e) => write!(f, "{e}"),
            Self::Ddl(e) => write!(f, "{e}"),
            Self::Parse(e) => write!(f, "{e}"),
            Self::Ir(e) => write!(f, "{e}"),
            Self::SqlGen(e) => write!(f, "{e}"),
            Self::InvalidUuid { value, err } => {
                write!(f, "Ungültige UUID '{value}': {err}")
            }
            Self::NoSchemaLoaded => write!(
                f,
                "Kein Schema geladen. Bitte zuerst ein Schema anwenden (z. B. mit ':schema <datei>')."
            ),
        }
    }
}

impl std::error::Error for DbError {}

/// Synchrone PostgreSQL-Sitzung inklusive persistiertem Schema-Katalog.
pub struct EdgeDb {
    client: Client,
    schema: Option<Schema>,
}

impl EdgeDb {
    /// Verbindet sich mit PostgreSQL, initialisiert die Metatabelle und lädt ein ggf. gespeichertes Schema.
    pub fn connect(database_url: &str) -> Result<Self, DbError> {
        let mut client = Client::connect(database_url, NoTls)?;
        client.batch_execute(META_TABLE_DDL)?;

        let schema = match client.query_opt(
            "SELECT \"sdl\" FROM \"_edgedb_schema\" WHERE \"id\" = 1",
            &[],
        )? {
            Some(row) => {
                let sdl_src: String = row.get(0);
                let parsed = parse_sdl(&sdl_src)?;
                parsed.validate()?;
                Some(parsed)
            }
            None => None,
        };

        Ok(Self { client, schema })
    }

    pub fn schema(&self) -> Option<&Schema> {
        self.schema.as_ref()
    }

    /// Parst & validiert das SDL, legt alle Tabellen/Constraints in einer Transaktion an
    /// und persistiert das Schema in `"_edgedb_schema"`.
    pub fn apply_schema(&mut self, sdl_src: &str) -> Result<&Schema, DbError> {
        let schema = parse_sdl(sdl_src)?;
        let statements = generate_ddl(&schema)?;

        let mut tx = self.client.transaction()?;
        for stmt in &statements {
            tx.batch_execute(stmt)?;
        }
        tx.execute(
            "INSERT INTO \"_edgedb_schema\" (\"id\", \"sdl\") VALUES (1, $1) ON CONFLICT (\"id\") DO UPDATE SET \"sdl\" = EXCLUDED.\"sdl\"",
            &[&sdl_src],
        )?;
        tx.commit()?;

        self.schema = Some(schema);
        Ok(self.schema.as_ref().unwrap())
    }

    /// Löscht alle Tabellen des aktuellen Schemas (inkl. Hilfstabellen) und leert den Schema-Katalog.
    pub fn reset_schema(&mut self) -> Result<(), DbError> {
        let mut tx = self.client.transaction()?;

        if let Some(schema) = &self.schema {
            for obj in &schema.types {
                for prop in &obj.properties {
                    if prop.cardinality == Cardinality::Multi {
                        let tbl = quote_ident(&multi_table_name(&obj.name, &prop.name));
                        tx.batch_execute(&format!("DROP TABLE IF EXISTS {tbl} CASCADE;"))?;
                    }
                }
                for link in &obj.links {
                    if link.cardinality == Cardinality::Multi {
                        let tbl = quote_ident(&multi_table_name(&obj.name, &link.name));
                        tx.batch_execute(&format!("DROP TABLE IF EXISTS {tbl} CASCADE;"))?;
                    }
                }
            }
            for obj in &schema.types {
                let tbl = quote_ident(&object_table_name(&obj.name));
                tx.batch_execute(&format!("DROP TABLE IF EXISTS {tbl} CASCADE;"))?;
            }
        }

        tx.execute("DELETE FROM \"_edgedb_schema\" WHERE \"id\" = 1", &[])?;
        tx.commit()?;
        self.schema = None;
        Ok(())
    }

    /// Kompiliert eine EdgeQL-Query gegen das geladene Schema, ohne sie auszuführen.
    pub fn compile(&self, edgeql_src: &str) -> Result<CompiledSql, DbError> {
        let schema = self.schema.as_ref().ok_or(DbError::NoSchemaLoaded)?;
        let ast = parse_query(edgeql_src)?;
        let ir = lower_query(schema, &ast)?;
        let compiled = generate_sql(&ir)?;
        Ok(compiled)
    }

    /// Kompiliert und führt eine EdgeQL-Query gegen PostgreSQL aus und liefert JSON-Objekte zurück.
    pub fn query(&mut self, edgeql_src: &str) -> Result<Vec<Value>, DbError> {
        let compiled = self.compile(edgeql_src)?;
        let bound = bind_params(&compiled.params)?;
        let refs: Vec<&(dyn ToSql + Sync)> = bound.iter().map(|p| p.as_to_sql()).collect();

        let rows = self.client.query(&compiled.sql, &refs)?;
        let mut results = Vec::with_capacity(rows.len());
        for row in rows {
            results.push(row.get::<_, Value>(0));
        }
        Ok(results)
    }
}

enum BoundParam {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Uuid(Uuid),
}

impl BoundParam {
    fn as_to_sql(&self) -> &(dyn ToSql + Sync) {
        match self {
            Self::Str(v) => v,
            Self::Int(v) => v,
            Self::Float(v) => v,
            Self::Bool(v) => v,
            Self::Uuid(v) => v,
        }
    }
}

fn bind_params(params: &[SqlParam]) -> Result<Vec<BoundParam>, DbError> {
    let mut out = Vec::with_capacity(params.len());
    for p in params {
        match p {
            SqlParam::Str(s) => out.push(BoundParam::Str(s.clone())),
            SqlParam::Int(n) => out.push(BoundParam::Int(*n)),
            SqlParam::Float(f) => out.push(BoundParam::Float(*f)),
            SqlParam::Bool(b) => out.push(BoundParam::Bool(*b)),
            SqlParam::Uuid(s) => {
                let parsed = Uuid::parse_str(s).map_err(|err| DbError::InvalidUuid {
                    value: s.clone(),
                    err,
                })?;
                out.push(BoundParam::Uuid(parsed));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End-to-End-Integrationstest gegen eine echte PostgreSQL-Instanz.
    /// Ausführen mit: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn integration_full_crud_with_multi_links_and_properties() {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres:postgres@localhost:5432/postgres".to_string());

        let mut db = EdgeDb::connect(&url).expect("Verbindung zu Postgres fehlgeschlagen");
        db.reset_schema().unwrap();

        let sdl = r#"
            module default {
                type User {
                    required name: str;
                    age: int64 { default := 0; };
                    multi tags: str;
                    best_friend: User;
                    multi friends: User;
                }
            }
        "#;
        db.apply_schema(sdl).unwrap();
        // Idempotenz testen: erneutes Anwenden darf nicht fehlschlagen
        db.apply_schema(sdl).unwrap();

        db.query("INSERT User { name := 'Bob', age := 25, tags := {'sql'} };")
            .unwrap();
        db.query(
            r#"
            INSERT User {
                name := 'Alice',
                age := 30,
                tags := {'rust', 'postgres'},
                best_friend := (SELECT User FILTER .name = 'Bob'),
                friends := (SELECT User FILTER .name = 'Bob')
            };
            "#,
        )
        .unwrap();

        db.query(
            r#"
            UPDATE User
            FILTER .name = 'Alice'
            SET {
                tags += 'edgedb',
                tags -= 'postgres'
            };
            "#,
        )
        .unwrap();

        let rows = db
            .query(
                r#"
                SELECT User {
                    name,
                    tags,
                    best_friend: { name },
                    friends: { name } ORDER BY .name ASC
                }
                FILTER .name = 'Alice' AND 'edgedb' IN .tags;
                "#,
            )
            .unwrap();

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "Alice");
        assert_eq!(rows[0]["best_friend"]["name"], "Bob");
        assert_eq!(rows[0]["friends"][0]["name"], "Bob");

        let tags: Vec<&str> = rows[0]["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(tags.contains(&"rust"));
        assert!(tags.contains(&"edgedb"));
        assert!(!tags.contains(&"postgres"));

        // Alice löschen (Bob wird erst danach gelöscht, da Alice auf Bob verlinkt)
        let deleted = db.query("DELETE User FILTER .name = 'Alice';").unwrap();
        assert_eq!(deleted.len(), 1);

        let deleted_bob = db.query("DELETE User FILTER .name = 'Bob';").unwrap();
        assert_eq!(deleted_bob.len(), 1);

        db.reset_schema().unwrap();
    }
}
