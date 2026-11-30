use crate::ddl::{
    multi_table_name, object_table_name, quote_ident, scalar_to_pg, single_link_col_name,
};
use crate::edgeql::{AssignOp, BinaryOp, SortDirection, UnaryOp};
use crate::ir::{
    IrDelete, IrExpr, IrExprKind, IrInsert, IrLinkAssign, IrOrderBy, IrPath, IrPropAssign, IrQuery,
    IrSelect, IrShapeElement, IrType, IrUpdate, PathStep,
};
use crate::sdl::{Cardinality, ScalarType};
use std::fmt;

/// Typisierter Bind-Parameter (`$1, $2, ...`) für die sichere Ausführung gegen PostgreSQL.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlParam {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Uuid(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledSql {
    pub sql: String,
    pub params: Vec<SqlParam>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SqlGenError {
    pub message: String,
}

impl fmt::Display for SqlGenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SQL-Generierungsfehler: {}", self.message)
    }
}

impl std::error::Error for SqlGenError {}

/// Übersetzt eine geprüfte `IrQuery` in ein parametrisiertes PostgreSQL-Statement.
pub fn generate_sql(query: &IrQuery) -> Result<CompiledSql, SqlGenError> {
    let mut sqlgen = SqlGen::new();
    let sql = match query {
        IrQuery::Select(sel) => sqlgen.compile_select_json(sel)?,
        IrQuery::Insert(ins) => sqlgen.compile_insert(ins)?,
        IrQuery::Update(upd) => sqlgen.compile_update(upd)?,
        IrQuery::Delete(del) => sqlgen.compile_delete(del)?,
    };

    Ok(CompiledSql {
        sql,
        params: sqlgen.params,
    })
}

struct SqlGen {
    params: Vec<SqlParam>,
    alias_counter: usize,
    cte_counter: usize,
}

struct PathQuery {
    val_expr: String,
    from_and_joins: String,
    where_cond: String,
}

impl SqlGen {
    fn new() -> Self {
        Self {
            params: Vec::new(),
            alias_counter: 0,
            cte_counter: 0,
        }
    }

    fn next_alias(&mut self) -> String {
        let alias = format!("t{}", self.alias_counter);
        self.alias_counter += 1;
        alias
    }

    fn next_cte(&mut self, prefix: &str) -> String {
        let name = format!("{prefix}_{}", self.cte_counter);
        self.cte_counter += 1;
        name
    }

    fn push_param(&mut self, param: SqlParam) -> String {
        let pg_cast = match &param {
            SqlParam::Str(_) => "text",
            SqlParam::Int(_) => "bigint",
            SqlParam::Float(_) => "double precision",
            SqlParam::Bool(_) => "boolean",
            SqlParam::Uuid(_) => "uuid",
        };
        self.params.push(param);
        format!("${}::{pg_cast}", self.params.len())
    }

    // --- SELECT ---

    fn compile_select_json(&mut self, sel: &IrSelect) -> Result<String, SqlGenError> {
        let alias = self.next_alias();
        let table = quote_ident(&object_table_name(&sel.target));

        let default_shape = vec![IrShapeElement::Id];
        let shape = sel.shape.as_deref().unwrap_or(&default_shape);
        let obj_sql = self.compile_shape(&sel.target, &alias, shape)?;

        let mut sql = format!("SELECT {obj_sql} AS result\nFROM {table} {alias}");

        if let Some(filter) = &sel.filter {
            let cond = self.compile_expr(filter, &alias, None)?;
            sql.push_str(&format!("\nWHERE {cond}"));
        }

        if !sel.order_by.is_empty() {
            let order_sql = self.compile_order_by(&sel.order_by, &alias)?;
            sql.push_str(&format!("\nORDER BY {order_sql}"));
        }

        if let Some(limit) = sel.limit {
            sql.push_str(&format!("\nLIMIT {limit}"));
        }

        if let Some(offset) = sel.offset {
            sql.push_str(&format!("\nOFFSET {offset}"));
        }

        Ok(sql)
    }

    /// Kompiliert eine Subquery, die ausschließlich Objekt-IDs (`"id"`) liefert.
    fn compile_select_ids(&mut self, sel: &IrSelect) -> Result<String, SqlGenError> {
        let alias = self.next_alias();
        let table = quote_ident(&object_table_name(&sel.target));
        let mut sql = format!("SELECT {alias}.\"id\" FROM {table} {alias}");

        if let Some(filter) = &sel.filter {
            let cond = self.compile_expr(filter, &alias, None)?;
            sql.push_str(&format!(" WHERE {cond}"));
        }

        if !sel.order_by.is_empty() {
            let order_sql = self.compile_order_by(&sel.order_by, &alias)?;
            sql.push_str(&format!(" ORDER BY {order_sql}"));
        }

        if let Some(limit) = sel.limit {
            sql.push_str(&format!(" LIMIT {limit}"));
        }

        if let Some(offset) = sel.offset {
            sql.push_str(&format!(" OFFSET {offset}"));
        }

        Ok(sql)
    }

    fn compile_shape(
        &mut self,
        owner_type: &str,
        owner_alias: &str,
        elements: &[IrShapeElement],
    ) -> Result<String, SqlGenError> {
        let mut pairs = Vec::with_capacity(elements.len());

        for elem in elements {
            match elem {
                IrShapeElement::Id => {
                    pairs.push(format!("'id', {owner_alias}.\"id\""));
                }
                IrShapeElement::SingleProp { name, .. } => {
                    let key = sql_string_literal(name);
                    let col = quote_ident(name);
                    pairs.push(format!("{key}, {owner_alias}.{col}"));
                }
                IrShapeElement::MultiProp { name, .. } => {
                    let key = sql_string_literal(name);
                    let aux = quote_ident(&multi_table_name(owner_type, name));
                    let a = self.next_alias();
                    pairs.push(format!(
                        "{key}, COALESCE((SELECT jsonb_agg({a}.\"target\") FROM {aux} {a} WHERE {a}.\"source_id\" = {owner_alias}.\"id\"), '[]'::jsonb)"
                    ));
                }
                IrShapeElement::SingleLink {
                    name,
                    target,
                    shape,
                    filter,
                } => {
                    let key = sql_string_literal(name);
                    let fk_col = quote_ident(&single_link_col_name(name));
                    let target_table = quote_ident(&object_table_name(target));
                    let a = self.next_alias();
                    let nested = self.compile_shape(target, &a, shape)?;

                    let mut where_sql = format!("{a}.\"id\" = {owner_alias}.{fk_col}");
                    if let Some(f) = filter {
                        let cond = self.compile_expr(f, &a, None)?;
                        where_sql.push_str(&format!(" AND ({cond})"));
                    }

                    pairs.push(format!(
                        "{key}, (SELECT {nested} FROM {target_table} {a} WHERE {where_sql})"
                    ));
                }
                IrShapeElement::MultiLink {
                    name,
                    target,
                    shape,
                    filter,
                    order_by,
                    offset,
                    limit,
                } => {
                    let key = sql_string_literal(name);
                    let aux = quote_ident(&multi_table_name(owner_type, name));
                    let target_table = quote_ident(&object_table_name(target));
                    let link_alias = self.next_alias();
                    let tgt_alias = self.next_alias();
                    let sub_alias = self.next_alias();
                    let nested = self.compile_shape(target, &tgt_alias, shape)?;

                    let mut inner = format!(
                        "SELECT {nested} AS obj FROM {aux} {link_alias} JOIN {target_table} {tgt_alias} ON {tgt_alias}.\"id\" = {link_alias}.\"target_id\" WHERE {link_alias}.\"source_id\" = {owner_alias}.\"id\""
                    );

                    if let Some(f) = filter {
                        let cond = self.compile_expr(f, &tgt_alias, None)?;
                        inner.push_str(&format!(" AND ({cond})"));
                    }

                    if !order_by.is_empty() {
                        let order_sql = self.compile_order_by(order_by, &tgt_alias)?;
                        inner.push_str(&format!(" ORDER BY {order_sql}"));
                    }

                    if let Some(l) = limit {
                        inner.push_str(&format!(" LIMIT {l}"));
                    }

                    if let Some(o) = offset {
                        inner.push_str(&format!(" OFFSET {o}"));
                    }

                    pairs.push(format!(
                        "{key}, COALESCE((SELECT jsonb_agg({sub_alias}.obj) FROM ({inner}) {sub_alias}), '[]'::jsonb)"
                    ));
                }
            }
        }

        Ok(format!("jsonb_build_object({})", pairs.join(", ")))
    }

    fn compile_order_by(
        &mut self,
        order_by: &[IrOrderBy],
        alias: &str,
    ) -> Result<String, SqlGenError> {
        let mut parts = Vec::with_capacity(order_by.len());
        for ob in order_by {
            let expr_sql = self.compile_expr(&ob.expr, alias, None)?;
            let dir = match ob.direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            parts.push(format!("{expr_sql} {dir}"));
        }
        Ok(parts.join(", "))
    }

    // --- INSERT ---

    fn compile_insert(&mut self, ins: &IrInsert) -> Result<String, SqlGenError> {
        let table = quote_ident(&object_table_name(&ins.target));
        let mut cols = Vec::new();
        let mut vals = Vec::new();

        for assign in &ins.single_props {
            cols.push(quote_ident(&assign.field));
            if is_empty_set(&assign.value) {
                vals.push("NULL".to_string());
            } else {
                vals.push(self.compile_expr(&assign.value, "", Some(assign.scalar_type))?);
            }
        }

        for assign in &ins.single_links {
            cols.push(quote_ident(&single_link_col_name(&assign.field)));
            if is_empty_set(&assign.value) {
                vals.push("NULL".to_string());
            } else {
                let sub = self.compile_link_single_value(&assign.value)?;
                vals.push(sub);
            }
        }

        let main_insert = if cols.is_empty() {
            format!("INSERT INTO {table} DEFAULT VALUES RETURNING \"id\"")
        } else {
            format!(
                "INSERT INTO {table} ({}) VALUES ({}) RETURNING \"id\"",
                cols.join(", "),
                vals.join(", ")
            )
        };

        let mut ctes = vec![format!("ins AS (\n    {main_insert}\n)")];

        for assign in &ins.multi_props {
            if let Some(cte) = self.compile_multi_prop_insert_cte(&ins.target, "ins", assign)? {
                ctes.push(cte);
            }
        }

        for assign in &ins.multi_links {
            if let Some(cte) = self.compile_multi_link_insert_cte(&ins.target, "ins", assign)? {
                ctes.push(cte);
            }
        }

        Ok(format!(
            "WITH {}\nSELECT jsonb_build_object('id', ins.\"id\") AS result FROM ins",
            ctes.join(",\n")
        ))
    }

    // --- UPDATE ---

    fn compile_update(&mut self, upd: &IrUpdate) -> Result<String, SqlGenError> {
        let table = quote_ident(&object_table_name(&upd.target));
        let alias = self.next_alias();

        let where_clause = match &upd.filter {
            Some(f) => format!(" WHERE {}", self.compile_expr(f, &alias, None)?),
            None => String::new(),
        };

        let mut set_clauses = Vec::new();
        for assign in &upd.single_props {
            let col = quote_ident(&assign.field);
            let val = if is_empty_set(&assign.value) {
                "NULL".to_string()
            } else {
                self.compile_expr(&assign.value, &alias, Some(assign.scalar_type))?
            };
            set_clauses.push(format!("{col} = {val}"));
        }
        for assign in &upd.single_links {
            let col = quote_ident(&single_link_col_name(&assign.field));
            let val = if is_empty_set(&assign.value) {
                "NULL".to_string()
            } else {
                self.compile_link_single_value(&assign.value)?
            };
            set_clauses.push(format!("{col} = {val}"));
        }

        let main_cte = if set_clauses.is_empty() {
            format!("upd AS (\n    SELECT {alias}.\"id\" FROM {table} {alias}{where_clause}\n)")
        } else {
            format!(
                "upd AS (\n    UPDATE {table} {alias} SET {}{where_clause} RETURNING {alias}.\"id\"\n)",
                set_clauses.join(", ")
            )
        };

        let mut ctes = vec![main_cte];

        for assign in &upd.multi_props {
            let aux = quote_ident(&multi_table_name(&upd.target, &assign.field));
            match assign.op {
                AssignOp::Add => {
                    if let Some(cte) =
                        self.compile_multi_prop_insert_cte(&upd.target, "upd", assign)?
                    {
                        ctes.push(cte);
                    }
                }
                AssignOp::Remove => {
                    let values = self.compile_scalar_set_items(
                        &assign.value,
                        &alias,
                        assign.scalar_type,
                    )?;
                    if !values.is_empty() {
                        let cte_name = self.next_cte("upd_rm_mp");
                        ctes.push(format!(
                            "{cte_name} AS (\n    DELETE FROM {aux} WHERE \"source_id\" IN (SELECT \"id\" FROM upd) AND \"target\" IN ({})\n)",
                            values.join(", ")
                        ));
                    }
                }
                AssignOp::Set => {
                    let values = self.compile_scalar_set_items(
                        &assign.value,
                        &alias,
                        assign.scalar_type,
                    )?;
                    let del_name = self.next_cte("upd_clr_mp");
                    if values.is_empty() {
                        ctes.push(format!(
                            "{del_name} AS (\n    DELETE FROM {aux} WHERE \"source_id\" IN (SELECT \"id\" FROM upd)\n)"
                        ));
                    } else {
                        // Snapshot-sicher: nur alte Werte löschen, die nicht im neuen Set sind,
                        // und das neue Set per ON CONFLICT DO NOTHING einfügen.
                        let in_list = values.join(", ");
                        ctes.push(format!(
                            "{del_name} AS (\n    DELETE FROM {aux} WHERE \"source_id\" IN (SELECT \"id\" FROM upd) AND NOT (\"target\" IN ({in_list}))\n)"
                        ));
                        let ins_name = self.next_cte("upd_set_mp");
                        let rows = values
                            .iter()
                            .map(|v| format!("({v})"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        ctes.push(format!(
                            "{ins_name} AS (\n    INSERT INTO {aux} (\"source_id\", \"target\") SELECT upd.\"id\", v.val FROM upd CROSS JOIN (VALUES {rows}) AS v(val) ON CONFLICT DO NOTHING\n)"
                        ));
                    }
                }
            }
        }

        for assign in &upd.multi_links {
            let aux = quote_ident(&multi_table_name(&upd.target, &assign.field));
            match assign.op {
                AssignOp::Add => {
                    if let Some(cte) =
                        self.compile_multi_link_insert_cte(&upd.target, "upd", assign)?
                    {
                        ctes.push(cte);
                    }
                }
                AssignOp::Remove => {
                    if let Some(targets_sql) = self.compile_link_target_ids(&assign.value)? {
                        let cte_name = self.next_cte("upd_rm_ml");
                        ctes.push(format!(
                            "{cte_name} AS (\n    DELETE FROM {aux} WHERE \"source_id\" IN (SELECT \"id\" FROM upd) AND \"target_id\" IN ({targets_sql})\n)"
                        ));
                    }
                }
                AssignOp::Set => {
                    let targets_opt = self.compile_link_target_ids(&assign.value)?;
                    let del_name = self.next_cte("upd_clr_ml");
                    match targets_opt {
                        None => {
                            ctes.push(format!(
                                "{del_name} AS (\n    DELETE FROM {aux} WHERE \"source_id\" IN (SELECT \"id\" FROM upd)\n)"
                            ));
                        }
                        Some(targets_sql) => {
                            let tgt_cte = self.next_cte("upd_tgt_ml");
                            ctes.push(format!("{tgt_cte} AS (\n    {targets_sql}\n)"));
                            ctes.push(format!(
                                "{del_name} AS (\n    DELETE FROM {aux} WHERE \"source_id\" IN (SELECT \"id\" FROM upd) AND NOT (\"target_id\" IN (SELECT \"id\" FROM {tgt_cte}))\n)"
                            ));
                            let ins_name = self.next_cte("upd_set_ml");
                            ctes.push(format!(
                                "{ins_name} AS (\n    INSERT INTO {aux} (\"source_id\", \"target_id\") SELECT upd.\"id\", tgt.\"id\" FROM upd CROSS JOIN {tgt_cte} tgt ON CONFLICT DO NOTHING\n)"
                            ));
                        }
                    }
                }
            }
        }

        Ok(format!(
            "WITH {}\nSELECT jsonb_build_object('id', upd.\"id\") AS result FROM upd",
            ctes.join(",\n")
        ))
    }

    // --- DELETE ---

    fn compile_delete(&mut self, del: &IrDelete) -> Result<String, SqlGenError> {
        let table = quote_ident(&object_table_name(&del.target));
        let alias = self.next_alias();

        let has_slice = !del.order_by.is_empty() || del.limit.is_some() || del.offset.is_some();

        if !has_slice {
            let where_clause = match &del.filter {
                Some(f) => format!(" WHERE {}", self.compile_expr(f, &alias, None)?),
                None => String::new(),
            };
            Ok(format!(
                "WITH del AS (\n    DELETE FROM {table} {alias}{where_clause} RETURNING {alias}.\"id\"\n)\nSELECT jsonb_build_object('id', del.\"id\") AS result FROM del"
            ))
        } else {
            let mut sel = format!("SELECT {alias}.\"id\" FROM {table} {alias}");
            if let Some(f) = &del.filter {
                let cond = self.compile_expr(f, &alias, None)?;
                sel.push_str(&format!(" WHERE {cond}"));
            }
            if !del.order_by.is_empty() {
                let order_sql = self.compile_order_by(&del.order_by, &alias)?;
                sel.push_str(&format!(" ORDER BY {order_sql}"));
            }
            if let Some(l) = del.limit {
                sel.push_str(&format!(" LIMIT {l}"));
            }
            if let Some(o) = del.offset {
                sel.push_str(&format!(" OFFSET {o}"));
            }

            Ok(format!(
                "WITH target_ids AS (\n    {sel}\n),\ndel AS (\n    DELETE FROM {table} WHERE \"id\" IN (SELECT \"id\" FROM target_ids) RETURNING \"id\"\n)\nSELECT jsonb_build_object('id', del.\"id\") AS result FROM del"
            ))
        }
    }

    // --- Multi-Hilfsmethoden für INSERT / UPDATE ---

    fn compile_multi_prop_insert_cte(
        &mut self,
        owner_type: &str,
        src_cte: &str,
        assign: &IrPropAssign,
    ) -> Result<Option<String>, SqlGenError> {
        let values = self.compile_scalar_set_items(&assign.value, "", assign.scalar_type)?;
        if values.is_empty() {
            return Ok(None);
        }
        let aux = quote_ident(&multi_table_name(owner_type, &assign.field));
        let cte_name = self.next_cte("ins_mp");
        let rows = values
            .into_iter()
            .map(|v| format!("({v})"))
            .collect::<Vec<_>>()
            .join(", ");
        let pg_ty = scalar_to_pg(assign.scalar_type);

        Ok(Some(format!(
            "{cte_name} AS (\n    INSERT INTO {aux} (\"source_id\", \"target\") SELECT {src_cte}.\"id\", v.val::{pg_ty} FROM {src_cte} CROSS JOIN (VALUES {rows}) AS v(val) ON CONFLICT DO NOTHING\n)"
        )))
    }

    fn compile_multi_link_insert_cte(
        &mut self,
        owner_type: &str,
        src_cte: &str,
        assign: &IrLinkAssign,
    ) -> Result<Option<String>, SqlGenError> {
        let Some(targets_sql) = self.compile_link_target_ids(&assign.value)? else {
            return Ok(None);
        };
        let aux = quote_ident(&multi_table_name(owner_type, &assign.field));
        let cte_name = self.next_cte("ins_ml");

        Ok(Some(format!(
            "{cte_name} AS (\n    INSERT INTO {aux} (\"source_id\", \"target_id\") SELECT {src_cte}.\"id\", tgt.\"id\" FROM {src_cte} CROSS JOIN ({targets_sql}) AS tgt(\"id\") ON CONFLICT DO NOTHING\n)"
        )))
    }

    fn compile_scalar_set_items(
        &mut self,
        expr: &IrExpr,
        alias: &str,
        expected_ty: ScalarType,
    ) -> Result<Vec<String>, SqlGenError> {
        match &expr.kind {
            IrExprKind::Set(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.compile_expr(item, alias, Some(expected_ty))?);
                }
                Ok(out)
            }
            _ => Ok(vec![self.compile_expr(expr, alias, Some(expected_ty))?]),
        }
    }

    fn compile_link_single_value(&mut self, expr: &IrExpr) -> Result<String, SqlGenError> {
        match &expr.kind {
            IrExprKind::Subquery(sub) => Ok(format!("({})", self.compile_select_ids(sub)?)),
            _ => Err(SqlGenError {
                message: format!(
                    "Single-Link-Zuweisung erwartet eine (SELECT ...)-Subquery, gefunden {:?}",
                    expr.kind
                ),
            }),
        }
    }

    fn compile_link_target_ids(&mut self, expr: &IrExpr) -> Result<Option<String>, SqlGenError> {
        match &expr.kind {
            IrExprKind::Subquery(sub) => Ok(Some(self.compile_select_ids(sub)?)),
            IrExprKind::Set(items) => {
                if items.is_empty() {
                    return Ok(None);
                }
                let mut parts = Vec::with_capacity(items.len());
                for item in items {
                    match &item.kind {
                        IrExprKind::Subquery(sub) => {
                            parts.push(format!("({})", self.compile_select_ids(sub)?));
                        }
                        _ => {
                            return Err(SqlGenError {
                                message: format!(
                                    "Multi-Link-Set erwartet (SELECT ...)-Subqueries, gefunden {:?}",
                                    item.kind
                                ),
                            });
                        }
                    }
                }
                Ok(Some(parts.join(" UNION ")))
            }
            _ => Err(SqlGenError {
                message: format!(
                    "Multi-Link-Zuweisung erwartet eine (SELECT ...)-Subquery oder ein Set, gefunden {:?}",
                    expr.kind
                ),
            }),
        }
    }

    // --- Ausdrücke & Pfade ---

    fn compile_expr(
        &mut self,
        expr: &IrExpr,
        alias: &str,
        expected_scalar: Option<ScalarType>,
    ) -> Result<String, SqlGenError> {
        match &expr.kind {
            IrExprKind::Str(s) => {
                if expected_scalar == Some(ScalarType::Uuid) {
                    Ok(self.push_param(SqlParam::Uuid(s.clone())))
                } else {
                    Ok(self.push_param(SqlParam::Str(s.clone())))
                }
            }
            IrExprKind::Int(n) => {
                if expected_scalar == Some(ScalarType::Float64) {
                    Ok(self.push_param(SqlParam::Float(*n as f64)))
                } else {
                    Ok(self.push_param(SqlParam::Int(*n)))
                }
            }
            IrExprKind::Float(f) => Ok(self.push_param(SqlParam::Float(*f))),
            IrExprKind::Bool(b) => Ok(self.push_param(SqlParam::Bool(*b))),
            IrExprKind::Path(path) => self.compile_single_path(path, alias),
            IrExprKind::Subquery(sub) => Ok(format!("({})", self.compile_select_ids(sub)?)),
            IrExprKind::Set(_) => Err(SqlGenError {
                message: "Set-Literal kann hier nicht direkt als Skalar-Ausdruck stehen".into(),
            }),
            IrExprKind::Unary { op, expr: inner } => match op {
                UnaryOp::Not => {
                    let s = self.compile_expr(inner, alias, Some(ScalarType::Bool))?;
                    Ok(format!("(NOT ({s}))"))
                }
                UnaryOp::Neg => {
                    let s = self.compile_expr(inner, alias, expected_scalar)?;
                    Ok(format!("(-({s}))"))
                }
                UnaryOp::Exists => self.compile_exists(inner, alias),
            },
            IrExprKind::Binary { left, op, right } => self.compile_binary(left, *op, right, alias),
        }
    }

    fn compile_exists(&mut self, expr: &IrExpr, alias: &str) -> Result<String, SqlGenError> {
        match &expr.kind {
            IrExprKind::Path(path) => {
                if let Some(direct) = try_direct_column(path, alias) {
                    Ok(format!("({direct} IS NOT NULL)"))
                } else {
                    let pq = self.build_path_query(path, alias);
                    Ok(format!(
                        "EXISTS (SELECT 1 FROM {} WHERE {})",
                        pq.from_and_joins, pq.where_cond
                    ))
                }
            }
            IrExprKind::Subquery(sub) => {
                let sql = self.compile_select_ids(sub)?;
                Ok(format!("EXISTS ({sql})"))
            }
            IrExprKind::Set(items) => Ok(if items.is_empty() {
                "FALSE".to_string()
            } else {
                "TRUE".to_string()
            }),
            _ => {
                let s = self.compile_expr(expr, alias, None)?;
                Ok(format!("({s} IS NOT NULL)"))
            }
        }
    }

    fn compile_binary(
        &mut self,
        left: &IrExpr,
        op: BinaryOp,
        right: &IrExpr,
        alias: &str,
    ) -> Result<String, SqlGenError> {
        match op {
            BinaryOp::And | BinaryOp::Or => {
                let l = self.compile_expr(left, alias, Some(ScalarType::Bool))?;
                let r = self.compile_expr(right, alias, Some(ScalarType::Bool))?;
                let sql_op = if op == BinaryOp::And { "AND" } else { "OR" };
                Ok(format!("({l} {sql_op} {r})"))
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div => {
                let l = self.compile_expr(left, alias, None)?;
                let r = self.compile_expr(right, alias, None)?;
                let sql_op = match op {
                    BinaryOp::Add => "+",
                    BinaryOp::Sub => "-",
                    BinaryOp::Mul => "*",
                    BinaryOp::Div => "/",
                    _ => unreachable!(),
                };
                Ok(format!("({l} {sql_op} {r})"))
            }
            BinaryOp::In | BinaryOp::NotIn => {
                let negated = op == BinaryOp::NotIn;
                self.compile_in(left, right, alias, negated)
            }
            BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Lt
            | BinaryOp::LtEq
            | BinaryOp::Gt
            | BinaryOp::GtEq => {
                let sql_op = match op {
                    BinaryOp::Eq => "=",
                    BinaryOp::NotEq => "<>",
                    BinaryOp::Lt => "<",
                    BinaryOp::LtEq => "<=",
                    BinaryOp::Gt => ">",
                    BinaryOp::GtEq => ">=",
                    _ => unreachable!(),
                };

                let hint_left = scalar_of(&right.ty);
                let hint_right = scalar_of(&left.ty);

                let left_multi = left.cardinality == Cardinality::Multi;
                let right_multi = right.cardinality == Cardinality::Multi;

                match (left_multi, right_multi) {
                    (false, false) => {
                        let l = self.compile_expr(left, alias, hint_left)?;
                        let r = self.compile_expr(right, alias, hint_right)?;
                        Ok(format!("({l} {sql_op} {r})"))
                    }
                    (true, false) => {
                        let r = self.compile_expr(right, alias, hint_right)?;
                        self.compile_existential_cmp(left, alias, |val| format!("{val} {sql_op} {r}"))
                    }
                    (false, true) => {
                        let l = self.compile_expr(left, alias, hint_left)?;
                        self.compile_existential_cmp(right, alias, |val| format!("{l} {sql_op} {val}"))
                    }
                    (true, true) => {
                        // Beide Seiten multi: es existiert ein Paar (l, r) mit l <op> r
                        let (IrExprKind::Path(lp), IrExprKind::Path(rp)) =
                            (&left.kind, &right.kind)
                        else {
                            return Err(SqlGenError {
                                message: "Multi-zu-Multi-Vergleich unterstützt im MVP nur Pfade"
                                    .into(),
                            });
                        };
                        let lpq = self.build_path_query(lp, alias);
                        let rpq = self.build_path_query(rp, alias);
                        Ok(format!(
                            "EXISTS (SELECT 1 FROM {} WHERE {} AND EXISTS (SELECT 1 FROM {} WHERE {} AND {} {sql_op} {}))",
                            lpq.from_and_joins,
                            lpq.where_cond,
                            rpq.from_and_joins,
                            rpq.where_cond,
                            lpq.val_expr,
                            rpq.val_expr
                        ))
                    }
                }
            }
        }
    }

    fn compile_existential_cmp<F>(
        &mut self,
        multi_expr: &IrExpr,
        alias: &str,
        make_cond: F,
    ) -> Result<String, SqlGenError>
    where
        F: FnOnce(&str) -> String,
    {
        match &multi_expr.kind {
            IrExprKind::Path(path) => {
                let pq = self.build_path_query(path, alias);
                let cond = make_cond(&pq.val_expr);
                Ok(format!(
                    "EXISTS (SELECT 1 FROM {} WHERE {} AND ({cond}))",
                    pq.from_and_joins, pq.where_cond
                ))
            }
            _ => Err(SqlGenError {
                message: format!(
                    "Existenz-Vergleich auf Multi-Ausdruck {:?} wird im MVP noch nicht unterstützt",
                    multi_expr.kind
                ),
            }),
        }
    }

    fn compile_in(
        &mut self,
        left: &IrExpr,
        right: &IrExpr,
        alias: &str,
        negated: bool,
    ) -> Result<String, SqlGenError> {
        let hint_left = scalar_of(&right.ty);
        let hint_right = scalar_of(&left.ty);
        let lhs = self.compile_expr(left, alias, hint_left)?;

        match &right.kind {
            IrExprKind::Set(items) => {
                if items.is_empty() {
                    return Ok(if negated { "TRUE" } else { "FALSE" }.to_string());
                }
                let mut compiled = Vec::with_capacity(items.len());
                for item in items {
                    compiled.push(self.compile_expr(item, alias, hint_right)?);
                }
                let list = compiled.join(", ");
                if negated {
                    Ok(format!("(NOT ({lhs} IN ({list})))"))
                } else {
                    Ok(format!("({lhs} IN ({list}))"))
                }
            }
            IrExprKind::Path(path) => {
                if let Some(direct) = try_direct_column(path, alias) {
                    if negated {
                        Ok(format!("({lhs} <> {direct})"))
                    } else {
                        Ok(format!("({lhs} = {direct})"))
                    }
                } else {
                    let pq = self.build_path_query(path, alias);
                    let prefix = if negated { "NOT EXISTS" } else { "EXISTS" };
                    Ok(format!(
                        "{prefix} (SELECT 1 FROM {} WHERE {} AND ({} = {lhs}))",
                        pq.from_and_joins, pq.where_cond, pq.val_expr
                    ))
                }
            }
            IrExprKind::Subquery(sub) => {
                let sub_sql = self.compile_select_ids(sub)?;
                let prefix = if negated { "NOT " } else { "" };
                Ok(format!("({prefix}({lhs} IN ({sub_sql})))"))
            }
            _ => {
                let rhs = self.compile_expr(right, alias, hint_right)?;
                if negated {
                    Ok(format!("({lhs} <> {rhs})"))
                } else {
                    Ok(format!("({lhs} = {rhs})"))
                }
            }
        }
    }

    fn compile_single_path(&mut self, path: &IrPath, alias: &str) -> Result<String, SqlGenError> {
        if let Some(direct) = try_direct_column(path, alias) {
            return Ok(direct);
        }
        let pq = self.build_path_query(path, alias);
        Ok(format!(
            "(SELECT {} FROM {} WHERE {})",
            pq.val_expr, pq.from_and_joins, pq.where_cond
        ))
    }

    /// Baut FROM/JOINs + WHERE-Korrelation für einen beliebig tiefen Pfad (inkl. multi links/props).
    fn build_path_query(&mut self, path: &IrPath, root_alias: &str) -> PathQuery {
        // Aktuelle ID-Referenz (entweder `<alias>."id"` oder `<alias>."<link>_id"` oder `<aux>."target_id"`)
        let mut current_obj_id = format!("{root_alias}.\"id\"");
        let mut current_table_alias: Option<String> = Some(root_alias.to_string());
        let mut from_parts: Vec<String> = Vec::new();
        let mut where_cond: Option<String> = None;

        for (idx, step) in path.steps.iter().enumerate() {
            let is_last = idx + 1 == path.steps.len();

            match step {
                PathStep::Id { owner } => {
                    if let Some(a) = &current_table_alias {
                        return PathQuery {
                            val_expr: format!("{a}.\"id\""),
                            from_and_joins: from_parts.join(" "),
                            where_cond: where_cond.unwrap_or_else(|| "TRUE".to_string()),
                        };
                    }
                    // Wenn wir gerade auf einer Link-ID stehen (z. B. nach MultiLink), haben wir die ID schon!
                    if !from_parts.is_empty() {
                        return PathQuery {
                            val_expr: current_obj_id,
                            from_and_joins: from_parts.join(" "),
                            where_cond: where_cond.unwrap_or_else(|| "TRUE".to_string()),
                        };
                    }
                    let a = self.next_alias();
                    let tbl = quote_ident(&object_table_name(owner));
                    from_parts.push(format!("{tbl} {a}"));
                    where_cond = Some(format!("{a}.\"id\" = {current_obj_id}"));
                    return PathQuery {
                        val_expr: format!("{a}.\"id\""),
                        from_and_joins: from_parts.join(" "),
                        where_cond: where_cond.unwrap(),
                    };
                }
                PathStep::SingleProp { owner, name, .. } => {
                    let col = quote_ident(name);
                    if let Some(a) = &current_table_alias {
                        return PathQuery {
                            val_expr: format!("{a}.{col}"),
                            from_and_joins: from_parts.join(" "),
                            where_cond: where_cond.unwrap_or_else(|| "TRUE".to_string()),
                        };
                    }
                    let a = self.next_alias();
                    let tbl = quote_ident(&object_table_name(owner));
                    if from_parts.is_empty() {
                        from_parts.push(format!("{tbl} {a}"));
                        where_cond = Some(format!("{a}.\"id\" = {current_obj_id}"));
                    } else {
                        from_parts.push(format!("JOIN {tbl} {a} ON {a}.\"id\" = {current_obj_id}"));
                    }
                    return PathQuery {
                        val_expr: format!("{a}.{col}"),
                        from_and_joins: from_parts.join(" "),
                        where_cond: where_cond.unwrap_or_else(|| "TRUE".to_string()),
                    };
                }
                PathStep::MultiProp { owner, name, .. } => {
                    let aux = quote_ident(&multi_table_name(owner, name));
                    let a = self.next_alias();
                    if from_parts.is_empty() {
                        from_parts.push(format!("{aux} {a}"));
                        where_cond = Some(format!("{a}.\"source_id\" = {current_obj_id}"));
                    } else {
                        from_parts.push(format!(
                            "JOIN {aux} {a} ON {a}.\"source_id\" = {current_obj_id}"
                        ));
                    }
                    return PathQuery {
                        val_expr: format!("{a}.\"target\""),
                        from_and_joins: from_parts.join(" "),
                        where_cond: where_cond.unwrap_or_else(|| "TRUE".to_string()),
                    };
                }
                PathStep::SingleLink { owner, name, .. } => {
                    let fk_col = quote_ident(&single_link_col_name(name));
                    let owner_alias = if let Some(a) = current_table_alias.take() {
                        a
                    } else {
                        let a = self.next_alias();
                        let tbl = quote_ident(&object_table_name(owner));
                        if from_parts.is_empty() {
                            from_parts.push(format!("{tbl} {a}"));
                            where_cond = Some(format!("{a}.\"id\" = {current_obj_id}"));
                        } else {
                            from_parts
                                .push(format!("JOIN {tbl} {a} ON {a}.\"id\" = {current_obj_id}"));
                        }
                        a
                    };

                    current_obj_id = format!("{owner_alias}.{fk_col}");
                    current_table_alias = None;

                    if is_last {
                        if from_parts.is_empty() {
                            // Einzelschritte werden i. d. R. über try_direct_column abgefangen,
                            // aber als Fallback sicher behandeln:
                            let a = self.next_alias();
                            let tbl = quote_ident(&object_table_name(owner));
                            from_parts.push(format!("{tbl} {a}"));
                            where_cond = Some(format!(
                                "{a}.\"id\" = {root_alias}.\"id\" AND {a}.{fk_col} IS NOT NULL"
                            ));
                            return PathQuery {
                                val_expr: format!("{a}.{fk_col}"),
                                from_and_joins: from_parts.join(" "),
                                where_cond: where_cond.unwrap(),
                            };
                        }
                        let existing_where = where_cond.unwrap_or_else(|| "TRUE".to_string());
                        return PathQuery {
                            val_expr: current_obj_id.clone(),
                            from_and_joins: from_parts.join(" "),
                            where_cond: format!(
                                "{existing_where} AND {current_obj_id} IS NOT NULL"
                            ),
                        };
                    }
                }
                PathStep::MultiLink { owner, name, .. } => {
                    let aux = quote_ident(&multi_table_name(owner, name));
                    let a = self.next_alias();
                    if from_parts.is_empty() {
                        from_parts.push(format!("{aux} {a}"));
                        where_cond = Some(format!("{a}.\"source_id\" = {current_obj_id}"));
                    } else {
                        from_parts.push(format!(
                            "JOIN {aux} {a} ON {a}.\"source_id\" = {current_obj_id}"
                        ));
                    }
                    current_obj_id = format!("{a}.\"target_id\"");
                    current_table_alias = None;

                    if is_last {
                        return PathQuery {
                            val_expr: current_obj_id,
                            from_and_joins: from_parts.join(" "),
                            where_cond: where_cond.unwrap_or_else(|| "TRUE".to_string()),
                        };
                    }
                }
            }
        }

        unreachable!("IrPath hat immer mindestens einen Schritt")
    }
}

fn try_direct_column(path: &IrPath, alias: &str) -> Option<String> {
    if path.steps.len() != 1 {
        return None;
    }
    match &path.steps[0] {
        PathStep::Id { .. } => Some(format!("{alias}.\"id\"")),
        PathStep::SingleProp { name, .. } => Some(format!("{alias}.{}", quote_ident(name))),
        PathStep::SingleLink { name, .. } => {
            Some(format!("{alias}.{}", quote_ident(&single_link_col_name(name))))
        }
        PathStep::MultiProp { .. } | PathStep::MultiLink { .. } => None,
    }
}

fn is_empty_set(expr: &IrExpr) -> bool {
    matches!(&expr.kind, IrExprKind::Set(items) if items.is_empty())
}

fn scalar_of(ty: &IrType) -> Option<ScalarType> {
    match ty {
        IrType::Scalar(s) => Some(*s),
        _ => None,
    }
}

fn sql_string_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edgeql::parse_query;
    use crate::ir::lower_query;
    use crate::sdl::{Schema, parse_sdl};

    fn test_schema() -> Schema {
        parse_sdl(
            r#"
            module default {
                type User {
                    required name: str;
                    age: int64 { default := 0; };
                    multi tags: str;
                    best_friend: User;
                    multi friends: User;
                }
            }
            "#,
        )
        .unwrap()
    }

    fn compile(schema: &Schema, query_src: &str) -> CompiledSql {
        let ast = parse_query(query_src).unwrap();
        let ir = lower_query(schema, &ast).unwrap();
        generate_sql(&ir).unwrap()
    }

    #[test]
    fn compile_select_with_nested_shapes_and_multi_fields() {
        let schema = test_schema();
        let out = compile(
            &schema,
            r#"
            SELECT User {
                name,
                tags,
                best_friend: { name },
                friends: { name } FILTER .age >= 18 ORDER BY .name ASC LIMIT 5
            }
            FILTER .name = 'Alice' AND 'rust' IN .tags
            ORDER BY .name DESC
            LIMIT 10;
            "#,
        );

        assert!(out.sql.contains("jsonb_build_object("));
        assert!(out.sql.contains("FROM \"User\" t0"));
        assert!(out.sql.contains("FROM \"User__tags\""));
        assert!(out.sql.contains("jsonb_agg("));
        assert!(out.sql.contains("FROM \"User__friends\""));
        assert!(out.sql.contains("LIMIT 5"));
        assert!(out.sql.contains("ORDER BY t0.\"name\" DESC"));
        assert!(out.sql.contains("LIMIT 10"));
        // Parameterreihenfolge: 18 (im Shape), 'Alice', 'rust' (im Haupt-FILTER)
        assert_eq!(
            out.params,
            vec![
                SqlParam::Int(18),
                SqlParam::Str("Alice".into()),
                SqlParam::Str("rust".into()),
            ]
        );
    }

    #[test]
    fn compile_filter_on_deep_multi_path_and_not_in() {
        let schema = test_schema();
        let out = compile(
            &schema,
            "SELECT User { name } FILTER .friends.best_friend.name = 'Bob' AND 'spam' NOT IN .tags;",
        );

        assert!(out.sql.contains("EXISTS (SELECT 1 FROM \"User__friends\""));
        assert!(out.sql.contains("JOIN \"User\""));
        assert!(out.sql.contains("NOT EXISTS (SELECT 1 FROM \"User__tags\""));
        assert_eq!(
            out.params,
            vec![SqlParam::Str("Bob".into()), SqlParam::Str("spam".into())]
        );
    }

    #[test]
    fn compile_insert_with_multi_props_and_multi_links() {
        let schema = test_schema();
        let out = compile(
            &schema,
            r#"
            INSERT User {
                name := 'Alice',
                tags := {'rust', 'postgres'},
                best_friend := (SELECT User FILTER .name = 'Bob'),
                friends := (SELECT User FILTER .age >= 18)
            };
            "#,
        );

        assert!(out.sql.contains("WITH ins AS ("));
        assert!(out.sql.contains("INSERT INTO \"User\" (\"name\", \"best_friend_id\")"));
        assert!(out.sql.contains("INSERT INTO \"User__tags\" (\"source_id\", \"target\")"));
        assert!(out.sql.contains("INSERT INTO \"User__friends\" (\"source_id\", \"target_id\")"));
        assert!(out.sql.contains("SELECT jsonb_build_object('id', ins.\"id\") AS result FROM ins"));
        assert_eq!(
            out.params,
            vec![
                SqlParam::Str("Alice".into()),
                SqlParam::Str("Bob".into()),
                SqlParam::Str("rust".into()),
                SqlParam::Str("postgres".into()),
                SqlParam::Int(18),
            ]
        );
    }

    #[test]
    fn compile_update_with_set_add_remove_on_multi_fields() {
        let schema = test_schema();
        let out = compile(
            &schema,
            r#"
            UPDATE User
            FILTER .name = 'Alice'
            SET {
                age := 30,
                tags += 'edgedb',
                tags -= 'old',
                friends := (SELECT User FILTER .name = 'Charlie')
            };
            "#,
        );

        assert!(out.sql.contains("UPDATE \"User\" t0 SET \"age\" = $2::bigint WHERE (t0.\"name\" = $1::text) RETURNING t0.\"id\""));
        assert!(out.sql.contains("INSERT INTO \"User__tags\" (\"source_id\", \"target\")"));
        assert!(out.sql.contains("DELETE FROM \"User__tags\" WHERE \"source_id\" IN (SELECT \"id\" FROM upd) AND \"target\" IN ($4::text)"));
        assert!(out.sql.contains("DELETE FROM \"User__friends\" WHERE \"source_id\" IN (SELECT \"id\" FROM upd) AND NOT (\"target_id\" IN"));
        assert!(out.sql.contains("INSERT INTO \"User__friends\" (\"source_id\", \"target_id\")"));
        assert_eq!(
            out.params,
            vec![
                SqlParam::Str("Alice".into()),
                SqlParam::Int(30),
                SqlParam::Str("edgedb".into()),
                SqlParam::Str("old".into()),
                SqlParam::Str("Charlie".into()),
            ]
        );
    }

    #[test]
    fn compile_delete_with_and_without_limit() {
        let schema = test_schema();

        let simple = compile(&schema, "DELETE User FILTER .name = 'Bob';");
        assert!(simple.sql.contains("DELETE FROM \"User\" t0 WHERE (t0.\"name\" = $1::text) RETURNING t0.\"id\""));

        let limited = compile(&schema, "DELETE User ORDER BY .age ASC LIMIT 1;");
        assert!(limited.sql.contains("WITH target_ids AS ("));
        assert!(limited.sql.contains("ORDER BY t0.\"age\" ASC LIMIT 1"));
        assert!(limited.sql.contains("DELETE FROM \"User\" WHERE \"id\" IN (SELECT \"id\" FROM target_ids) RETURNING \"id\""));
    }
}
