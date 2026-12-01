use crate::db::{BoundParam, DbError, bind_json_params, row_to_json};
use crate::ddl::{DdlOptions, UuidV7Mode, generate_ddl_with_options};
use crate::ir::{IrError, IrType, LowerOptions, lower_script};
use crate::schema::{BackLinkKind, Catalog, EntityField, EntityType, ValueType};
use crate::sqlgen::{CompiledProgram, generate_sql};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use tokio::net::TcpListener;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Config as PgConfig, NoTls};

const MAX_COMPILE_CACHE_ENTRIES: usize = 2048;

// ============================================================================
// Server Configuration & State
// ============================================================================

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub db_url: Option<String>,
    pub pool_size: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_owned(),
            port: 8080,
            db_url: None,
            pool_size: 16,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    catalog: Arc<Catalog>,
    pool: Option<Pool>,
    compile_cache: Arc<RwLock<HashMap<(String, bool), Arc<CompiledProgram>>>>,
}

impl AppState {
    pub fn new(catalog: Catalog, pool: Option<Pool>) -> Self {
        Self {
            catalog: Arc::new(catalog),
            pool,
            compile_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn compile_cached(
        &self,
        query: &str,
        apply_policies: bool,
    ) -> Result<Arc<CompiledProgram>, ApiError> {
        let key = (query.to_owned(), apply_policies);
        if let Ok(cache) = self.compile_cache.read()
            && let Some(hit) = cache.get(&key)
        {
            return Ok(Arc::clone(hit));
        }

        let opts = LowerOptions { apply_policies };
        let ir = lower_script(&self.catalog, query, &opts).map_err(ApiError::from_ir)?;
        let compiled = Arc::new(
            generate_sql(&self.catalog, &ir)
                .map_err(|e| ApiError::bad_request("sqlgen_error", e.message, None, None))?,
        );

        if let Ok(mut cache) = self.compile_cache.write() {
            if cache.len() >= MAX_COMPILE_CACHE_ENTRIES {
                cache.clear();
            }
            cache.insert(key, Arc::clone(&compiled));
        }

        Ok(compiled)
    }
}

pub fn create_pool(db_url: &str, pool_size: usize) -> Result<Pool, Box<dyn std::error::Error>> {
    let pg_config: PgConfig = db_url.parse()?;
    let mgr_config = ManagerConfig {
        recycling_method: RecyclingMethod::Fast,
    };
    let mgr = Manager::from_config(pg_config, NoTls, mgr_config);
    let pool = Pool::builder(mgr).max_size(pool_size).build()?;
    Ok(pool)
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/schema", get(schema_handler))
        .route("/migrate", post(migrate_handler))
        .route("/explain", post(explain_handler))
        .route("/query", post(query_handler))
        .with_state(state)
}

pub async fn serve(catalog: Catalog, config: ServerConfig) -> Result<(), Box<dyn std::error::Error>> {
    let pool = match &config.db_url {
        Some(url) => {
            let p = create_pool(url, config.pool_size)?;
            // Verify connectivity eagerly on startup
            let client = p.get().await?;
            let ver: String = client.query_one("SHOW server_version", &[]).await?.get(0);
            println!(
                "Connected to PostgreSQL {ver} (pool max_size={}).",
                config.pool_size
            );
            Some(p)
        }
        None => {
            println!("No database URL configured: /schema and /explain are active; /query and /migrate require --db or DATABASE_URL.");
            None
        }
    };

    let state = AppState::new(catalog, pool);
    let app = build_router(state);

    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    let listener = TcpListener::bind(addr).await?;
    println!("Listening on http://{addr}");
    println!("Endpoints: GET /health, GET /schema, POST /migrate, POST /explain, POST /query");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    println!("\nShutting down server...");
}

// ============================================================================
// Request / Response DTOs
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct QueryRequest {
    pub query: String,
    #[serde(default)]
    pub params: HashMap<String, JsonValue>,
    #[serde(default)]
    pub context: HashMap<String, JsonValue>,
    pub apply_policies: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct QueryResponse {
    pub data: Vec<JsonValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results: Option<Vec<Vec<JsonValue>>>,
}

#[derive(Debug, Deserialize)]
pub struct ExplainRequest {
    pub query: String,
    #[serde(default)]
    pub context: HashMap<String, JsonValue>,
    pub apply_policies: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct ExplainStatementDto {
    pub sql: String,
    pub returns_rows: bool,
}

#[derive(Debug, Serialize)]
pub struct ExplainParamDto {
    pub index: usize,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inferred_type: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ExplainResponse {
    pub statements: Vec<ExplainStatementDto>,
    pub params: Vec<ExplainParamDto>,
}

#[derive(Debug, Serialize)]
pub struct MigrateResponse {
    pub applied: usize,
    pub statements: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub database_connected: bool,
}

// Schema Introspection DTOs (`GET /schema`)

#[derive(Debug, Serialize)]
pub struct SchemaResponse {
    pub schema_name: String,
    pub enums: Vec<SchemaEnumDto>,
    pub structs: Vec<SchemaStructDto>,
    pub types: Vec<SchemaTypeDto>,
}

#[derive(Debug, Serialize)]
pub struct SchemaEnumDto {
    pub name: String,
    pub variants: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct SchemaStructDto {
    pub name: String,
    pub fields: Vec<SchemaStructFieldDto>,
}

#[derive(Debug, Serialize)]
pub struct SchemaStructFieldDto {
    pub name: String,
    pub r#type: String,
    pub nullable: bool,
}

#[derive(Debug, Serialize)]
pub struct SchemaTypeDto {
    pub name: String,
    pub table_name: String,
    pub pk_field: String,
    pub fields: Vec<SchemaFieldDto>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SchemaFieldDto {
    Column {
        name: String,
        column_name: String,
        r#type: String,
        nullable: bool,
        is_id: bool,
        unique: bool,
        has_default: bool,
    },
    SingleLink {
        name: String,
        column_name: String,
        target_type: String,
        nullable: bool,
        unique: bool,
    },
    MultiLink {
        name: String,
        target_type: String,
        join_table: String,
    },
    BackLink {
        name: String,
        target_type: String,
        target_field: String,
        is_list: bool,
        relation: &'static str,
    },
    Computed {
        name: String,
    },
}

// ============================================================================
// Structured API Errors
// ============================================================================

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<usize>,
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    line: Option<usize>,
    column: Option<usize>,
}

impl ApiError {
    fn bad_request(
        code: &'static str,
        message: String,
        line: Option<usize>,
        column: Option<usize>,
    ) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code,
            message,
            line,
            column,
        }
    }

    fn from_ir(err: IrError) -> Self {
        Self::bad_request("query_error", err.message, err.line, err.column)
    }

    fn from_param(err: DbError) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "param_error",
            message: err.to_string(),
            line: None,
            column: None,
        }
    }

    fn from_pg(err: tokio_postgres::Error) -> Self {
        let (status, code) = match err.code() {
            Some(&SqlState::UNIQUE_VIOLATION) => (StatusCode::CONFLICT, "unique_violation"),
            Some(&SqlState::FOREIGN_KEY_VIOLATION) => {
                (StatusCode::CONFLICT, "foreign_key_violation")
            }
            Some(&SqlState::CHECK_VIOLATION) => (StatusCode::CONFLICT, "check_violation"),
            Some(&SqlState::NOT_NULL_VIOLATION) => (StatusCode::BAD_REQUEST, "not_null_violation"),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, "postgres_error"),
        };
        Self {
            status,
            code,
            message: err.to_string(),
            line: None,
            column: None,
        }
    }

    fn service_unavailable(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "database_unavailable",
            message: msg.into(),
            line: None,
            column: None,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            error: self.message,
            code: self.code,
            line: self.line,
            column: self.column,
        };
        (self.status, Json(body)).into_response()
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

async fn health_handler(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        database_connected: state.pool.is_some(),
    })
}

async fn schema_handler(State(state): State<AppState>) -> Json<SchemaResponse> {
    Json(catalog_to_dto(&state.catalog))
}

async fn explain_handler(
    State(state): State<AppState>,
    Json(req): Json<ExplainRequest>,
) -> Result<Json<ExplainResponse>, ApiError> {
    let apply_policies = req.apply_policies.unwrap_or(!req.context.is_empty());
    let compiled = state.compile_cached(&req.query, apply_policies)?;

    Ok(Json(ExplainResponse {
        statements: compiled
            .statements
            .iter()
            .map(|s| ExplainStatementDto {
                sql: s.sql.clone(),
                returns_rows: s.returns_rows,
            })
            .collect(),
        params: compiled
            .params
            .iter()
            .map(|p| ExplainParamDto {
                index: p.index,
                name: p.name.clone(),
                inferred_type: p.inferred_ty.as_ref().map(format_ir_type),
            })
            .collect(),
    }))
}

async fn migrate_handler(
    State(state): State<AppState>,
) -> Result<Json<MigrateResponse>, ApiError> {
    let pool = state
        .pool
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable("no database configured"))?;
    let client = pool
        .get()
        .await
        .map_err(|e| ApiError::service_unavailable(format!("pool error: {e}")))?;

    let uuid_v7_mode = client
        .query_one("SHOW server_version_num", &[])
        .await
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

    let opts = DdlOptions {
        uuid_v7_mode,
        ..Default::default()
    };
    let plan = generate_ddl_with_options(&state.catalog, &opts)
        .map_err(|e| ApiError::bad_request("ddl_error", e.message, None, None))?;

    for stmt in &plan.statements {
        if let Err(err) = client.batch_execute(stmt).await {
            let is_dup_constraint = opts.if_not_exists
                && stmt.starts_with("ALTER TABLE")
                && err.code() == Some(&SqlState::DUPLICATE_OBJECT);
            if !is_dup_constraint {
                return Err(ApiError::from_pg(err));
            }
        }
    }

    Ok(Json(MigrateResponse {
        applied: plan.statements.len(),
        statements: plan.statements,
    }))
}

async fn query_handler(
    State(state): State<AppState>,
    Json(req): Json<QueryRequest>,
) -> Result<Json<QueryResponse>, ApiError> {
    let apply_policies = req.apply_policies.unwrap_or(!req.context.is_empty());
    let compiled = state.compile_cached(&req.query, apply_policies)?;

    // Merge user params and policy context (`ctx.<k>` -> `__ctx_<k>`)
    let mut merged_params = req.params;
    for (k, v) in req.context {
        merged_params.insert(format!("__ctx_{k}"), v);
    }

    let bound = bind_json_params(&compiled.params, &merged_params).map_err(ApiError::from_param)?;
    let param_refs: Vec<&(dyn ToSql + Sync)> = bound.iter().map(BoundParam::as_to_sql).collect();

    let pool = state
        .pool
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable("no database configured"))?;
    let mut client = pool
        .get()
        .await
        .map_err(|e| ApiError::service_unavailable(format!("pool error: {e}")))?;

    if compiled.statements.is_empty() {
        return Ok(Json(QueryResponse {
            data: Vec::new(),
            results: None,
        }));
    }

    if compiled.statements.len() == 1 {
        let stmt_meta = &compiled.statements[0];
        let prepared = client
            .prepare_cached(&stmt_meta.sql)
            .await
            .map_err(ApiError::from_pg)?;

        let data = if stmt_meta.returns_rows {
            let pg_rows = client
                .query(&prepared, &param_refs)
                .await
                .map_err(ApiError::from_pg)?;
            pg_rows
                .iter()
                .map(row_to_json)
                .collect::<Result<Vec<_>, _>>()
                .map_err(ApiError::from_param)?
        } else {
            client
                .execute(&prepared, &param_refs)
                .await
                .map_err(ApiError::from_pg)?;
            Vec::new()
        };

        return Ok(Json(QueryResponse {
            data,
            results: None,
        }));
    }

    // Multi-statement script: execute atomically in a single transaction
    let tx = client.transaction().await.map_err(ApiError::from_pg)?;
    let mut all_results = Vec::with_capacity(compiled.statements.len());

    for stmt_meta in &compiled.statements {
        let prepared = tx
            .prepare_cached(&stmt_meta.sql)
            .await
            .map_err(ApiError::from_pg)?;
        let rows = if stmt_meta.returns_rows {
            let pg_rows = tx
                .query(&prepared, &param_refs)
                .await
                .map_err(ApiError::from_pg)?;
            pg_rows
                .iter()
                .map(row_to_json)
                .collect::<Result<Vec<_>, _>>()
                .map_err(ApiError::from_param)?
        } else {
            tx.execute(&prepared, &param_refs)
                .await
                .map_err(ApiError::from_pg)?;
            Vec::new()
        };
        all_results.push(rows);
    }

    tx.commit().await.map_err(ApiError::from_pg)?;
    let last = all_results.last().cloned().unwrap_or_default();

    Ok(Json(QueryResponse {
        data: last,
        results: Some(all_results),
    }))
}

// ============================================================================
// Schema Introspection Helpers
// ============================================================================

fn catalog_to_dto(catalog: &Catalog) -> SchemaResponse {
    let enums = catalog
        .enums
        .values()
        .map(|e| SchemaEnumDto {
            name: e.name.clone(),
            variants: e.variants.clone(),
        })
        .collect();

    let structs = catalog
        .structs
        .values()
        .map(|s| SchemaStructDto {
            name: s.name.clone(),
            fields: s
                .fields
                .iter()
                .map(|f| SchemaStructFieldDto {
                    name: f.name.clone(),
                    r#type: format_value_type(&f.ty),
                    nullable: f.nullable,
                })
                .collect(),
        })
        .collect();

    let types = catalog.ordered_types().map(entity_to_dto).collect();

    SchemaResponse {
        schema_name: catalog.schema_name.clone(),
        enums,
        structs,
        types,
    }
}

fn entity_to_dto(entity: &EntityType) -> SchemaTypeDto {
    let fields = entity
        .fields
        .iter()
        .map(|f| match f {
            EntityField::Column(c) => SchemaFieldDto::Column {
                name: c.name.clone(),
                column_name: c.column_name.clone(),
                r#type: format_value_type(&c.ty),
                nullable: c.nullable,
                is_id: c.is_id,
                unique: c.unique,
                has_default: c.default.is_some() || c.auto_increment,
            },
            EntityField::SingleLink(l) => SchemaFieldDto::SingleLink {
                name: l.name.clone(),
                column_name: l.column_name.clone(),
                target_type: l.target_type.clone(),
                nullable: l.nullable,
                unique: l.unique,
            },
            EntityField::MultiLink(l) => SchemaFieldDto::MultiLink {
                name: l.name.clone(),
                target_type: l.target_type.clone(),
                join_table: l.join_table.clone(),
            },
            EntityField::BackLink(bl) => SchemaFieldDto::BackLink {
                name: bl.name.clone(),
                target_type: bl.target_type.clone(),
                target_field: bl.target_field.clone(),
                is_list: bl.is_list,
                relation: match bl.kind {
                    BackLinkKind::OneToMany { .. } => "one_to_many",
                    BackLinkKind::OneToOne { .. } => "one_to_one",
                    BackLinkKind::ManyToMany { .. } => "many_to_many",
                },
            },
            EntityField::Computed(c) => SchemaFieldDto::Computed {
                name: c.name.clone(),
            },
        })
        .collect();

    SchemaTypeDto {
        name: entity.name.clone(),
        table_name: entity.table_name.clone(),
        pk_field: entity.pk_field.clone(),
        fields,
    }
}

fn format_value_type(vt: &ValueType) -> String {
    match vt {
        ValueType::Scalar(s) => format!("{s:?}").to_lowercase(),
        ValueType::Enum(name) | ValueType::Struct(name) => name.clone(),
        ValueType::List(inner) => format!("[{}]", format_value_type(inner)),
    }
}

fn format_ir_type(ty: &IrType) -> String {
    match ty {
        IrType::Scalar(s) => format!("{s:?}").to_lowercase(),
        IrType::Enum(n) | IrType::Struct(n) | IrType::Entity(n) => n.clone(),
        IrType::List(inner) => format!("[{}]", format_ir_type(inner)),
        IrType::EntitySet(n) => format!("[{n}]"),
        IrType::Shape => "object".to_owned(),
        IrType::ShapeSet => "[object]".to_owned(),
        IrType::Null => "null".to_owned(),
        IrType::Any => "any".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> AppState {
        let catalog = Catalog::from_source(
            r#"
            enum Role { User, Admin }
            struct Address { city: str, zip: str }
            type User {
                name: str
                email: str @unique
                age: int = 0
                role: Role = Role.User
                address: Address?
                posts: [Post] via Post.author
            }
            type Post {
                title: str
                published: bool = false
                author: User @on_delete(cascade)
                policy read(p, ctx) => p.published || p.author.id == ctx.user_id
            }
        "#,
        )
        .unwrap();
        AppState::new(catalog, None)
    }

    #[tokio::test]
    async fn schema_and_explain_handlers_work_and_cache() {
        let state = test_state();

        // GET /schema
        let Json(schema_dto) = schema_handler(State(state.clone())).await;
        assert_eq!(schema_dto.types.len(), 2);
        assert_eq!(schema_dto.enums.len(), 1);
        assert_eq!(schema_dto.structs.len(), 1);

        // POST /explain with context -> automatically activates policies!
        let mut ctx = HashMap::new();
        ctx.insert("user_id".into(), JsonValue::String("u1".into()));
        let Json(explain) = explain_handler(
            State(state.clone()),
            Json(ExplainRequest {
                query: "from p in Post select { id, title }".into(),
                context: ctx,
                apply_policies: None,
            }),
        )
        .await
        .expect("explain failed");

        assert_eq!(explain.statements.len(), 1);
        assert!(explain.statements[0].sql.contains(r#"(t0."author_id" = $1)"#));
        assert_eq!(explain.params[0].name, "__ctx_user_id");

        // Compile cache should now hold 1 entry
        assert_eq!(state.compile_cache.read().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn query_handler_validates_syntax_and_params() {
        let state = test_state();

        // Syntax error -> 400 Bad Request with line & column
        let err = explain_handler(
            State(state.clone()),
            Json(ExplainRequest {
                query: "from u User select { id }".into(),
                context: HashMap::new(),
                apply_policies: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.line, Some(1));

        // Missing parameter -> 422 Unprocessable Entity (checked before touching DB)
        let err = query_handler(
            State(state),
            Json(QueryRequest {
                query: "from u in User where u.age >= $min select { id }".into(),
                params: HashMap::new(),
                context: HashMap::new(),
                apply_policies: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(err.code, "param_error");
    }
}
