use crate::ast::{BinaryOp, Expr, Literal, SortDir, Spanned, UnaryOp};
use crate::schema::{
    Catalog, ColumnField, EntityType, IndexMethod, OnDelete, ScalarType, ValueType,
};
use std::collections::HashSet;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdlError {
    pub message: String,
}

impl DdlError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for DdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ddl error: {}", self.message)
    }
}

impl std::error::Error for DdlError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UuidV7Mode {
    /// Uses PostgreSQL 18's native `uuidv7()` function.
    Native,
    /// Falls back to built-in `gen_random_uuid()` (PostgreSQL 13–17).
    GenRandomUuid,
}

#[derive(Debug, Clone)]
pub struct DdlOptions {
    pub if_not_exists: bool,
    pub auto_index_foreign_keys: bool,
    pub uuid_v7_mode: UuidV7Mode,
}

impl Default for DdlOptions {
    fn default() -> Self {
        Self {
            if_not_exists: true,
            auto_index_foreign_keys: true,
            uuid_v7_mode: UuidV7Mode::Native,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdlPlan {
    pub statements: Vec<String>,
}

impl DdlPlan {
    pub fn to_sql(&self) -> String {
        self.statements.join("\n\n")
    }
}

pub fn generate_ddl(catalog: &Catalog) -> Result<DdlPlan, DdlError> {
    generate_ddl_with_options(catalog, &DdlOptions::default())
}

pub fn generate_ddl_with_options(
    catalog: &Catalog,
    options: &DdlOptions,
) -> Result<DdlPlan, DdlError> {
    let mut statements = Vec::new();
    let ine = if options.if_not_exists {
        "IF NOT EXISTS "
    } else {
        ""
    };

    // Phase 1: Schema creation (for non-public schemas)
    if catalog.schema_name != "public" {
        statements.push(format!(
            "CREATE SCHEMA {ine}{};",
            quote_ident(&catalog.schema_name)
        ));
    }

    // Phase 2: Entity tables (columns, PK, NOT NULL, UNIQUE, DEFAULT, CHECKs — no FKs yet)
    for entity in catalog.ordered_types() {
        statements.push(build_entity_table(entity, catalog, options)?);
    }

    // Phase 3: Foreign keys for single links (separate phase allows cyclic/mutual links)
    for entity in catalog.ordered_types() {
        let table_q = qualify_table(&catalog.schema_name, &entity.table_name);
        for link in entity.single_links() {
            let target = catalog.get_type(&link.target_type).ok_or_else(|| {
                DdlError::new(format!("missing target entity `{}`", link.target_type))
            })?;
            let target_q = qualify_table(&catalog.schema_name, &target.table_name);
            let fk_name = format!("fk_{}_{}", entity.table_name, link.column_name);
            let on_delete = match link.on_delete {
                OnDelete::Restrict => "RESTRICT",
                OnDelete::Cascade => "CASCADE",
                OnDelete::SetNull => "SET NULL",
            };
            statements.push(format!(
                "ALTER TABLE {table_q} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {target_q} ({}) ON DELETE {on_delete};",
                quote_ident(&fk_name),
                quote_ident(&link.column_name),
                quote_ident(&target.pk_column().column_name),
            ));
        }
    }

    // Phase 4: Join tables for multi-links (n:m) + reverse lookup index
    for entity in catalog.ordered_types() {
        let src_pk_pg = entity.pk_column().ty.pg_type();
        let src_table_q = qualify_table(&catalog.schema_name, &entity.table_name);
        let src_pk_col = quote_ident(&entity.pk_column().column_name);

        for link in entity.multi_links() {
            let target = catalog.get_type(&link.target_type).ok_or_else(|| {
                DdlError::new(format!("missing target entity `{}`", link.target_type))
            })?;
            let dst_pk_pg = target.pk_column().ty.pg_type();
            let dst_table_q = qualify_table(&catalog.schema_name, &target.table_name);
            let dst_pk_col = quote_ident(&target.pk_column().column_name);

            let join_q = qualify_table(&catalog.schema_name, &link.join_table);
            let src_col = quote_ident(&link.source_column);
            let dst_col = quote_ident(&link.target_column);

            statements.push(format!(
                "CREATE TABLE {ine}{join_q} (\n    {src_col} {src_pk_pg} NOT NULL REFERENCES {src_table_q} ({src_pk_col}) ON DELETE CASCADE,\n    {dst_col} {dst_pk_pg} NOT NULL REFERENCES {dst_table_q} ({dst_pk_col}) ON DELETE CASCADE,\n    PRIMARY KEY ({src_col}, {dst_col})\n);"
            ));

            let rev_idx = format!("idx_{}_{}", link.join_table, link.target_column);
            statements.push(format!(
                "CREATE INDEX {ine}{} ON {join_q} ({dst_col});",
                quote_ident(&rev_idx)
            ));
        }
    }

    // Phase 5: Indexes (inline column/link indexes, auto-FK indexes, and type-level indexes)
    for entity in catalog.ordered_types() {
        let table_q = qualify_table(&catalog.schema_name, &entity.table_name);
        let mut covered_single_cols: HashSet<String> = HashSet::new();

        // Inline column indexes
        for col in entity.columns() {
            if col.is_id || col.unique {
                covered_single_cols.insert(col.column_name.clone());
            }
            if let Some(method) = col.index {
                let idx_name = format!("idx_{}_{}", entity.table_name, col.column_name);
                statements.push(format!(
                    "CREATE INDEX {ine}{} ON {table_q} USING {} ({});",
                    quote_ident(&idx_name),
                    method.pg_name(),
                    quote_ident(&col.column_name),
                ));
                covered_single_cols.insert(col.column_name.clone());
            }
        }

        // Type-level @index and @unique directives (composite and/or partial)
        for idx in &entity.indexes {
            if idx.where_clause.is_none() && idx.columns.len() == 1 {
                covered_single_cols.insert(idx.columns[0].column_name.clone());
            }
            let unique_kw = if idx.unique { "UNIQUE " } else { "" };
            let cols_sql = idx
                .columns
                .iter()
                .map(|c| {
                    if c.direction == SortDir::Desc {
                        format!("{} DESC", quote_ident(&c.column_name))
                    } else {
                        quote_ident(&c.column_name)
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");

            let using_sql = if idx.method == IndexMethod::BTree {
                String::new()
            } else {
                format!(" USING {}", idx.method.pg_name())
            };

            let where_sql = match &idx.where_clause {
                Some(w) => format!(
                    " WHERE {}",
                    render_ddl_expr(w, entity, catalog, options, None)?
                ),
                None => String::new(),
            };

            statements.push(format!(
                "CREATE {unique_kw}INDEX {ine}{} ON {table_q}{using_sql} ({cols_sql}){where_sql};",
                quote_ident(&idx.name)
            ));
        }

        // Single-link indexes (explicit `@index` or auto-FK index when not already covered)
        for link in entity.single_links() {
            if link.unique {
                covered_single_cols.insert(link.column_name.clone());
            }
            let method = match link.index {
                Some(m) => Some(m),
                None if options.auto_index_foreign_keys
                    && !covered_single_cols.contains(&link.column_name) =>
                {
                    Some(IndexMethod::BTree)
                }
                None => None,
            };
            if let Some(method) = method {
                let idx_name = format!("idx_{}_{}", entity.table_name, link.column_name);
                let using_sql = if method == IndexMethod::BTree {
                    String::new()
                } else {
                    format!(" USING {}", method.pg_name())
                };
                statements.push(format!(
                    "CREATE INDEX {ine}{} ON {table_q}{using_sql} ({});",
                    quote_ident(&idx_name),
                    quote_ident(&link.column_name),
                ));
            }
        }
    }

    Ok(DdlPlan { statements })
}

fn build_entity_table(
    entity: &EntityType,
    catalog: &Catalog,
    options: &DdlOptions,
) -> Result<String, DdlError> {
    let ine = if options.if_not_exists {
        "IF NOT EXISTS "
    } else {
        ""
    };
    let table_q = qualify_table(&catalog.schema_name, &entity.table_name);
    let mut lines: Vec<String> = Vec::new();

    // Regular columns
    for col in entity.columns() {
        lines.push(build_column_def(col, entity, catalog, options)?);
    }

    // Single-link FK columns (FK constraint added in Phase 3)
    for link in entity.single_links() {
        let target = catalog.get_type(&link.target_type).ok_or_else(|| {
            DdlError::new(format!("missing target entity `{}`", link.target_type))
        })?;
        let fk_pg_type = target.pk_column().ty.pg_type();
        let mut def = format!("    {} {fk_pg_type}", quote_ident(&link.column_name));
        if !link.nullable {
            def.push_str(" NOT NULL");
        }
        if link.unique {
            def.push_str(" UNIQUE");
        }
        lines.push(def);
    }

    // Table-level @check constraints
    for chk in &entity.checks {
        let expr_sql = render_ddl_expr(&chk.expr, entity, catalog, options, None)?;
        lines.push(format!(
            "    CONSTRAINT {} CHECK ({expr_sql})",
            quote_ident(&chk.name)
        ));
    }

    Ok(format!(
        "CREATE TABLE {ine}{table_q} (\n{}\n);",
        lines.join(",\n")
    ))
}

fn build_column_def(
    col: &ColumnField,
    entity: &EntityType,
    catalog: &Catalog,
    options: &DdlOptions,
) -> Result<String, DdlError> {
    let mut def = format!("    {} {}", quote_ident(&col.column_name), col.ty.pg_type());

    if col.auto_increment {
        def.push_str(" GENERATED BY DEFAULT AS IDENTITY");
    }

    if col.is_id {
        def.push_str(" PRIMARY KEY");
    } else if !col.nullable {
        def.push_str(" NOT NULL");
    }

    if col.unique && !col.is_id {
        def.push_str(" UNIQUE");
    }

    if let Some(default_expr) = &col.default {
        let sql = render_ddl_expr(default_expr, entity, catalog, options, Some(&col.ty))?;
        def.push_str(&format!(" DEFAULT {sql}"));
    }

    // Emit CHECK constraint for Enum and [Enum] columns
    if let Some(enum_check) = build_enum_check(&col.column_name, &col.ty, catalog)? {
        def.push_str(&format!(" {enum_check}"));
    }

    Ok(def)
}

fn build_enum_check(
    column_name: &str,
    ty: &ValueType,
    catalog: &Catalog,
) -> Result<Option<String>, DdlError> {
    match ty {
        ValueType::Enum(enum_name) => {
            let e = catalog
                .get_enum(enum_name)
                .ok_or_else(|| DdlError::new(format!("unknown enum `{enum_name}`")))?;
            let list = e
                .variants
                .iter()
                .map(|v| quote_string(v))
                .collect::<Vec<_>>()
                .join(", ");
            Ok(Some(format!(
                "CHECK ({} IN ({list}))",
                quote_ident(column_name)
            )))
        }
        ValueType::List(inner) => match inner.as_ref() {
            ValueType::Enum(enum_name) => {
                let e = catalog
                    .get_enum(enum_name)
                    .ok_or_else(|| DdlError::new(format!("unknown enum `{enum_name}`")))?;
                let list = e
                    .variants
                    .iter()
                    .map(|v| quote_string(v))
                    .collect::<Vec<_>>()
                    .join(", ");
                Ok(Some(format!(
                    "CHECK ({} <@ ARRAY[{list}]::TEXT[])",
                    quote_ident(column_name)
                )))
            }
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

fn render_ddl_expr(
    expr: &Spanned<Expr>,
    entity: &EntityType,
    catalog: &Catalog,
    options: &DdlOptions,
    expected_ty: Option<&ValueType>,
) -> Result<String, DdlError> {
    match &expr.node {
        Expr::Literal(lit) => Ok(match lit {
            Literal::Int(v) => v.to_string(),
            Literal::Float(v) => {
                let s = v.to_string();
                if s.contains('.') || s.contains('e') || s.contains('E') {
                    s
                } else {
                    format!("{s}.0")
                }
            }
            Literal::String(s) => quote_string(s),
            Literal::Bool(true) => "TRUE".to_owned(),
            Literal::Bool(false) => "FALSE".to_owned(),
            Literal::Null => "NULL".to_owned(),
        }),
        Expr::Ident(name) => {
            if let Some(col_name) = entity.resolve_column_name(name) {
                Ok(quote_ident(col_name))
            } else {
                Err(DdlError::new(format!(
                    "unknown identifier `{name}` in DDL expression on type `{}`",
                    entity.name
                )))
            }
        }
        Expr::FieldAccess {
            target,
            field,
            optional: false,
        } => match &target.node {
            Expr::SelfRef => {
                let col_name = entity.resolve_column_name(field).ok_or_else(|| {
                    DdlError::new(format!(
                        "`self.{field}` is not a physical column or single link on type `{}`",
                        entity.name
                    ))
                })?;
                Ok(quote_ident(col_name))
            }
            Expr::Ident(enum_name) if catalog.enums.contains_key(enum_name) => {
                let e = &catalog.enums[enum_name];
                if !e.variants.iter().any(|v| v == field) {
                    return Err(DdlError::new(format!(
                        "enum `{enum_name}` has no variant `{field}`"
                    )));
                }
                Ok(quote_string(field))
            }
            _ => Err(DdlError::new(format!(
                "unsupported field access `.{field}` in DDL expression"
            ))),
        },
        Expr::Call { callee, args } => {
            let Expr::Ident(fn_name) = &callee.node else {
                return Err(DdlError::new("unsupported function call in DDL expression"));
            };
            match (fn_name.as_str(), args.len()) {
                ("now", 0) => Ok("now()".to_owned()),
                ("uuidv7", 0) => Ok(match options.uuid_v7_mode {
                    UuidV7Mode::Native => "uuidv7()".to_owned(),
                    UuidV7Mode::GenRandomUuid => "gen_random_uuid()".to_owned(),
                }),
                ("uuidv4", 0) | ("gen_random_uuid", 0) => Ok("gen_random_uuid()".to_owned()),
                (other, _) => {
                    let rendered = args
                        .iter()
                        .map(|a| render_ddl_expr(a, entity, catalog, options, None))
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(format!("{other}({})", rendered.join(", ")))
                }
            }
        }
        Expr::List(items) => {
            if items.is_empty() {
                if let Some(ty) = expected_ty {
                    return Ok(match ty {
                        ValueType::List(inner) => match inner.as_ref() {
                            ValueType::Scalar(s) => format!("ARRAY[]::{}[]", s.pg_type()),
                            ValueType::Enum(_) => "ARRAY[]::TEXT[]".to_owned(),
                            ValueType::Struct(_) | ValueType::List(_) => "'[]'::JSONB".to_owned(),
                        },
                        ValueType::Scalar(ScalarType::Json) => "'[]'::JSONB".to_owned(),
                        _ => "ARRAY[]::TEXT[]".to_owned(),
                    });
                }
                return Ok("ARRAY[]::TEXT[]".to_owned());
            }
            let rendered = items
                .iter()
                .map(|item| render_ddl_expr(item, entity, catalog, options, None))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!("ARRAY[{}]", rendered.join(", ")))
        }
        Expr::Unary { op, expr: inner } => {
            let inner_sql = render_ddl_expr(inner, entity, catalog, options, None)?;
            Ok(match op {
                UnaryOp::Not => format!("(NOT {inner_sql})"),
                UnaryOp::Neg => format!("(-{inner_sql})"),
            })
        }
        Expr::Binary { left, op, right } => {
            // Translate `x == null` / `x != null` to Postgres `IS NULL` / `IS NOT NULL`
            if matches!(op, BinaryOp::Eq | BinaryOp::NotEq) {
                if matches!(right.node, Expr::Literal(Literal::Null)) {
                    let l = render_ddl_expr(left, entity, catalog, options, None)?;
                    let kw = if *op == BinaryOp::Eq {
                        "IS NULL"
                    } else {
                        "IS NOT NULL"
                    };
                    return Ok(format!("{l} {kw}"));
                }
                if matches!(left.node, Expr::Literal(Literal::Null)) {
                    let r = render_ddl_expr(right, entity, catalog, options, None)?;
                    let kw = if *op == BinaryOp::Eq {
                        "IS NULL"
                    } else {
                        "IS NOT NULL"
                    };
                    return Ok(format!("{r} {kw}"));
                }
            }

            let l = render_ddl_expr(left, entity, catalog, options, None)?;
            let r = render_ddl_expr(right, entity, catalog, options, None)?;

            if *op == BinaryOp::Coalesce {
                return Ok(format!("COALESCE({l}, {r})"));
            }
            if *op == BinaryOp::In {
                return Ok(format!("{l} = ANY({r})"));
            }

            let op_sql = match op {
                BinaryOp::Or => "OR",
                BinaryOp::And => "AND",
                BinaryOp::Eq => "=",
                BinaryOp::NotEq => "<>",
                BinaryOp::Lt => "<",
                BinaryOp::LtEq => "<=",
                BinaryOp::Gt => ">",
                BinaryOp::GtEq => ">=",
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Mod => "%",
                BinaryOp::Coalesce | BinaryOp::In => unreachable!(),
            };
            Ok(format!("({l} {op_sql} {r})"))
        }
        other => Err(DdlError::new(format!(
            "unsupported expression in DDL: {other:?}"
        ))),
    }
}

pub fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

pub fn qualify_table(schema: &str, table: &str) -> String {
    if schema == "public" {
        quote_ident(table)
    } else {
        format!("{}.{}", quote_ident(schema), quote_ident(table))
    }
}

pub fn quote_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_complete_postgres_ddl() {
        let sdl = r#"
            schema app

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
                deleted_at: timestamptz?
                tags: [str] = [] @index(gin)

                best_friend: User? @on_delete(set_null)
                friends: [User]
                posts: [Post] via Post.author

                @check(self.age >= 0)
                @unique(email) where self.deleted_at == null
            }

            type Post with Timestamps {
                title: str
                published: bool = false
                views: int = 0
                author: User @on_delete(cascade)
                categories: [Category]

                @index(author, views desc) where self.published
            }

            type Category {
                id: int @id @auto
                slug: str @unique
                posts: [Post] via Post.categories
            }
        "#;

        let catalog = Catalog::from_source(sdl).expect("catalog failed");
        let plan = generate_ddl(&catalog).expect("ddl generation failed");
        let sql = plan.to_sql();

        // Schema
        assert!(sql.contains(r#"CREATE SCHEMA IF NOT EXISTS "app";"#));

        // User table: implicit UUIDv7 PK, flattened mixin, enum CHECK, empty array default, @check
        assert!(sql.contains(r#"CREATE TABLE IF NOT EXISTS "app"."user""#));
        assert!(sql.contains(r#""id" UUID PRIMARY KEY DEFAULT uuidv7()"#));
        assert!(sql.contains(r#""created_at" TIMESTAMPTZ NOT NULL DEFAULT now()"#));
        assert!(sql.contains(r#""role" TEXT NOT NULL DEFAULT 'User' CHECK ("role" IN ('User', 'Admin'))"#));
        assert!(sql.contains(r#""address" JSONB"#));
        assert!(sql.contains(r#""tags" TEXT[] NOT NULL DEFAULT ARRAY[]::TEXT[]"#));
        assert!(sql.contains(r#""best_friend_id" UUID"#));
        assert!(sql.contains(r#"CONSTRAINT "chk_user_0" CHECK (("age" >= 0))"#));

        // Category custom identity PK
        assert!(sql.contains(r#""id" BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY"#));

        // Deferred Foreign Keys (supports self-ref & cyclic refs)
        assert!(sql.contains(
            r#"ALTER TABLE "app"."user" ADD CONSTRAINT "fk_user_best_friend_id" FOREIGN KEY ("best_friend_id") REFERENCES "app"."user" ("id") ON DELETE SET NULL;"#
        ));
        assert!(sql.contains(
            r#"ALTER TABLE "app"."post" ADD CONSTRAINT "fk_post_author_id" FOREIGN KEY ("author_id") REFERENCES "app"."user" ("id") ON DELETE CASCADE;"#
        ));

        // Join tables (with matching PK types: UUID-UUID for user_friends, UUID-BIGINT for post_categories)
        assert!(sql.contains(r#"CREATE TABLE IF NOT EXISTS "app"."user_friends""#));
        assert!(sql.contains(r#"CREATE TABLE IF NOT EXISTS "app"."post_categories""#));
        assert!(sql.contains(r#""target_id" BIGINT NOT NULL REFERENCES "app"."category" ("id") ON DELETE CASCADE"#));

        // Indexes: GIN on tags, partial unique on email, partial composite on post, auto-FK index
        assert!(sql.contains(
            r#"CREATE INDEX IF NOT EXISTS "idx_user_tags" ON "app"."user" USING gin ("tags");"#
        ));
        assert!(sql.contains(
            r#"CREATE UNIQUE INDEX IF NOT EXISTS "uq_user_email" ON "app"."user" ("email") WHERE "deleted_at" IS NULL;"#
        ));
        assert!(sql.contains(
            r#"CREATE INDEX IF NOT EXISTS "idx_post_author_id_views" ON "app"."post" ("author_id", "views" DESC) WHERE "published";"#
        ));
        assert!(sql.contains(
            r#"CREATE INDEX IF NOT EXISTS "idx_user_best_friend_id" ON "app"."user" ("best_friend_id");"#
        ));
    }

    #[test]
    fn supports_gen_random_uuid_fallback_option() {
        let catalog = Catalog::from_source("type User { name: str }").unwrap();
        let opts = DdlOptions {
            uuid_v7_mode: UuidV7Mode::GenRandomUuid,
            ..Default::default()
        };
        let plan = generate_ddl_with_options(&catalog, &opts).unwrap();
        let sql = plan.to_sql();
        assert!(sql.contains(r#""id" UUID PRIMARY KEY DEFAULT gen_random_uuid()"#));
        assert!(!sql.contains("CREATE SCHEMA"));
    }

    #[test]
    fn rejects_invalid_enum_variant_in_default() {
        let catalog = Catalog::from_source(
            r#"
            enum Role { User, Admin }
            type Account { role: Role = Role.Ghost }
        "#,
        )
        .unwrap();
        let err = generate_ddl(&catalog).unwrap_err();
        assert!(err.message.contains("no variant `Ghost`"));
    }
}
