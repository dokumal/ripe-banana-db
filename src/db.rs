use crate::ddl::{DdlError, DdlOptions, DdlPlan, UuidV7Mode, generate_ddl_with_options};
use crate::ir::{IrError, IrParam, IrType, LowerOptions, lower_query, lower_script};
use crate::schema::{Catalog, ScalarType, SchemaError};
use crate::sqlgen::{CompiledProgram, SqlGenError, generate_sql};
use postgres::error::SqlState;
use postgres::types::{ToSql, Type};
use postgres::{Client, NoTls, Row};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use uuid::Uuid;

// ============================================================================
// Errors
// ============================================================================

#[derive(Debug)]
pub enum DbError {
    Io(std::io::Error),
    Schema(SchemaError),
    Ddl(DdlError),
    Ir(IrError),
    SqlGen(SqlGenError),
    Postgres(postgres::Error),
    Param(String),
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::Io(e) => write!(f, "io error: {e}"),
            DbError::Schema(e) => write!(f, "{e}"),
            DbError::Ddl(e) => write!(f, "{e}"),
            DbError::Ir(e) => write!(f, "{e}"),
            DbError::SqlGen(e) => write!(f, "{e}"),
            DbError::Postgres(e) => write!(f, "postgres error: {e}"),
            DbError::Param(msg) => write!(f, "parameter error: {msg}"),
        }
    }
}

impl std::error::Error for DbError {}

impl From<std::io::Error> for DbError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<SchemaError> for DbError {
    fn from(e: SchemaError) -> Self {
        Self::Schema(e)
    }
}
impl From<DdlError> for DbError {
    fn from(e: DdlError) -> Self {
        Self::Ddl(e)
    }
}
impl From<IrError> for DbError {
    fn from(e: IrError) -> Self {
        Self::Ir(e)
    }
}
impl From<SqlGenError> for DbError {
    fn from(e: SqlGenError) -> Self {
        Self::SqlGen(e)
    }
}
impl From<postgres::Error> for DbError {
    fn from(e: postgres::Error) -> Self {
        Self::Postgres(e)
    }
}

// ============================================================================
// Typed Parameters
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub enum ParamValue {
    Null,
    Bool(bool),
    Int(i64),
    Int32(i32),
    Float(f64),
    Str(String),
    Uuid(Uuid),
    Json(JsonValue),
    StrList(Vec<String>),
    IntList(Vec<i64>),
}

impl ParamValue {
    /// Converts a JSON value into a typed `ParamValue`, using the IR's inferred type hint when available.
    pub fn from_json(value: &JsonValue, hint: Option<&IrType>) -> Result<Self, DbError> {
        if value.is_null() {
            return Ok(ParamValue::Null);
        }

        if let Some(ty) = hint {
            match ty {
                IrType::Scalar(ScalarType::Uuid) => {
                    let s = value.as_str().ok_or_else(|| {
                        DbError::Param(format!("expected UUID string, got {value}"))
                    })?;
                    let u = Uuid::parse_str(s)
                        .map_err(|e| DbError::Param(format!("invalid UUID `{s}`: {e}")))?;
                    return Ok(ParamValue::Uuid(u));
                }
                IrType::Scalar(ScalarType::Int32) => {
                    let v = value
                        .as_i64()
                        .ok_or_else(|| DbError::Param(format!("expected int32, got {value}")))?;
                    let v32 = i32::try_from(v)
                        .map_err(|_| DbError::Param(format!("int32 overflow: {v}")))?;
                    return Ok(ParamValue::Int32(v32));
                }
                IrType::Scalar(ScalarType::Int) => {
                    let v = value
                        .as_i64()
                        .ok_or_else(|| DbError::Param(format!("expected int64, got {value}")))?;
                    return Ok(ParamValue::Int(v));
                }
                IrType::Scalar(ScalarType::Float) => {
                    let v = value
                        .as_f64()
                        .ok_or_else(|| DbError::Param(format!("expected float, got {value}")))?;
                    return Ok(ParamValue::Float(v));
                }
                IrType::Scalar(ScalarType::Bool) => {
                    let v = value
                        .as_bool()
                        .ok_or_else(|| DbError::Param(format!("expected bool, got {value}")))?;
                    return Ok(ParamValue::Bool(v));
                }
                IrType::Scalar(ScalarType::Str) | IrType::Enum(_) => {
                    let s = value
                        .as_str()
                        .ok_or_else(|| DbError::Param(format!("expected string, got {value}")))?;
                    return Ok(ParamValue::Str(s.to_owned()));
                }
                IrType::Scalar(ScalarType::Json) | IrType::Struct(_) => {
                    return Ok(ParamValue::Json(value.clone()));
                }
                IrType::List(inner) => {
                    let arr = value
                        .as_array()
                        .ok_or_else(|| DbError::Param(format!("expected array, got {value}")))?;
                    match inner.as_ref() {
                        IrType::Scalar(ScalarType::Str) | IrType::Enum(_) => {
                            let items = arr
                                .iter()
                                .map(|v| {
                                    v.as_str().map(ToOwned::to_owned).ok_or_else(|| {
                                        DbError::Param(format!("expected string in array, got {v}"))
                                    })
                                })
                                .collect::<Result<Vec<_>, _>>()?;
                            return Ok(ParamValue::StrList(items));
                        }
                        IrType::Scalar(ScalarType::Int) => {
                            let items = arr
                                .iter()
                                .map(|v| {
                                    v.as_i64().ok_or_else(|| {
                                        DbError::Param(format!("expected int in array, got {v}"))
                                    })
                                })
                                .collect::<Result<Vec<_>, _>>()?;
                            return Ok(ParamValue::IntList(items));
                        }
                        _ => return Ok(ParamValue::Json(value.clone())),
                    }
                }
                _ => {}
            }
        }

        // Fallback conversion without type hint
        match value {
            JsonValue::Null => Ok(ParamValue::Null),
            JsonValue::Bool(b) => Ok(ParamValue::Bool(*b)),
            JsonValue::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Ok(ParamValue::Int(i))
                } else if let Some(f) = n.as_f64() {
                    Ok(ParamValue::Float(f))
                } else {
                    Err(DbError::Param(format!("unsupported number {n}")))
                }
            }
            JsonValue::String(s) => {
                if let Ok(u) = Uuid::parse_str(s) {
                    Ok(ParamValue::Uuid(u))
                } else {
                    Ok(ParamValue::Str(s.clone()))
                }
            }
            JsonValue::Array(arr) => {
                if arr.iter().all(|v| v.is_string()) {
                    Ok(ParamValue::StrList(
                        arr.iter()
                            .map(|v| v.as_str().unwrap().to_owned())
                            .collect(),
                    ))
                } else if arr.iter().all(|v| v.is_i64()) {
                    Ok(ParamValue::IntList(
                        arr.iter().map(|v| v.as_i64().unwrap()).collect(),
                    ))
                } else {
                    Ok(ParamValue::Json(value.clone()))
                }
            }
            JsonValue::Object(_) => Ok(ParamValue::Json(value.clone())),
        }
    }
}

/// Owned, typed parameter slot ready to be borrowed as `&(dyn ToSql + Sync)`.
pub enum BoundParam {
    Bool(Option<bool>),
    Int(Option<i64>),
    Int32(Option<i32>),
    Float(Option<f64>),
    Str(Option<String>),
    Uuid(Option<Uuid>),
    Json(Option<JsonValue>),
    StrList(Option<Vec<String>>),
    IntList(Option<Vec<i64>>),
}

impl BoundParam {
    pub fn from_value(val: &ParamValue, hint: Option<&IrType>) -> Result<Self, DbError> {
        match val {
            ParamValue::Null => Ok(match hint {
                Some(IrType::Scalar(ScalarType::Uuid)) => BoundParam::Uuid(None),
                Some(IrType::Scalar(ScalarType::Int)) => BoundParam::Int(None),
                Some(IrType::Scalar(ScalarType::Int32)) => BoundParam::Int32(None),
                Some(IrType::Scalar(ScalarType::Float)) => BoundParam::Float(None),
                Some(IrType::Scalar(ScalarType::Bool)) => BoundParam::Bool(None),
                Some(IrType::Scalar(ScalarType::Json)) | Some(IrType::Struct(_)) => {
                    BoundParam::Json(None)
                }
                _ => BoundParam::Str(None),
            }),
            ParamValue::Bool(b) => Ok(BoundParam::Bool(Some(*b))),
            ParamValue::Int(i) => Ok(BoundParam::Int(Some(*i))),
            ParamValue::Int32(i) => Ok(BoundParam::Int32(Some(*i))),
            ParamValue::Float(f) => Ok(BoundParam::Float(Some(*f))),
            ParamValue::Str(s) => {
                if matches!(hint, Some(IrType::Scalar(ScalarType::Uuid))) {
                    let u = Uuid::parse_str(s)
                        .map_err(|e| DbError::Param(format!("invalid UUID `{s}`: {e}")))?;
                    Ok(BoundParam::Uuid(Some(u)))
                } else {
                    Ok(BoundParam::Str(Some(s.clone())))
                }
            }
            ParamValue::Uuid(u) => Ok(BoundParam::Uuid(Some(*u))),
            ParamValue::Json(v) => Ok(BoundParam::Json(Some(v.clone()))),
            ParamValue::StrList(v) => Ok(BoundParam::StrList(Some(v.clone()))),
            ParamValue::IntList(v) => Ok(BoundParam::IntList(Some(v.clone()))),
        }
    }

    pub fn as_to_sql(&self) -> &(dyn ToSql + Sync) {
        match self {
            BoundParam::Bool(v) => v,
            BoundParam::Int(v) => v,
            BoundParam::Int32(v) => v,
            BoundParam::Float(v) => v,
            BoundParam::Str(v) => v,
            BoundParam::Uuid(v) => v,
            BoundParam::Json(v) => v,
            BoundParam::StrList(v) => v,
            BoundParam::IntList(v) => v,
        }
    }
}

// ============================================================================
// Database Client Wrapper
// ============================================================================

pub struct Database {
    client: Client,
    catalog: Catalog,
    lower_options: LowerOptions,
}

impl Database {
    pub fn connect(conn_str: &str, catalog: Catalog) -> Result<Self, DbError> {
        let client = Client::connect(conn_str, NoTls)?;
        Ok(Self {
            client,
            catalog,
            lower_options: LowerOptions::default(),
        })
    }

    pub fn from_schema_file(conn_str: &str, path: &Path) -> Result<Self, DbError> {
        let source = std::fs::read_to_string(path)?;
        let catalog = Catalog::from_source(&source)?;
        Self::connect(conn_str, catalog)
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn lower_options(&self) -> &LowerOptions {
        &self.lower_options
    }

    pub fn set_apply_policies(&mut self, enabled: bool) {
        self.lower_options.apply_policies = enabled;
    }

    /// Auto-detects PostgreSQL version so `uuidv7()` is used on PG 18+ and `gen_random_uuid()` on PG 13–17.
    pub fn detect_ddl_options(&mut self) -> DdlOptions {
        let uuid_v7_mode = self
            .client
            .query_one("SHOW server_version_num", &[])
            .ok()
            .and_then(|row| row.try_get::<_, String>(0).ok())
            .and_then(|s| s.parse::<u32>().ok())
            .map(|ver| {
                if ver >= 180_000 {
                    UuidV7Mode::Native
                } else {
                    UuidV7Mode::GenRandomUuid
                }
            })
            .unwrap_or(UuidV7Mode::GenRandomUuid);

        DdlOptions {
            uuid_v7_mode,
            ..Default::default()
        }
    }

    /// Generates and applies the schema DDL idempotently to the connected Postgres instance.
    pub fn apply_ddl(&mut self, options: &DdlOptions) -> Result<DdlPlan, DbError> {
        let plan = generate_ddl_with_options(&self.catalog, options)?;
        for stmt in &plan.statements {
            if let Err(err) = self.client.batch_execute(stmt) {
                // Make `ALTER TABLE ... ADD CONSTRAINT` idempotent when `if_not_exists` is set
                let is_dup_constraint = options.if_not_exists
                    && stmt.starts_with("ALTER TABLE")
                    && err.code() == Some(&SqlState::DUPLICATE_OBJECT);
                if !is_dup_constraint {
                    return Err(DbError::Postgres(err));
                }
            }
        }
        Ok(plan)
    }

    /// Compiles a single EdgeQL (Variant 2) query without executing it.
    pub fn compile_query(&self, query_src: &str) -> Result<CompiledProgram, DbError> {
        let ir = lower_query(&self.catalog, query_src, &self.lower_options)?;
        Ok(generate_sql(&self.catalog, &ir)?)
    }

    /// Compiles and executes a single EdgeQL (Variant 2) statement against Postgres.
    pub fn execute_query(
        &mut self,
        query_src: &str,
        params: &HashMap<String, ParamValue>,
    ) -> Result<Vec<JsonValue>, DbError> {
        let compiled = self.compile_query(query_src)?;
        let bound = bind_params(&compiled.params, params)?;
        let param_refs: Vec<&(dyn ToSql + Sync)> = bound.iter().map(BoundParam::as_to_sql).collect();

        let Some(stmt) = compiled.statements.first() else {
            return Ok(Vec::new());
        };
        execute_compiled_stmt(&mut self.client, &stmt.sql, stmt.returns_rows, &param_refs)
    }

    /// Compiles and executes an EdgeQL script (e.g. `let` + multiple statements) inside one transaction.
    pub fn execute_script(
        &mut self,
        script_src: &str,
        params: &HashMap<String, ParamValue>,
    ) -> Result<Vec<Vec<JsonValue>>, DbError> {
        let ir = lower_script(&self.catalog, script_src, &self.lower_options)?;
        let compiled = generate_sql(&self.catalog, &ir)?;
        let bound = bind_params(&compiled.params, params)?;
        let param_refs: Vec<&(dyn ToSql + Sync)> = bound.iter().map(BoundParam::as_to_sql).collect();

        let mut tx = self.client.transaction()?;
        let mut results = Vec::with_capacity(compiled.statements.len());
        for stmt in &compiled.statements {
            let rows = if stmt.returns_rows {
                let pg_rows = tx.query(&stmt.sql, &param_refs)?;
                pg_rows
                    .iter()
                    .map(row_to_json)
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                tx.execute(&stmt.sql, &param_refs)?;
                Vec::new()
            };
            results.push(rows);
        }
        tx.commit()?;
        Ok(results)
    }
}

pub fn bind_params(
    ir_params: &[IrParam],
    values: &HashMap<String, ParamValue>,
) -> Result<Vec<BoundParam>, DbError> {
    let mut bound = Vec::with_capacity(ir_params.len());
    for p in ir_params {
        let val = values.get(&p.name).ok_or_else(|| {
            DbError::Param(format!(
                "missing required parameter `${}` (slot ${})",
                p.name, p.index
            ))
        })?;
        bound.push(BoundParam::from_value(val, p.inferred_ty.as_ref())?);
    }
    Ok(bound)
}

pub fn bind_json_params(
    ir_params: &[IrParam],
    values: &HashMap<String, JsonValue>,
) -> Result<Vec<BoundParam>, DbError> {
    let mut bound = Vec::with_capacity(ir_params.len());
    for p in ir_params {
        let json_val = values.get(&p.name).ok_or_else(|| {
            DbError::Param(format!(
                "missing required parameter `${}` (slot ${})",
                p.name, p.index
            ))
        })?;
        let pv = ParamValue::from_json(json_val, p.inferred_ty.as_ref())?;
        bound.push(BoundParam::from_value(&pv, p.inferred_ty.as_ref())?);
    }
    Ok(bound)
}

fn execute_compiled_stmt(
    client: &mut Client,
    sql: &str,
    returns_rows: bool,
    params: &[&(dyn ToSql + Sync)],
) -> Result<Vec<JsonValue>, DbError> {
    if !returns_rows {
        client.execute(sql, params)?;
        return Ok(Vec::new());
    }
    let rows = client.query(sql, params)?;
    rows.iter().map(row_to_json).collect()
}

pub fn row_to_json(row: &Row) -> Result<JsonValue, DbError> {
    if row.is_empty() {
        return Ok(JsonValue::Null);
    }
    let col_ty = row.columns()[0].type_();
    let val = match *col_ty {
        Type::JSONB | Type::JSON => row
            .try_get::<_, Option<JsonValue>>(0)?
            .unwrap_or(JsonValue::Null),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => row
            .try_get::<_, Option<String>>(0)?
            .map(JsonValue::String)
            .unwrap_or(JsonValue::Null),
        Type::INT8 => row
            .try_get::<_, Option<i64>>(0)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null),
        Type::INT4 => row
            .try_get::<_, Option<i32>>(0)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null),
        Type::INT2 => row
            .try_get::<_, Option<i16>>(0)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null),
        Type::FLOAT8 => row
            .try_get::<_, Option<f64>>(0)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null),
        Type::FLOAT4 => row
            .try_get::<_, Option<f32>>(0)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null),
        Type::BOOL => row
            .try_get::<_, Option<bool>>(0)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null),
        Type::UUID => row
            .try_get::<_, Option<Uuid>>(0)?
            .map(|u| JsonValue::String(u.to_string()))
            .unwrap_or(JsonValue::Null),
        Type::TEXT_ARRAY => row
            .try_get::<_, Option<Vec<String>>>(0)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null),
        Type::INT8_ARRAY => row
            .try_get::<_, Option<Vec<i64>>>(0)?
            .map(JsonValue::from)
            .unwrap_or(JsonValue::Null),
        _ => {
            return Err(DbError::Param(format!(
                "unsupported result column type `{col_ty}`"
            )));
        }
    };
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_json_params_with_type_hints() {
        let raw_uuid = JsonValue::String("550e8400-e29b-41d4-a716-446655440000".into());
        let p = ParamValue::from_json(&raw_uuid, Some(&IrType::Scalar(ScalarType::Uuid))).unwrap();
        assert!(matches!(p, ParamValue::Uuid(_)));

        let raw_int = JsonValue::from(42);
        let p = ParamValue::from_json(&raw_int, Some(&IrType::Scalar(ScalarType::Int32))).unwrap();
        assert_eq!(p, ParamValue::Int32(42));

        let raw_tags = serde_json::json!(["rust", "postgres"]);
        let p = ParamValue::from_json(
            &raw_tags,
            Some(&IrType::List(Box::new(IrType::Scalar(ScalarType::Str)))),
        )
        .unwrap();
        assert_eq!(p, ParamValue::StrList(vec!["rust".into(), "postgres".into()]));
    }

    #[test]
    fn binds_params_in_slot_order_and_reports_missing() {
        let ir_params = vec![
            IrParam {
                index: 1,
                name: "me".into(),
                inferred_ty: Some(IrType::Scalar(ScalarType::Uuid)),
            },
            IrParam {
                index: 2,
                name: "min_age".into(),
                inferred_ty: Some(IrType::Scalar(ScalarType::Int)),
            },
        ];

        let mut map = HashMap::new();
        map.insert(
            "me".into(),
            ParamValue::Str("550e8400-e29b-41d4-a716-446655440000".into()),
        );
        let err = bind_params(&ir_params, &map).err().expect("should fail");
        assert!(err.to_string().contains("$min_age"));

        map.insert("min_age".into(), ParamValue::Int(18));
        let bound = bind_params(&ir_params, &map).expect("bind should succeed");
        assert_eq!(bound.len(), 2);
        assert!(matches!(bound[0], BoundParam::Uuid(Some(_))));
        assert!(matches!(bound[1], BoundParam::Int(Some(18))));
    }
}
