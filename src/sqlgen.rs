use crate::ast::{BinaryOp, Literal, SortDir, UnaryOp};
use crate::ddl::{qualify_table, quote_ident, quote_string};
use crate::ir::{
    AggFunc, IrColumnAssign, IrDelete, IrExpr, IrInsert, IrJoin, IrMultiLinkMut, IrOrderItem,
    IrParam, IrProgram, IrQuery, IrRecurse, IrRecurseStep, IrSelect, IrShape, IrShapeValue,
    IrSource, IrStatement, IrType, IrUpdate, IrUpsert, JoinKind, MultiLinkMutOp, TypedExpr,
};
use crate::schema::{Catalog, ScalarType};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlGenError {
    pub message: String,
}

impl SqlGenError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for SqlGenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sqlgen error: {}", self.message)
    }
}

impl std::error::Error for SqlGenError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledStatement {
    pub sql: String,
    pub returns_rows: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledProgram {
    pub params: Vec<IrParam>,
    pub statements: Vec<CompiledStatement>,
}

pub fn generate_sql(catalog: &Catalog, program: &IrProgram) -> Result<CompiledProgram, SqlGenError> {
    let mut sqlgen = SqlGen::new(&catalog.schema_name);
    let mut statements = Vec::with_capacity(program.statements.len());

    for stmt in &program.statements {
        statements.push(sqlgen.gen_statement(stmt)?);
    }

    Ok(CompiledProgram {
        params: program.params.clone(),
        statements,
    })
}

struct SqlGen<'a> {
    schema_name: &'a str,
    sub_counter: usize,
}

impl<'a> SqlGen<'a> {
    fn new(schema_name: &'a str) -> Self {
        Self {
            schema_name,
            sub_counter: 0,
        }
    }

    fn fresh_sub(&mut self, prefix: &str) -> String {
        let id = self.sub_counter;
        self.sub_counter += 1;
        format!("_{prefix}{id}")
    }

    fn table_ref(&self, table: &str) -> String {
        qualify_table(self.schema_name, table)
    }

    // ========================================================================
    // Statements
    // ========================================================================

    fn gen_statement(&mut self, stmt: &IrStatement) -> Result<CompiledStatement, SqlGenError> {
        match stmt {
            IrStatement::Query(q) => Ok(CompiledStatement {
                sql: format!("{};", self.gen_query(q, true)?),
                returns_rows: true,
            }),
            IrStatement::Insert(ins) => self.gen_insert(ins),
            IrStatement::Update(upd) => self.gen_update(upd),
            IrStatement::Upsert(ups) => self.gen_upsert(ups),
            IrStatement::Delete(del) => self.gen_delete(del),
            IrStatement::Expr(expr) => Ok(CompiledStatement {
                sql: format!("SELECT {} AS \"_result\";", self.gen_expr(expr)?),
                returns_rows: true,
            }),
        }
    }

    // ========================================================================
    // Queries (including Deep Shapes & WITH RECURSIVE)
    // ========================================================================

    fn gen_query(&mut self, query: &IrQuery, alias_result: bool) -> Result<String, SqlGenError> {
        if let Some(rec) = &query.recurse {
            return self.gen_recursive_query(query, rec, alias_result);
        }

        let distinct_sql = if query.distinct { "DISTINCT " } else { "" };
        let select_sql = self.gen_select_expr(&query.select, alias_result)?;
        let (from_sql, mut where_parts) = self.gen_source(&query.source, &query.alias);

        let joins_sql = self.gen_joins(&query.joins);

        for f in &query.filters {
            where_parts.push(self.gen_expr(f)?);
        }

        let mut sql = format!("SELECT {distinct_sql}{select_sql} FROM {from_sql}{joins_sql}");

        if !where_parts.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&where_parts.join(" AND "));
        }

        if !query.group_by.is_empty() {
            let groups = query
                .group_by
                .iter()
                .map(|g| self.gen_expr(g))
                .collect::<Result<Vec<_>, _>>()?;
            sql.push_str(" GROUP BY ");
            sql.push_str(&groups.join(", "));
        }

        if !query.order_by.is_empty() {
            sql.push_str(" ORDER BY ");
            sql.push_str(&self.gen_order_by(&query.order_by)?);
        }

        if let Some(lim) = &query.limit {
            sql.push_str(" LIMIT ");
            sql.push_str(&self.gen_expr(lim)?);
        }

        if let Some(off) = &query.offset {
            sql.push_str(" OFFSET ");
            sql.push_str(&self.gen_expr(off)?);
        }

        Ok(sql)
    }

    fn gen_recursive_query(
        &mut self,
        query: &IrQuery,
        rec: &IrRecurse,
        alias_result: bool,
    ) -> Result<String, SqlGenError> {
        let cte_name = self.fresh_sub("rec");
        let next_alias = self.fresh_sub("next");
        let table_q = self.table_ref(query.source.table_name());
        let base_alias = &query.alias;

        let (base_from, mut base_where) = self.gen_source(&query.source, base_alias);
        for f in &query.filters {
            base_where.push(self.gen_expr(f)?);
        }
        let base_where_sql = if base_where.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", base_where.join(" AND "))
        };

        let depth_filter = match &rec.max_depth {
            Some(max_d) => format!(" WHERE {cte_name}.\"_depth\" < {}", self.gen_expr(max_d)?),
            None => String::new(),
        };

        let step_sql = match &rec.step {
            IrRecurseStep::BackLinkOneToMany {
                fk_column,
                pk_column,
            } => format!(
                "SELECT {next_alias}.*, {cte_name}.\"_depth\" + 1 FROM {table_q} {next_alias} INNER JOIN {cte_name} ON {next_alias}.{} = {cte_name}.{}{depth_filter}",
                quote_ident(fk_column),
                quote_ident(pk_column),
            ),
            IrRecurseStep::SingleLink {
                fk_column,
                pk_column,
            } => format!(
                "SELECT {next_alias}.*, {cte_name}.\"_depth\" + 1 FROM {table_q} {next_alias} INNER JOIN {cte_name} ON {next_alias}.{} = {cte_name}.{}{depth_filter}",
                quote_ident(pk_column),
                quote_ident(fk_column),
            ),
            IrRecurseStep::ManyToMany {
                join_table,
                self_join_column,
                target_join_column,
                pk_column,
            } => {
                let join_alias = self.fresh_sub("rj");
                let join_q = self.table_ref(join_table);
                format!(
                    "SELECT {next_alias}.*, {cte_name}.\"_depth\" + 1 FROM {cte_name} INNER JOIN {join_q} {join_alias} ON {join_alias}.{} = {cte_name}.{} INNER JOIN {table_q} {next_alias} ON {next_alias}.{} = {join_alias}.{}{depth_filter}",
                    quote_ident(self_join_column),
                    quote_ident(pk_column),
                    quote_ident(pk_column),
                    quote_ident(target_join_column),
                )
            }
        };

        let distinct_sql = if query.distinct { "DISTINCT " } else { "" };
        let select_sql = self.gen_select_expr(&query.select, alias_result)?;
        let joins_sql = self.gen_joins(&query.joins);

        let mut sql = format!(
            "WITH RECURSIVE {cte_name} AS (SELECT {base_alias}.*, 0 AS \"_depth\" FROM {base_from}{base_where_sql} UNION ALL {step_sql}) SELECT {distinct_sql}{select_sql} FROM {cte_name} {base_alias}{joins_sql}"
        );

        if !query.order_by.is_empty() {
            sql.push_str(" ORDER BY ");
            sql.push_str(&self.gen_order_by(&query.order_by)?);
        }
        if let Some(lim) = &query.limit {
            sql.push_str(" LIMIT ");
            sql.push_str(&self.gen_expr(lim)?);
        }
        if let Some(off) = &query.offset {
            sql.push_str(" OFFSET ");
            sql.push_str(&self.gen_expr(off)?);
        }

        Ok(sql)
    }

    fn gen_source(&self, source: &IrSource, alias: &str) -> (String, Vec<String>) {
        match source {
            IrSource::Table { table, .. } => {
                (format!("{} {alias}", self.table_ref(table)), Vec::new())
            }
            IrSource::SingleLink {
                parent_alias,
                fk_column,
                target_table,
                target_pk_column,
                ..
            } => (
                format!("{} {alias}", self.table_ref(target_table)),
                vec![format!(
                    "{alias}.{} = {parent_alias}.{}",
                    quote_ident(target_pk_column),
                    quote_ident(fk_column)
                )],
            ),
            IrSource::BackLinkOneToOne {
                parent_alias,
                parent_pk_column,
                target_table,
                fk_column,
                ..
            }
            | IrSource::BackLinkOneToMany {
                parent_alias,
                parent_pk_column,
                target_table,
                fk_column,
                ..
            } => (
                format!("{} {alias}", self.table_ref(target_table)),
                vec![format!(
                    "{alias}.{} = {parent_alias}.{}",
                    quote_ident(fk_column),
                    quote_ident(parent_pk_column)
                )],
            ),
            IrSource::ManyToMany {
                parent_alias,
                parent_pk_column,
                target_table,
                target_pk_column,
                join_table,
                join_alias,
                self_join_column,
                target_join_column,
                ..
            } => (
                format!(
                    "{} {join_alias} INNER JOIN {} {alias} ON {alias}.{} = {join_alias}.{}",
                    self.table_ref(join_table),
                    self.table_ref(target_table),
                    quote_ident(target_pk_column),
                    quote_ident(target_join_column),
                ),
                vec![format!(
                    "{join_alias}.{} = {parent_alias}.{}",
                    quote_ident(self_join_column),
                    quote_ident(parent_pk_column)
                )],
            ),
        }
    }

    fn gen_joins(&self, joins: &[IrJoin]) -> String {
        let mut out = String::new();
        for j in joins {
            let kw = match j.join_kind {
                JoinKind::Inner => "INNER JOIN",
                JoinKind::Left => "LEFT JOIN",
            };
            out.push_str(&format!(
                " {kw} {} {} ON {}.{} = {}.{}",
                self.table_ref(&j.target_table),
                j.alias,
                j.alias,
                quote_ident(&j.right_column),
                j.left_alias,
                quote_ident(&j.left_column),
            ));
        }
        out
    }

    fn gen_order_by(&mut self, items: &[IrOrderItem]) -> Result<String, SqlGenError> {
        let mut parts = Vec::with_capacity(items.len());
        for item in items {
            let e = self.gen_expr(&item.expr)?;
            let dir = match item.direction {
                SortDir::Asc => "ASC",
                SortDir::Desc => "DESC",
            };
            parts.push(format!("{e} {dir}"));
        }
        Ok(parts.join(", "))
    }

    fn gen_select_expr(
        &mut self,
        select: &IrSelect,
        alias_result: bool,
    ) -> Result<String, SqlGenError> {
        let expr_sql = match select {
            IrSelect::EntityId { alias, pk_column } => {
                format!("{alias}.{}", quote_ident(pk_column))
            }
            IrSelect::Shape(shape) => self.gen_shape(shape)?,
            IrSelect::Expr(expr) => self.gen_expr(expr)?,
        };
        if alias_result {
            Ok(format!("{expr_sql} AS \"_result\""))
        } else {
            Ok(expr_sql)
        }
    }

    fn gen_shape(&mut self, shape: &IrShape) -> Result<String, SqlGenError> {
        if shape.fields.is_empty() {
            return Ok("'{}'::jsonb".to_owned());
        }

        // Chunk at 50 fields (100 args) to stay safely under Postgres FUNC_MAX_ARGS = 100
        let mut chunks = Vec::new();
        for chunk in shape.fields.chunks(50) {
            let mut pairs = Vec::with_capacity(chunk.len() * 2);
            for field in chunk {
                pairs.push(quote_string(&field.key));
                let val_sql = match &field.value {
                    IrShapeValue::Expr(e) => self.gen_expr(e)?,
                    IrShapeValue::SingleObject(sub_q) => {
                        let mut sq = (**sub_q).clone();
                        if sq.limit.is_none() {
                            sq.limit = Some(Box::new(TypedExpr::new(
                                IrExpr::Literal(Literal::Int(1)),
                                IrType::Scalar(ScalarType::Int),
                                false,
                            )));
                        }
                        format!("({})", self.gen_query(&sq, false)?)
                    }
                    IrShapeValue::MultiObject(sub_q) => {
                        let sub_alias = self.fresh_sub("sub");
                        let inner_sql = self.gen_query(sub_q, true)?;
                        format!(
                            "COALESCE((SELECT jsonb_agg({sub_alias}.\"_result\") FROM ({inner_sql}) {sub_alias}), '[]'::jsonb)"
                        )
                    }
                };
                pairs.push(val_sql);
            }
            chunks.push(format!("jsonb_build_object({})", pairs.join(", ")));
        }

        Ok(chunks.join(" || "))
    }

    // ========================================================================
    // Expressions
    // ========================================================================

    fn gen_expr(&mut self, typed: &TypedExpr) -> Result<String, SqlGenError> {
        match &typed.expr {
            IrExpr::Literal(lit) => Ok(match lit {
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

            IrExpr::EnumLiteral { variant, .. } => Ok(quote_string(variant)),

            IrExpr::Param { index, .. } => Ok(format!("${index}")),

            IrExpr::Column { alias, column } => Ok(format!("{alias}.{}", quote_ident(column))),

            IrExpr::EntityRef {
                alias, pk_column, ..
            } => Ok(format!("{alias}.{}", quote_ident(pk_column))),

            IrExpr::JsonField { target, field } => {
                let target_sql = self.gen_expr(target)?;
                let key = quote_string(field);
                Ok(match &typed.ty {
                    IrType::Scalar(ScalarType::Str) | IrType::Enum(_) => {
                        format!("({target_sql} ->> {key})")
                    }
                    IrType::Scalar(ScalarType::Json) | IrType::Struct(_) | IrType::List(_) => {
                        format!("({target_sql} -> {key})")
                    }
                    IrType::Scalar(s) => format!("(({target_sql} ->> {key})::{})", s.pg_type()),
                    _ => format!("({target_sql} -> {key})"),
                })
            }

            IrExpr::List(items) => {
                if items.is_empty() {
                    return Ok(match &typed.ty {
                        IrType::List(inner) => match inner.as_ref() {
                            IrType::Scalar(s) => format!("ARRAY[]::{}[]", s.pg_type()),
                            IrType::Enum(_) => "ARRAY[]::TEXT[]".to_owned(),
                            _ => "'[]'::jsonb".to_owned(),
                        },
                        _ => "ARRAY[]::TEXT[]".to_owned(),
                    });
                }
                let rendered = items
                    .iter()
                    .map(|i| self.gen_expr(i))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(format!("ARRAY[{}]", rendered.join(", ")))
            }

            IrExpr::Object(pairs) => {
                if pairs.is_empty() {
                    return Ok("'{}'::jsonb".to_owned());
                }
                let mut args = Vec::with_capacity(pairs.len() * 2);
                for (k, v) in pairs {
                    args.push(quote_string(k));
                    args.push(self.gen_expr(v)?);
                }
                Ok(format!("jsonb_build_object({})", args.join(", ")))
            }

            IrExpr::Unary { op, expr } => {
                let inner = self.gen_expr(expr)?;
                Ok(match op {
                    UnaryOp::Not => format!("(NOT {inner})"),
                    UnaryOp::Neg => format!("(-{inner})"),
                })
            }

            IrExpr::Binary { left, op, right } => self.gen_binary(left, *op, right),

            IrExpr::ArrayContains { array, element } => {
                let arr_sql = self.gen_expr(array)?;
                let elem_sql = self.gen_expr(element)?;
                Ok(format!("({arr_sql} @> ARRAY[{elem_sql}])"))
            }

            IrExpr::InList { expr, list } => {
                if list.is_empty() {
                    return Ok("FALSE".to_owned());
                }
                let lhs = self.gen_expr(expr)?;
                let items = list
                    .iter()
                    .map(|i| self.gen_expr(i))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(format!("({lhs} IN ({}))", items.join(", ")))
            }

            IrExpr::EntityInSet { entity_id, set } => {
                let id_sql = self.gen_expr(entity_id)?;
                // Fast-path for simple n:m membership (`c.author in u.friends`): query join table directly!
                if let IrSource::ManyToMany {
                    parent_alias,
                    parent_pk_column,
                    join_table,
                    join_alias,
                    self_join_column,
                    target_join_column,
                    ..
                } = &set.source
                    && set.joins.is_empty()
                    && set.filters.is_empty()
                    && set.limit.is_none()
                    && set.offset.is_none()
                {
                    return Ok(format!(
                        "EXISTS (SELECT 1 FROM {} {join_alias} WHERE {join_alias}.{} = {parent_alias}.{} AND {join_alias}.{} = {id_sql})",
                        self.table_ref(join_table),
                        quote_ident(self_join_column),
                        quote_ident(parent_pk_column),
                        quote_ident(target_join_column),
                    ));
                }

                let (from_sql, mut where_parts) = self.gen_source(&set.source, &set.alias);
                let joins_sql = self.gen_joins(&set.joins);
                for f in &set.filters {
                    where_parts.push(self.gen_expr(f)?);
                }
                let pk_col = match &set.select {
                    IrSelect::EntityId { pk_column, .. } => pk_column.as_str(),
                    _ => "id",
                };
                where_parts.push(format!("{}.{} = {id_sql}", set.alias, quote_ident(pk_col)));
                Ok(format!(
                    "EXISTS (SELECT 1 FROM {from_sql}{joins_sql} WHERE {})",
                    where_parts.join(" AND ")
                ))
            }

            IrExpr::Exists { query, negated } => {
                let (from_sql, mut where_parts) = self.gen_source(&query.source, &query.alias);
                let joins_sql = self.gen_joins(&query.joins);
                for f in &query.filters {
                    where_parts.push(self.gen_expr(f)?);
                }
                let where_sql = if where_parts.is_empty() {
                    String::new()
                } else {
                    format!(" WHERE {}", where_parts.join(" AND "))
                };
                let prefix = if *negated { "NOT EXISTS" } else { "EXISTS" };
                Ok(format!("{prefix} (SELECT 1 FROM {from_sql}{joins_sql}{where_sql})"))
            }

            IrExpr::AggregateSubquery { func, query, arg } => {
                let (from_sql, mut where_parts) = self.gen_source(&query.source, &query.alias);
                let joins_sql = self.gen_joins(&query.joins);
                for f in &query.filters {
                    where_parts.push(self.gen_expr(f)?);
                }
                let where_sql = if where_parts.is_empty() {
                    String::new()
                } else {
                    format!(" WHERE {}", where_parts.join(" AND "))
                };
                let agg_sql = self.gen_agg_call(*func, arg.as_deref())?;
                Ok(format!(
                    "(SELECT {agg_sql} FROM {from_sql}{joins_sql}{where_sql})"
                ))
            }

            IrExpr::GroupAggregate { func, arg } => self.gen_agg_call(*func, arg.as_deref()),

            IrExpr::ScalarSubquery(q) => Ok(format!("({})", self.gen_query(q, false)?)),

            IrExpr::QuerySubquery(q) => {
                let sub_alias = self.fresh_sub("sub");
                let inner = self.gen_query(q, true)?;
                Ok(format!(
                    "COALESCE((SELECT jsonb_agg({sub_alias}.\"_result\") FROM ({inner}) {sub_alias}), '[]'::jsonb)"
                ))
            }

            IrExpr::ArrayAppend { array, element } => Ok(format!(
                "array_append({}, {})",
                self.gen_expr(array)?,
                self.gen_expr(element)?
            )),

            IrExpr::ArrayRemove { array, element } => Ok(format!(
                "array_remove({}, {})",
                self.gen_expr(array)?,
                self.gen_expr(element)?
            )),

            IrExpr::ArrayLen(array) => {
                Ok(format!("COALESCE(array_length({}, 1), 0)", self.gen_expr(array)?))
            }

            IrExpr::ArrayIndex { array, index } => Ok(format!(
                "({})[({}) + 1]",
                self.gen_expr(array)?,
                self.gen_expr(index)?
            )),

            IrExpr::Cast { expr, pg_type } => {
                Ok(format!("CAST({} AS {pg_type})", self.gen_expr(expr)?))
            }

            IrExpr::FunctionCall { name, args } => {
                let sql_name = match name.as_str() {
                    "uuidv4" => "gen_random_uuid",
                    other => other,
                };
                let rendered = args
                    .iter()
                    .map(|a| self.gen_expr(a))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(format!("{sql_name}({})", rendered.join(", ")))
            }
        }
    }

    fn gen_binary(
        &mut self,
        left: &TypedExpr,
        op: BinaryOp,
        right: &TypedExpr,
    ) -> Result<String, SqlGenError> {
        if op == BinaryOp::Coalesce {
            return Ok(format!(
                "COALESCE({}, {})",
                self.gen_expr(left)?,
                self.gen_expr(right)?
            ));
        }

        // Literal NULL comparisons -> IS NULL / IS NOT NULL (index-friendly!)
        if matches!(op, BinaryOp::Eq | BinaryOp::NotEq) {
            if matches!(right.expr, IrExpr::Literal(Literal::Null)) {
                let l = self.gen_expr(left)?;
                let kw = if op == BinaryOp::Eq {
                    "IS NULL"
                } else {
                    "IS NOT NULL"
                };
                return Ok(format!("({l} {kw})"));
            }
            if matches!(left.expr, IrExpr::Literal(Literal::Null)) {
                let r = self.gen_expr(right)?;
                let kw = if op == BinaryOp::Eq {
                    "IS NULL"
                } else {
                    "IS NOT NULL"
                };
                return Ok(format!("({r} {kw})"));
            }
        }

        let l = self.gen_expr(left)?;
        let r = self.gen_expr(right)?;

        // Null-safe equality when either operand can be NULL
        if matches!(op, BinaryOp::Eq | BinaryOp::NotEq) && (left.nullable || right.nullable) {
            let kw = if op == BinaryOp::Eq {
                "IS NOT DISTINCT FROM"
            } else {
                "IS DISTINCT FROM"
            };
            return Ok(format!("({l} {kw} {r})"));
        }

        // String concatenation: `+` on strings -> Postgres `||`
        if op == BinaryOp::Add
            && (left.ty == IrType::Scalar(ScalarType::Str)
                || right.ty == IrType::Scalar(ScalarType::Str))
        {
            return Ok(format!("({l} || {r})"));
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
            BinaryOp::In | BinaryOp::Coalesce => unreachable!(),
        };

        Ok(format!("({l} {op_sql} {r})"))
    }

    fn gen_agg_call(
        &mut self,
        func: AggFunc,
        arg: Option<&TypedExpr>,
    ) -> Result<String, SqlGenError> {
        match (func, arg) {
            (AggFunc::Count, None) => Ok("COUNT(*)".to_owned()),
            (AggFunc::Count, Some(a)) => Ok(format!("COUNT({})", self.gen_expr(a)?)),
            (AggFunc::Sum, Some(a)) => Ok(format!("SUM({})", self.gen_expr(a)?)),
            (AggFunc::Avg, Some(a)) => {
                Ok(format!("AVG({})::DOUBLE PRECISION", self.gen_expr(a)?))
            }
            (AggFunc::Min, Some(a)) => Ok(format!("MIN({})", self.gen_expr(a)?)),
            (AggFunc::Max, Some(a)) => Ok(format!("MAX({})", self.gen_expr(a)?)),
            _ => Err(SqlGenError::new(format!(
                "aggregate {func:?} requires an argument"
            ))),
        }
    }

    // ========================================================================
    // Mutations (INSERT, UPDATE, UPSERT, DELETE)
    // ========================================================================

    fn gen_insert(&mut self, ins: &IrInsert) -> Result<CompiledStatement, SqlGenError> {
        let table_q = self.table_ref(&ins.table);
        let insert_core = if ins.columns.is_empty() {
            format!("INSERT INTO {table_q} DEFAULT VALUES")
        } else {
            let cols = ins
                .columns
                .iter()
                .map(|c| quote_ident(&c.column))
                .collect::<Vec<_>>()
                .join(", ");
            let vals = ins
                .columns
                .iter()
                .map(|c| self.gen_expr(&c.value))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ");
            format!("INSERT INTO {table_q} ({cols}) VALUES ({vals})")
        };

        if ins.multi_links.is_empty() && ins.returning.is_none() {
            return Ok(CompiledStatement {
                sql: format!("{insert_core};"),
                returns_rows: false,
            });
        }

        let alias = &ins.returning_alias;
        let mut ctes = vec![format!("{alias} AS ({insert_core} RETURNING *)")];

        for ml in &ins.multi_links {
            self.append_multi_link_ctes(&mut ctes, alias, &ins.pk_column, ml)?;
        }

        let final_sql = match &ins.returning {
            Some(ret) => {
                let sel = self.gen_select_expr(ret, true)?;
                format!("WITH {} SELECT {sel} FROM {alias};", ctes.join(", "))
            }
            None => format!(
                "WITH {} SELECT {} AS \"_result\" FROM {alias};",
                ctes.join(", "),
                quote_ident(&ins.pk_column)
            ),
        };

        Ok(CompiledStatement {
            sql: final_sql,
            returns_rows: ins.returning.is_some(),
        })
    }

    fn gen_update(&mut self, upd: &IrUpdate) -> Result<CompiledStatement, SqlGenError> {
        let table_q = self.table_ref(&upd.table);
        let alias = &upd.alias;

        let mut where_parts = Vec::new();
        for f in &upd.filters {
            where_parts.push(self.gen_expr(f)?);
        }

        // If the UPDATE only modifies multi-links (no scalar/FK columns in `set`),
        // select the matched rows in the base CTE instead of emitting an empty `SET`.
        let base_cte_body = if upd.columns.is_empty() {
            let joins_sql = self.gen_joins(&upd.joins);
            let where_sql = if where_parts.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", where_parts.join(" AND "))
            };
            format!("SELECT {alias}.* FROM {table_q} {alias}{joins_sql}{where_sql}")
        } else {
            let sets = self.gen_column_assigns(&upd.columns)?;
            let mut from_parts = Vec::new();
            for j in &upd.joins {
                from_parts.push(format!("{} {}", self.table_ref(&j.target_table), j.alias));
                where_parts.push(format!(
                    "{}.{} = {}.{}",
                    j.alias,
                    quote_ident(&j.right_column),
                    j.left_alias,
                    quote_ident(&j.left_column)
                ));
            }
            let from_sql = if from_parts.is_empty() {
                String::new()
            } else {
                format!(" FROM {}", from_parts.join(", "))
            };
            let where_sql = if where_parts.is_empty() {
                String::new()
            } else {
                format!(" WHERE {}", where_parts.join(" AND "))
            };

            if upd.multi_links.is_empty() && upd.returning.is_none() {
                return Ok(CompiledStatement {
                    sql: format!(
                        "UPDATE {table_q} AS {alias} SET {sets}{from_sql}{where_sql};"
                    ),
                    returns_rows: false,
                });
            }

            format!(
                "UPDATE {table_q} AS {alias} SET {sets}{from_sql}{where_sql} RETURNING {alias}.*"
            )
        };

        let mut ctes = vec![format!("{alias} AS ({base_cte_body})")];
        for ml in &upd.multi_links {
            self.append_multi_link_ctes(&mut ctes, alias, &upd.pk_column, ml)?;
        }

        let final_sql = match &upd.returning {
            Some(ret) => {
                let sel = self.gen_select_expr(ret, true)?;
                format!("WITH {} SELECT {sel} FROM {alias};", ctes.join(", "))
            }
            None => format!(
                "WITH {} SELECT COUNT(*) AS \"_result\" FROM {alias};",
                ctes.join(", ")
            ),
        };

        Ok(CompiledStatement {
            sql: final_sql,
            returns_rows: upd.returning.is_some(),
        })
    }

    fn gen_upsert(&mut self, ups: &IrUpsert) -> Result<CompiledStatement, SqlGenError> {
        let table_q = self.table_ref(&ups.table);
        let cols = ups
            .columns
            .iter()
            .map(|c| quote_ident(&c.column))
            .collect::<Vec<_>>()
            .join(", ");
        let vals = ups
            .columns
            .iter()
            .map(|c| self.gen_expr(&c.value))
            .collect::<Result<Vec<_>, _>>()?
            .join(", ");
        let conflict = ups
            .conflict_columns
            .iter()
            .map(|c| quote_ident(c))
            .collect::<Vec<_>>()
            .join(", ");

        let on_conflict = if ups.update_columns.is_empty() {
            format!("ON CONFLICT ({conflict}) DO NOTHING")
        } else {
            let sets = self.gen_column_assigns(&ups.update_columns)?;
            format!("ON CONFLICT ({conflict}) DO UPDATE SET {sets}")
        };

        let core = format!("INSERT INTO {table_q} ({cols}) VALUES ({vals}) {on_conflict}");

        match &ups.returning {
            None => Ok(CompiledStatement {
                sql: format!("{core};"),
                returns_rows: false,
            }),
            Some(ret) => {
                let alias = &ups.returning_alias;
                let sel = self.gen_select_expr(ret, true)?;
                Ok(CompiledStatement {
                    sql: format!("WITH {alias} AS ({core} RETURNING *) SELECT {sel} FROM {alias};"),
                    returns_rows: true,
                })
            }
        }
    }

    fn gen_delete(&mut self, del: &IrDelete) -> Result<CompiledStatement, SqlGenError> {
        let table_q = self.table_ref(&del.table);
        let alias = &del.alias;

        let mut where_parts = Vec::new();
        for f in &del.filters {
            where_parts.push(self.gen_expr(f)?);
        }

        let mut using_parts = Vec::new();
        for j in &del.joins {
            using_parts.push(format!("{} {}", self.table_ref(&j.target_table), j.alias));
            where_parts.push(format!(
                "{}.{} = {}.{}",
                j.alias,
                quote_ident(&j.right_column),
                j.left_alias,
                quote_ident(&j.left_column)
            ));
        }

        let using_sql = if using_parts.is_empty() {
            String::new()
        } else {
            format!(" USING {}", using_parts.join(", "))
        };
        let where_sql = if where_parts.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", where_parts.join(" AND "))
        };

        let core = format!("DELETE FROM {table_q} AS {alias}{using_sql}{where_sql}");

        match &del.returning {
            None => Ok(CompiledStatement {
                sql: format!("{core};"),
                returns_rows: false,
            }),
            Some(ret) => {
                let sel = self.gen_select_expr(ret, true)?;
                Ok(CompiledStatement {
                    sql: format!(
                        "WITH {alias} AS ({core} RETURNING {alias}.*) SELECT {sel} FROM {alias};"
                    ),
                    returns_rows: true,
                })
            }
        }
    }

    fn gen_column_assigns(&mut self, assigns: &[IrColumnAssign]) -> Result<String, SqlGenError> {
        let mut parts = Vec::with_capacity(assigns.len());
        for a in assigns {
            parts.push(format!(
                "{} = {}",
                quote_ident(&a.column),
                self.gen_expr(&a.value)?
            ));
        }
        Ok(parts.join(", "))
    }

    fn append_multi_link_ctes(
        &mut self,
        ctes: &mut Vec<String>,
        parent_alias: &str,
        parent_pk_col: &str,
        ml: &IrMultiLinkMut,
    ) -> Result<(), SqlGenError> {
        let join_q = self.table_ref(&ml.join_table);
        let src_col = quote_ident(&ml.source_column);
        let dst_col = quote_ident(&ml.target_column);
        let pk_col = quote_ident(parent_pk_col);

        match ml.op {
            MultiLinkMutOp::Add => {
                let cte_name = self.fresh_sub("ml_add");
                let tgt_sub = self.fresh_sub("tgt");
                let target_ids_sql = self.gen_query(&ml.targets, true)?;
                ctes.push(format!(
                    "{cte_name} AS (INSERT INTO {join_q} ({src_col}, {dst_col}) SELECT {parent_alias}.{pk_col}, {tgt_sub}.\"_result\" FROM {parent_alias} CROSS JOIN ({target_ids_sql}) {tgt_sub} ON CONFLICT DO NOTHING)"
                ));
            }
            MultiLinkMutOp::Remove => {
                let cte_name = self.fresh_sub("ml_rem");
                let target_ids_sql = self.gen_query(&ml.targets, false)?;
                ctes.push(format!(
                    "{cte_name} AS (DELETE FROM {join_q} WHERE {src_col} IN (SELECT {pk_col} FROM {parent_alias}) AND {dst_col} IN ({target_ids_sql}))"
                ));
            }
            MultiLinkMutOp::Set => {
                let del_cte = self.fresh_sub("ml_clr");
                let ins_cte = self.fresh_sub("ml_set");
                let tgt_sub = self.fresh_sub("tgt");
                let target_ids_sql = self.gen_query(&ml.targets, true)?;
                ctes.push(format!(
                    "{del_cte} AS (DELETE FROM {join_q} WHERE {src_col} IN (SELECT {pk_col} FROM {parent_alias}))"
                ));
                ctes.push(format!(
                    "{ins_cte} AS (INSERT INTO {join_q} ({src_col}, {dst_col}) SELECT {parent_alias}.{pk_col}, {tgt_sub}.\"_result\" FROM {parent_alias} CROSS JOIN ({target_ids_sql}) {tgt_sub} ON CONFLICT DO NOTHING)"
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{LowerOptions, lower_query, lower_script};

    fn test_catalog() -> Catalog {
        Catalog::from_source(
            r#"
            mixin Timestamps {
                created_at: timestamptz = now()
            }

            enum Role { User, Admin, Mod }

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
                tags: [str] = [] @index(gin)
                best_friend: User? @on_delete(set_null)
                friends: [User]
                posts: [Post] via Post.author

                is_adult => self.age >= 18
                greeting => "Hi " + self.name
            }

            type Post with Timestamps {
                title: str
                published: bool = false
                views: int = 0
                author: User @on_delete(cascade)
                comments: [Comment] via Comment.post

                policy read(p, ctx) => p.published || p.author.id == ctx.user_id
            }

            type Comment with Timestamps {
                body: str
                post: Post @on_delete(cascade)
                author: User @on_delete(cascade)
                parent: Comment? @on_delete(cascade)
                replies: [Comment] via Comment.parent
            }
        "#,
        )
        .expect("catalog failed")
    }

    #[test]
    fn generates_deep_graph_sql_in_single_query() {
        let catalog = test_catalog();
        let ir = lower_query(
            &catalog,
            r#"
            from u in User
            where u.id == $me && "rust" in u.tags && u.role in [Role.Admin, Role.Mod]
            where u.posts.any(p => p.published && p.views > 100)
            order by u.created_at desc
            limit 20
            select {
                id,
                name,
                greeting,
                city: u.address?.city ?? "unknown",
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
            "#,
            &LowerOptions::default(),
        )
        .expect("lower failed");

        let compiled = generate_sql(&catalog, &ir).expect("sqlgen failed");
        assert_eq!(compiled.statements.len(), 1);
        let sql = &compiled.statements[0].sql;

        // Single query with jsonb_build_object + jsonb_agg
        assert!(sql.starts_with("SELECT jsonb_build_object("));
        assert!(sql.contains(r#"("Hi " || t0."name")"#) || sql.contains(r#"('Hi ' || t0."name")"#));
        assert!(sql.contains(r#"(t0."tags" @> ARRAY['rust'])"#));
        assert!(sql.contains(r#"(t0."role" IN ('Admin', 'Mod'))"#));
        assert!(sql.contains(r#"COALESCE((t0."address" ->> 'city'), 'unknown')"#));
        assert!(sql.contains(r#"LEFT JOIN "user""#));
        assert!(sql.contains("jsonb_agg("));
        assert!(sql.contains(r#"EXISTS (SELECT 1 FROM "user_friends""#));
        assert!(sql.contains(r#"(SELECT COUNT(*) FROM "comment""#));
        assert!(sql.contains(r#"ORDER BY t0."created_at" DESC LIMIT 20;"#));
    }

    #[test]
    fn generates_null_safe_equality_and_policies() {
        let catalog = test_catalog();

        // Nullable left-hand side -> IS NOT DISTINCT FROM
        let ir = lower_query(
            &catalog,
            "from u in User where u.best_friend?.name == $x && u.address == null select { id }",
            &LowerOptions::default(),
        )
        .unwrap();
        let sql = &generate_sql(&catalog, &ir).unwrap().statements[0].sql;
        assert!(sql.contains("IS NOT DISTINCT FROM $1"));
        assert!(sql.contains(r#"(t0."address" IS NULL)"#));

        // Access policy injection without unnecessary join on `p.author.id`
        let ir_pol = lower_query(
            &catalog,
            "from p in Post select { id, title }",
            &LowerOptions {
                apply_policies: true,
            },
        )
        .unwrap();
        let pol_sql = &generate_sql(&catalog, &ir_pol).unwrap().statements[0].sql;
        assert!(pol_sql.contains(r#"WHERE (t0."published" OR (t0."author_id" = $1))"#));
        assert!(!pol_sql.contains("JOIN"));
    }

    #[test]
    fn generates_group_by_and_recursive_cte_sql() {
        let catalog = test_catalog();

        let g_ir = lower_query(
            &catalog,
            r#"
            from p in Post
            where p.published
            group by p.author.name
            select {
                author: p.key,
                total_posts: p.items.count(),
                total_views: p.items.sum(x => x.views)
            }
            "#,
            &LowerOptions::default(),
        )
        .unwrap();
        let g_sql = &generate_sql(&catalog, &g_ir).unwrap().statements[0].sql;
        assert!(g_sql.contains(r#"INNER JOIN "user" t1 ON t1."id" = t0."author_id""#));
        assert!(g_sql.contains(r#"GROUP BY t1."name""#));
        assert!(g_sql.contains("COUNT(*)"));
        assert!(g_sql.contains(r#"SUM(t0."views")"#));

        let r_ir = lower_query(
            &catalog,
            r#"
            from c in Comment
            where c.id == $root
            recurse(c.replies, max_depth: 5)
            select { id, body }
            "#,
            &LowerOptions::default(),
        )
        .unwrap();
        let r_sql = &generate_sql(&catalog, &r_ir).unwrap().statements[0].sql;
        assert!(r_sql.starts_with("WITH RECURSIVE _rec0 AS ("));
        assert!(r_sql.contains(r#""_depth" < 5"#));
        assert!(r_sql.contains(r#"ON _next1."parent_id" = _rec0."id""#));
    }

    #[test]
    fn generates_mutation_sql_with_returning_and_multi_links() {
        let catalog = test_catalog();
        let ir = lower_script(
            &catalog,
            r#"
            let author = (from u in User where u.email == $email).first!

            insert Post {
                title: $title,
                author: author
            }
            returning { id, title, author: { name } }

            update u in User
            where u.id == $uid
            set {
                age: u.age + 1,
                tags: u.tags.append("verified"),
                friends: add(from f in User where f.id == $fid)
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
            where u.id == $uid
            returning { id }
            "#,
            &LowerOptions::default(),
        )
        .expect("lower script failed");

        let compiled = generate_sql(&catalog, &ir).expect("sqlgen failed");
        assert_eq!(compiled.statements.len(), 4);

        // Insert with scalar subquery + nested returning shape
        let ins_sql = &compiled.statements[0].sql;
        assert!(ins_sql.contains(r#"INSERT INTO "post" ("title", "author_id") VALUES ($2, (SELECT t0."id" FROM "user" t0 WHERE (t0."email" = $1) LIMIT 1)) RETURNING *"#));
        assert!(ins_sql.contains("jsonb_build_object('id'"));

        // Update with array_append + multi-link join-table insert CTE
        let upd_sql = &compiled.statements[1].sql;
        assert!(upd_sql.contains(r#"SET "age" = (t3."age" + 1), "tags" = array_append(t3."tags", 'verified')"#));
        assert!(upd_sql.contains(r#"INSERT INTO "user_friends" ("source_id", "target_id")"#));
        assert!(upd_sql.contains("ON CONFLICT DO NOTHING"));

        // Upsert
        let ups_sql = &compiled.statements[2].sql;
        assert!(ups_sql.contains(r#"ON CONFLICT ("email") DO UPDATE SET "name" = $5 RETURNING *"#));

        // Delete with returning
        let del_sql = &compiled.statements[3].sql;
        assert!(del_sql.contains(r#"DELETE FROM "user" AS t6 WHERE (t6."id" = $3) RETURNING t6.*"#));
    }
}
