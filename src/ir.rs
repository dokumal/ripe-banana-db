use crate::ast::{
    self, BinaryOp, Expr, Literal, OrderItem, RecurseClause, SelectClause, Shape, ShapeField,
    SortDir, Spanned, Statement, TypeRef, UnaryOp,
};
use crate::lexer::{Span, line_col};
use crate::parser::{ParseError, parse_query, parse_script};
use crate::schema::{
    BackLinkKind, Catalog, EntityField, EntityType, MultiLinkField, PolicyAction, ScalarType,
    SingleLinkField, ValueType,
};
use std::collections::{BTreeMap, HashMap};
use std::fmt;

// ============================================================================
// Errors & Options
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrError {
    pub message: String,
    pub span: Option<Span>,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

impl IrError {
    pub fn new(message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            message: message.into(),
            span,
            line: None,
            column: None,
        }
    }

    pub fn with_source(mut self, source: &str) -> Self {
        if let Some(span) = &self.span {
            let (line, col) = line_col(source, span.start);
            self.line = Some(line);
            self.column = Some(col);
        }
        self
    }
}

impl fmt::Display for IrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.line, self.column) {
            (Some(line), Some(col)) => write!(f, "ir error at {line}:{col}: {}", self.message),
            _ => write!(f, "ir error: {}", self.message),
        }
    }
}

impl std::error::Error for IrError {}

impl From<ParseError> for IrError {
    fn from(err: ParseError) -> Self {
        Self {
            message: err.message,
            span: Some(err.span),
            line: Some(err.line),
            column: Some(err.column),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LowerOptions {
    /// When true, matching SDL `policy` rules are automatically injected into query/mutation filters.
    pub apply_policies: bool,
}

// ============================================================================
// IR Type System
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrType {
    Scalar(ScalarType),
    Enum(String),
    Struct(String),
    List(Box<IrType>),
    Entity(String),
    EntitySet(String),
    Shape,
    ShapeSet,
    Null,
    /// Parameter or empty list whose concrete type is inferred from context.
    Any,
}

impl IrType {
    pub fn from_value_type(vt: &ValueType) -> Self {
        match vt {
            ValueType::Scalar(s) => IrType::Scalar(*s),
            ValueType::Enum(e) => IrType::Enum(e.clone()),
            ValueType::Struct(s) => IrType::Struct(s.clone()),
            ValueType::List(inner) => IrType::List(Box::new(Self::from_value_type(inner))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypedExpr {
    pub expr: IrExpr,
    pub ty: IrType,
    pub nullable: bool,
}

impl TypedExpr {
    pub fn new(expr: IrExpr, ty: IrType, nullable: bool) -> Self {
        Self { expr, ty, nullable }
    }
}

// ============================================================================
// IR Nodes
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrParam {
    /// 1-based Postgres parameter index (`$1`, `$2`, ...).
    pub index: usize,
    pub name: String,
    pub inferred_ty: Option<IrType>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrProgram {
    pub params: Vec<IrParam>,
    pub statements: Vec<IrStatement>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrStatement {
    Query(IrQuery),
    Insert(IrInsert),
    Update(IrUpdate),
    Upsert(IrUpsert),
    Delete(IrDelete),
    Expr(TypedExpr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrJoin {
    pub alias: String,
    pub target_table: String,
    pub join_kind: JoinKind,
    pub left_alias: String,
    pub left_column: String,
    pub right_column: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrSource {
    /// Root entity table: `from u in User`.
    Table {
        entity: String,
        table: String,
    },
    /// Owning single-link navigation (used for nested shape projections like `author: { name }`).
    SingleLink {
        parent_alias: String,
        fk_column: String,
        target_entity: String,
        target_table: String,
        target_pk_column: String,
    },
    /// 1:1 inverse link (`via` pointing to a `@unique` single link).
    BackLinkOneToOne {
        parent_alias: String,
        parent_pk_column: String,
        target_entity: String,
        target_table: String,
        fk_column: String,
    },
    /// 1:n inverse link (`posts: [Post] via Post.author`).
    BackLinkOneToMany {
        parent_alias: String,
        parent_pk_column: String,
        target_entity: String,
        target_table: String,
        fk_column: String,
    },
    /// n:m link (either forward `u.friends` or reverse `Category.posts via Post.categories`).
    ManyToMany {
        parent_alias: String,
        parent_pk_column: String,
        target_entity: String,
        target_table: String,
        target_pk_column: String,
        join_table: String,
        join_alias: String,
        self_join_column: String,
        target_join_column: String,
    },
}

impl IrSource {
    pub fn entity_name(&self) -> &str {
        match self {
            IrSource::Table { entity, .. } => entity,
            IrSource::SingleLink { target_entity, .. }
            | IrSource::BackLinkOneToOne { target_entity, .. }
            | IrSource::BackLinkOneToMany { target_entity, .. }
            | IrSource::ManyToMany { target_entity, .. } => target_entity,
        }
    }

    pub fn table_name(&self) -> &str {
        match self {
            IrSource::Table { table, .. } => table,
            IrSource::SingleLink { target_table, .. }
            | IrSource::BackLinkOneToOne { target_table, .. }
            | IrSource::BackLinkOneToMany { target_table, .. }
            | IrSource::ManyToMany { target_table, .. } => target_table,
        }
    }

    pub fn is_single_row(&self) -> bool {
        matches!(
            self,
            IrSource::SingleLink { .. } | IrSource::BackLinkOneToOne { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrRecurseStep {
    /// Self-referential 1:n backlink (e.g. `Comment.replies via Comment.parent`).
    BackLinkOneToMany { fk_column: String, pk_column: String },
    /// Self-referential single-link (e.g. `Category.parent`).
    SingleLink { fk_column: String, pk_column: String },
    /// Self-referential n:m link (e.g. `User.friends`).
    ManyToMany {
        join_table: String,
        self_join_column: String,
        target_join_column: String,
        pk_column: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrRecurse {
    pub step: IrRecurseStep,
    pub max_depth: Option<Box<TypedExpr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrOrderItem {
    pub expr: TypedExpr,
    pub direction: SortDir,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrQuery {
    pub alias: String,
    pub distinct: bool,
    pub source: IrSource,
    pub joins: Vec<IrJoin>,
    pub filters: Vec<TypedExpr>,
    pub recurse: Option<IrRecurse>,
    pub group_by: Vec<TypedExpr>,
    pub order_by: Vec<IrOrderItem>,
    pub limit: Option<Box<TypedExpr>>,
    pub offset: Option<Box<TypedExpr>>,
    pub select: IrSelect,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrSelect {
    /// Selects the entity's primary key (e.g. for subqueries or `.first!`).
    EntityId { alias: String, pk_column: String },
    /// Selects a JSONB object shape (`select { ... }`).
    Shape(IrShape),
    /// Selects a single scalar/value expression (`select u.name`).
    Expr(Box<TypedExpr>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrShape {
    pub fields: Vec<IrShapeField>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrShapeField {
    pub key: String,
    pub value: IrShapeValue,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrShapeValue {
    /// Regular expression (column, computed expr, aggregate, optional chain, etc.).
    Expr(TypedExpr),
    /// Nested single-object subquery (returns JSONB object or NULL).
    SingleObject(Box<IrQuery>),
    /// Nested multi-object subquery (returns JSONB array, never NULL).
    MultiObject(Box<IrQuery>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFunc {
    Count,
    Sum,
    Avg,
    Min,
    Max,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrExpr {
    Literal(Literal),
    /// Enum variant literal (stored as text in Postgres).
    EnumLiteral {
        enum_name: String,
        variant: String,
    },
    /// Positional Postgres parameter (`$1`, `$2`, ...).
    Param {
        index: usize,
        name: String,
    },
    /// Reference to a physical column on a bound SQL table alias.
    Column {
        alias: String,
        column: String,
    },
    /// Reference to an entity's primary key (for entity equality / `in` checks).
    EntityRef {
        alias: String,
        pk_column: String,
        entity: String,
    },
    /// JSONB field extraction on a struct column (`u.address?.city`).
    JsonField {
        target: Box<TypedExpr>,
        field: String,
    },
    List(Vec<TypedExpr>),
    Object(Vec<(String, TypedExpr)>),
    Unary {
        op: UnaryOp,
        expr: Box<TypedExpr>,
    },
    Binary {
        left: Box<TypedExpr>,
        op: BinaryOp,
        right: Box<TypedExpr>,
    },
    /// `"rust" in u.tags` -> Postgres `array @> ARRAY[element]`.
    ArrayContains {
        array: Box<TypedExpr>,
        element: Box<TypedExpr>,
    },
    /// `u.role in [Role.Admin, Role.Mod]` -> Postgres `expr IN (...)`.
    InList {
        expr: Box<TypedExpr>,
        list: Vec<TypedExpr>,
    },
    /// `c.author in u.friends` -> Postgres `EXISTS (SELECT 1 FROM ... WHERE id = entity_id)`.
    EntityInSet {
        entity_id: Box<TypedExpr>,
        set: Box<IrQuery>,
    },
    /// `.any(...)`, `.none(...)`, `.all(...)`, `.exists()`.
    Exists {
        query: Box<IrQuery>,
        negated: bool,
    },
    /// Aggregate over an entity set subquery (e.g. `p.comments.count()`).
    AggregateSubquery {
        func: AggFunc,
        query: Box<IrQuery>,
        arg: Option<Box<TypedExpr>>,
    },
    /// Aggregate over grouped rows inside `group by` (e.g. `p.items.sum(x => x.views)`).
    GroupAggregate {
        func: AggFunc,
        arg: Option<Box<TypedExpr>>,
    },
    /// Scalar / single-row subquery (e.g. `(from u in User where ...).first!`).
    ScalarSubquery(Box<IrQuery>),
    /// Embedded multi-row subquery returning JSONB array.
    QuerySubquery(Box<IrQuery>),
    /// Array helpers (`tags.append(x)`, `tags.remove(x)`, `tags.len()`).
    ArrayAppend {
        array: Box<TypedExpr>,
        element: Box<TypedExpr>,
    },
    ArrayRemove {
        array: Box<TypedExpr>,
        element: Box<TypedExpr>,
    },
    ArrayLen(Box<TypedExpr>),
    /// Indexing into a Postgres array (0-based in EdgeQL -> 1-based in Postgres).
    ArrayIndex {
        array: Box<TypedExpr>,
        index: Box<TypedExpr>,
    },
    Cast {
        expr: Box<TypedExpr>,
        pg_type: String,
    },
    FunctionCall {
        name: String,
        args: Vec<TypedExpr>,
    },
}

// ============================================================================
// Mutation IR Nodes
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct IrColumnAssign {
    pub column: String,
    pub value: TypedExpr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiLinkMutOp {
    Set,
    Add,
    Remove,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrMultiLinkMut {
    pub join_table: String,
    pub source_column: String,
    pub target_column: String,
    pub op: MultiLinkMutOp,
    pub targets: IrQuery,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrInsert {
    pub entity: String,
    pub table: String,
    pub pk_column: String,
    pub returning_alias: String,
    pub columns: Vec<IrColumnAssign>,
    pub multi_links: Vec<IrMultiLinkMut>,
    pub returning: Option<IrSelect>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrUpdate {
    pub entity: String,
    pub table: String,
    pub pk_column: String,
    pub alias: String,
    pub joins: Vec<IrJoin>,
    pub filters: Vec<TypedExpr>,
    pub columns: Vec<IrColumnAssign>,
    pub multi_links: Vec<IrMultiLinkMut>,
    pub returning: Option<IrSelect>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrUpsert {
    pub entity: String,
    pub table: String,
    pub pk_column: String,
    pub returning_alias: String,
    pub columns: Vec<IrColumnAssign>,
    pub conflict_columns: Vec<String>,
    pub update_columns: Vec<IrColumnAssign>,
    pub returning: Option<IrSelect>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrDelete {
    pub entity: String,
    pub table: String,
    pub alias: String,
    pub joins: Vec<IrJoin>,
    pub filters: Vec<TypedExpr>,
    pub returning: Option<IrSelect>,
}

// ============================================================================
// Lowering Entry Points
// ============================================================================

pub fn lower_query(
    catalog: &Catalog,
    source: &str,
    options: &LowerOptions,
) -> Result<IrProgram, IrError> {
    let stmt = parse_query(source)?;
    lower_statements(catalog, &[stmt], options).map_err(|e| e.with_source(source))
}

pub fn lower_script(
    catalog: &Catalog,
    source: &str,
    options: &LowerOptions,
) -> Result<IrProgram, IrError> {
    let stmts = parse_script(source)?;
    lower_statements(catalog, &stmts, options).map_err(|e| e.with_source(source))
}

pub fn lower_statements(
    catalog: &Catalog,
    stmts: &[Statement],
    options: &LowerOptions,
) -> Result<IrProgram, IrError> {
    let mut lowerer = Lowerer::new(catalog, options.clone());
    let mut ir_stmts = Vec::new();
    for stmt in stmts {
        if let Some(ir_stmt) = lowerer.lower_statement(stmt)? {
            ir_stmts.push(ir_stmt);
        }
    }
    Ok(IrProgram {
        params: lowerer.params,
        statements: ir_stmts,
    })
}

// ============================================================================
// Lowerer Implementation
// ============================================================================

#[derive(Debug, Clone)]
enum Binding {
    EntityRow {
        entity: String,
        alias: String,
        nullable: bool,
    },
    GroupRow {
        key_expr: TypedExpr,
        item_entity: String,
        item_alias: String,
    },
    /// Bound `ctx` parameter inside an SDL access policy (`policy read(p, ctx) => ...`).
    PolicyCtx,
    /// Local `let` binding (either scalar/subquery expression or entity set query).
    LetExpr(TypedExpr),
    LetQuery(Box<IrQuery>),
}

struct QueryFrame {
    joins: Vec<IrJoin>,
    /// Deduplicates single-link joins within a query: `(left_alias, fk_column) -> right_alias`.
    join_cache: HashMap<(String, String), String>,
}

impl QueryFrame {
    fn new() -> Self {
        Self {
            joins: Vec::new(),
            join_cache: HashMap::new(),
        }
    }
}

struct Lowerer<'a> {
    catalog: &'a Catalog,
    options: LowerOptions,
    alias_counter: usize,
    params: Vec<IrParam>,
    param_map: BTreeMap<String, usize>,
    scopes: Vec<HashMap<String, Binding>>,
    frames: Vec<QueryFrame>,
    /// Guards against infinite recursion when inlining computed fields.
    inlining_computed: Vec<(String, String)>,
}

impl<'a> Lowerer<'a> {
    fn new(catalog: &'a Catalog, options: LowerOptions) -> Self {
        Self {
            catalog,
            options,
            alias_counter: 0,
            params: Vec::new(),
            param_map: BTreeMap::new(),
            scopes: vec![HashMap::new()],
            frames: Vec::new(),
            inlining_computed: Vec::new(),
        }
    }

    fn fresh_alias(&mut self, prefix: &str) -> String {
        let id = self.alias_counter;
        self.alias_counter += 1;
        format!("{prefix}{id}")
    }

    fn intern_param(&mut self, name: &str, hint: Option<IrType>) -> IrExpr {
        if let Some(&idx) = self.param_map.get(name) {
            if let Some(ty) = hint
                && self.params[idx - 1].inferred_ty.is_none()
            {
                self.params[idx - 1].inferred_ty = Some(ty);
            }
            return IrExpr::Param {
                index: idx,
                name: name.to_owned(),
            };
        }
        let idx = self.params.len() + 1;
        self.param_map.insert(name.to_owned(), idx);
        self.params.push(IrParam {
            index: idx,
            name: name.to_owned(),
            inferred_ty: hint,
        });
        IrExpr::Param {
            index: idx,
            name: name.to_owned(),
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn bind(&mut self, name: String, binding: Binding) {
        self.scopes
            .last_mut()
            .expect("root scope always exists")
            .insert(name, binding);
    }

    fn lookup(&self, name: &str) -> Option<&Binding> {
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
                return Some(b);
            }
        }
        None
    }

    fn get_entity(&self, name: &str, span: Option<Span>) -> Result<&'a EntityType, IrError> {
        self.catalog
            .get_type(name)
            .ok_or_else(|| IrError::new(format!("unknown entity type `{name}`"), span))
    }

    fn add_join(
        &mut self,
        left_alias: &str,
        fk_column: &str,
        target_table: &str,
        right_pk_column: &str,
        join_kind: JoinKind,
    ) -> String {
        let key = (left_alias.to_owned(), fk_column.to_owned());
        if let Some(frame) = self.frames.last_mut() {
            if let Some(existing) = frame.join_cache.get(&key) {
                return existing.clone();
            }
        }
        let right_alias = self.fresh_alias("t");
        if let Some(frame) = self.frames.last_mut() {
            frame.join_cache.insert(key, right_alias.clone());
            frame.joins.push(IrJoin {
                alias: right_alias.clone(),
                target_table: target_table.to_owned(),
                join_kind,
                left_alias: left_alias.to_owned(),
                left_column: fk_column.to_owned(),
                right_column: right_pk_column.to_owned(),
            });
        }
        right_alias
    }

    // ========================================================================
    // Statement Lowering
    // ========================================================================

    fn lower_statement(&mut self, stmt: &Statement) -> Result<Option<IrStatement>, IrError> {
        match stmt {
            Statement::Let { name, value, .. } => {
                if let Expr::Query(q) = &value.node {
                    let ir_q = self.lower_query(q, value.span.clone())?;
                    self.bind(name.clone(), Binding::LetQuery(Box::new(ir_q)));
                } else {
                    let ir_val = self.lower_expr(value)?;
                    self.bind(name.clone(), Binding::LetExpr(ir_val));
                }
                Ok(None)
            }
            Statement::Query(q) => Ok(Some(IrStatement::Query(
                self.lower_query(&q.node, q.span.clone())?,
            ))),
            Statement::Insert(ins) => Ok(Some(IrStatement::Insert(
                self.lower_insert(&ins.node, ins.span.clone())?,
            ))),
            Statement::Update(upd) => Ok(Some(IrStatement::Update(
                self.lower_update(&upd.node, upd.span.clone())?,
            ))),
            Statement::Upsert(ups) => Ok(Some(IrStatement::Upsert(
                self.lower_upsert(&ups.node, ups.span.clone())?,
            ))),
            Statement::Delete(del) => Ok(Some(IrStatement::Delete(
                self.lower_delete(&del.node, del.span.clone())?,
            ))),
            Statement::Expr(e) => Ok(Some(IrStatement::Expr(self.lower_expr(e)?))),
        }
    }

    // ========================================================================
    // Query Lowering
    // ========================================================================

    fn lower_query(&mut self, query: &ast::Query, span: Span) -> Result<IrQuery, IrError> {
        // Handle `from x in let_bound_query` by cloning and appending clauses
        if let Expr::Ident(src_name) = &query.source.node
            && let Some(Binding::LetQuery(base_q)) = self.lookup(src_name).cloned()
        {
            return self.extend_let_query(*base_q, query);
        }

        let source = self.lower_source(&query.source)?;
        let entity_name = source.entity_name().to_owned();
        let entity = self.get_entity(&entity_name, Some(span))?;
        let alias = self.fresh_alias("t");

        self.frames.push(QueryFrame::new());
        self.push_scope();
        self.bind(
            query.binding.clone(),
            Binding::EntityRow {
                entity: entity_name.clone(),
                alias: alias.clone(),
                nullable: false,
            },
        );

        // Filters
        let mut filters = Vec::new();
        if self.options.apply_policies {
            self.inject_policies(entity, PolicyAction::Read, &alias, &mut filters)?;
        }
        for f in &query.filters {
            let cond = self.lower_expr(f)?;
            ensure_bool_or_any(&cond, &f.span)?;
            filters.push(cond);
        }

        // Optional `recurse` clause
        let recurse = match &query.recurse {
            Some(rec) => Some(self.lower_recurse(rec, entity, &query.binding)?),
            None => None,
        };

        // Optional `group by`
        let mut group_by = Vec::new();
        for g in &query.group_by {
            group_by.push(self.lower_expr(g)?);
        }

        // If `group by` is active, rebind `query.binding` to a `GroupRow` for `order by` / `select`
        if !group_by.is_empty() {
            let key_expr = group_by[0].clone();
            self.bind(
                query.binding.clone(),
                Binding::GroupRow {
                    key_expr,
                    item_entity: entity_name.clone(),
                    item_alias: alias.clone(),
                },
            );
        }

        // Order by
        let mut order_by = Vec::new();
        for item in &query.order_by {
            order_by.push(self.lower_order_item(item)?);
        }

        // Limit & Offset
        let limit = match &query.limit {
            Some(e) => Some(Box::new(self.lower_expr(e)?)),
            None => None,
        };
        let offset = match &query.offset {
            Some(e) => Some(Box::new(self.lower_expr(e)?)),
            None => None,
        };

        // Select clause
        let select = match &query.select {
            Some(SelectClause::Shape(shape)) => {
                IrSelect::Shape(self.lower_shape(shape, entity, &alias)?)
            }
            Some(SelectClause::Expr(expr)) => IrSelect::Expr(Box::new(self.lower_expr(expr)?)),
            None => IrSelect::EntityId {
                alias: alias.clone(),
                pk_column: entity.pk_column().column_name.clone(),
            },
        };

        self.pop_scope();
        let frame = self.frames.pop().expect("query frame balanced");

        Ok(IrQuery {
            alias,
            distinct: query.distinct,
            source,
            joins: frame.joins,
            filters,
            recurse,
            group_by,
            order_by,
            limit,
            offset,
            select,
        })
    }

    fn extend_let_query(
        &mut self,
        mut base: IrQuery,
        ext: &ast::Query,
    ) -> Result<IrQuery, IrError> {
        let entity_name = base.source.entity_name().to_owned();
        let entity = self.get_entity(&entity_name, Some(ext.source.span.clone()))?;
        let alias = base.alias.clone();

        let mut frame = QueryFrame::new();
        frame.joins = std::mem::take(&mut base.joins);
        self.frames.push(frame);
        self.push_scope();
        self.bind(
            ext.binding.clone(),
            Binding::EntityRow {
                entity: entity_name.clone(),
                alias: alias.clone(),
                nullable: false,
            },
        );

        for f in &ext.filters {
            let cond = self.lower_expr(f)?;
            ensure_bool_or_any(&cond, &f.span)?;
            base.filters.push(cond);
        }
        for item in &ext.order_by {
            base.order_by.push(self.lower_order_item(item)?);
        }
        if let Some(lim) = &ext.limit {
            base.limit = Some(Box::new(self.lower_expr(lim)?));
        }
        if let Some(off) = &ext.offset {
            base.offset = Some(Box::new(self.lower_expr(off)?));
        }
        if let Some(sel) = &ext.select {
            base.select = match sel {
                SelectClause::Shape(shape) => {
                    IrSelect::Shape(self.lower_shape(shape, entity, &alias)?)
                }
                SelectClause::Expr(expr) => IrSelect::Expr(Box::new(self.lower_expr(expr)?)),
            };
        }

        self.pop_scope();
        let frame = self.frames.pop().expect("query frame balanced");
        base.joins = frame.joins;
        Ok(base)
    }

    fn lower_source(&mut self, expr: &Spanned<Expr>) -> Result<IrSource, IrError> {
        match &expr.node {
            Expr::Ident(name) => {
                let entity = self.get_entity(name, Some(expr.span.clone()))?;
                Ok(IrSource::Table {
                    entity: entity.name.clone(),
                    table: entity.table_name.clone(),
                })
            }
            Expr::FieldAccess {
                target,
                field,
                optional: false,
            } => {
                let (parent_entity, parent_alias, _parent_nullable) =
                    self.resolve_entity_handle(target)?;
                self.resolve_link_source(parent_entity, &parent_alias, field, &expr.span)
            }
            _ => Err(IrError::new(
                "query source must be an entity type or entity relation (e.g. `User` or `u.posts`)",
                Some(expr.span.clone()),
            )),
        }
    }

    fn resolve_link_source(
        &mut self,
        parent_entity: &'a EntityType,
        parent_alias: &str,
        field_name: &str,
        span: &Span,
    ) -> Result<IrSource, IrError> {
        let Some(field) = parent_entity.get_field(field_name) else {
            return Err(IrError::new(
                format!(
                    "entity `{}` has no relation `{field_name}`",
                    parent_entity.name
                ),
                Some(span.clone()),
            ));
        };

        match field {
            EntityField::SingleLink(link) => {
                let target = self.get_entity(&link.target_type, Some(span.clone()))?;
                Ok(IrSource::SingleLink {
                    parent_alias: parent_alias.to_owned(),
                    fk_column: link.column_name.clone(),
                    target_entity: target.name.clone(),
                    target_table: target.table_name.clone(),
                    target_pk_column: target.pk_column().column_name.clone(),
                })
            }
            EntityField::MultiLink(link) => {
                let target = self.get_entity(&link.target_type, Some(span.clone()))?;
                let join_alias = self.fresh_alias("j");
                Ok(IrSource::ManyToMany {
                    parent_alias: parent_alias.to_owned(),
                    parent_pk_column: parent_entity.pk_column().column_name.clone(),
                    target_entity: target.name.clone(),
                    target_table: target.table_name.clone(),
                    target_pk_column: target.pk_column().column_name.clone(),
                    join_table: link.join_table.clone(),
                    join_alias,
                    self_join_column: link.source_column.clone(),
                    target_join_column: link.target_column.clone(),
                })
            }
            EntityField::BackLink(bl) => {
                let target = self.get_entity(&bl.target_type, Some(span.clone()))?;
                match &bl.kind {
                    BackLinkKind::OneToMany {
                        fk_table,
                        fk_column,
                    } => Ok(IrSource::BackLinkOneToMany {
                        parent_alias: parent_alias.to_owned(),
                        parent_pk_column: parent_entity.pk_column().column_name.clone(),
                        target_entity: target.name.clone(),
                        target_table: fk_table.clone(),
                        fk_column: fk_column.clone(),
                    }),
                    BackLinkKind::OneToOne {
                        fk_table,
                        fk_column,
                    } => Ok(IrSource::BackLinkOneToOne {
                        parent_alias: parent_alias.to_owned(),
                        parent_pk_column: parent_entity.pk_column().column_name.clone(),
                        target_entity: target.name.clone(),
                        target_table: fk_table.clone(),
                        fk_column: fk_column.clone(),
                    }),
                    BackLinkKind::ManyToMany {
                        join_table,
                        self_column,
                        target_column,
                    } => {
                        let join_alias = self.fresh_alias("j");
                        Ok(IrSource::ManyToMany {
                            parent_alias: parent_alias.to_owned(),
                            parent_pk_column: parent_entity.pk_column().column_name.clone(),
                            target_entity: target.name.clone(),
                            target_table: target.table_name.clone(),
                            target_pk_column: target.pk_column().column_name.clone(),
                            join_table: join_table.clone(),
                            join_alias,
                            self_join_column: self_column.clone(),
                            target_join_column: target_column.clone(),
                        })
                    }
                }
            }
            _ => Err(IrError::new(
                format!(
                    "`{}.{field_name}` is a scalar/computed field, not an entity relation",
                    parent_entity.name
                ),
                Some(span.clone()),
            )),
        }
    }

    fn lower_recurse(
        &mut self,
        rec: &RecurseClause,
        entity: &'a EntityType,
        binding: &str,
    ) -> Result<IrRecurse, IrError> {
        let Expr::FieldAccess {
            target,
            field,
            optional: false,
        } = &rec.relation.node
        else {
            return Err(IrError::new(
                "`recurse` expects a self-referential relation such as `c.replies`",
                Some(rec.relation.span.clone()),
            ));
        };

        if !matches!(&target.node, Expr::Ident(name) if name == binding) {
            return Err(IrError::new(
                format!("`recurse` relation must start with current binding `{binding}`"),
                Some(target.span.clone()),
            ));
        }

        let pk_col = entity.pk_column().column_name.clone();
        let step = match entity.get_field(field) {
            Some(EntityField::BackLink(bl)) if bl.target_type == entity.name => match &bl.kind {
                BackLinkKind::OneToMany { fk_column, .. } => IrRecurseStep::BackLinkOneToMany {
                    fk_column: fk_column.clone(),
                    pk_column: pk_col,
                },
                BackLinkKind::ManyToMany {
                    join_table,
                    self_column,
                    target_column,
                } => IrRecurseStep::ManyToMany {
                    join_table: join_table.clone(),
                    self_join_column: self_column.clone(),
                    target_join_column: target_column.clone(),
                    pk_column: pk_col,
                },
                BackLinkKind::OneToOne { fk_column, .. } => IrRecurseStep::BackLinkOneToMany {
                    fk_column: fk_column.clone(),
                    pk_column: pk_col,
                },
            },
            Some(EntityField::SingleLink(link)) if link.target_type == entity.name => {
                IrRecurseStep::SingleLink {
                    fk_column: link.column_name.clone(),
                    pk_column: pk_col,
                }
            }
            Some(EntityField::MultiLink(link)) if link.target_type == entity.name => {
                IrRecurseStep::ManyToMany {
                    join_table: link.join_table.clone(),
                    self_join_column: link.source_column.clone(),
                    target_join_column: link.target_column.clone(),
                    pk_column: pk_col,
                }
            }
            _ => {
                return Err(IrError::new(
                    format!(
                        "`{}.{field}` is not a self-referential link on `{}`",
                        entity.name, entity.name
                    ),
                    Some(rec.relation.span.clone()),
                ));
            }
        };

        let max_depth = match &rec.max_depth {
            Some(e) => Some(Box::new(self.lower_expr(e)?)),
            None => None,
        };

        Ok(IrRecurse { step, max_depth })
    }

    fn lower_order_item(&mut self, item: &OrderItem) -> Result<IrOrderItem, IrError> {
        let expr = self.lower_expr(&item.expr)?;
        Ok(IrOrderItem {
            expr,
            direction: item.direction,
        })
    }

    fn lower_shape(
        &mut self,
        shape: &Shape,
        entity: &'a EntityType,
        alias: &str,
    ) -> Result<IrShape, IrError> {
        let mut fields = Vec::new();

        for item in &shape.fields {
            match &item.node {
                ShapeField::Wildcard => {
                    // Expand `*` to all physical non-link columns of the entity (never links)
                    for col in entity.columns() {
                        fields.push(IrShapeField {
                            key: col.name.clone(),
                            value: IrShapeValue::Expr(TypedExpr::new(
                                IrExpr::Column {
                                    alias: alias.to_owned(),
                                    column: col.column_name.clone(),
                                },
                                IrType::from_value_type(&col.ty),
                                col.nullable,
                            )),
                        });
                    }
                }
                ShapeField::Field(field_name) => {
                    let Some(ef) = entity.get_field(field_name) else {
                        return Err(IrError::new(
                            format!("entity `{}` has no field `{field_name}`", entity.name),
                            Some(item.span.clone()),
                        ));
                    };
                    match ef {
                        EntityField::Column(col) => {
                            fields.push(IrShapeField {
                                key: col.name.clone(),
                                value: IrShapeValue::Expr(TypedExpr::new(
                                    IrExpr::Column {
                                        alias: alias.to_owned(),
                                        column: col.column_name.clone(),
                                    },
                                    IrType::from_value_type(&col.ty),
                                    col.nullable,
                                )),
                            });
                        }
                        EntityField::Computed(comp) => {
                            let val = self.inline_computed(
                                entity,
                                alias,
                                false,
                                &comp.name,
                                &comp.expr,
                                &item.span,
                            )?;
                            fields.push(IrShapeField {
                                key: comp.name.clone(),
                                value: IrShapeValue::Expr(val),
                            });
                        }
                        EntityField::SingleLink(_)
                        | EntityField::MultiLink(_)
                        | EntityField::BackLink(_) => {
                            return Err(IrError::new(
                                format!(
                                    "link `{}.{field_name}` requires a nested shape, e.g. `{field_name}: {{ id, ... }}`",
                                    entity.name
                                ),
                                Some(item.span.clone()),
                            ));
                        }
                    }
                }
                ShapeField::Nested {
                    name,
                    shape: nested_shape,
                } => {
                    let source = self.resolve_link_source(entity, alias, name, &item.span)?;
                    let is_single = source.is_single_row();
                    let target_entity =
                        self.get_entity(source.entity_name(), Some(item.span.clone()))?;
                    let sub_alias = self.fresh_alias("t");

                    self.frames.push(QueryFrame::new());
                    let mut sub_filters = Vec::new();
                    if self.options.apply_policies {
                        self.inject_policies(
                            target_entity,
                            PolicyAction::Read,
                            &sub_alias,
                            &mut sub_filters,
                        )?;
                    }
                    let ir_nested = self.lower_shape(nested_shape, target_entity, &sub_alias)?;
                    let sub_frame = self.frames.pop().expect("subquery frame balanced");

                    let sub_query = IrQuery {
                        alias: sub_alias,
                        distinct: false,
                        source,
                        joins: sub_frame.joins,
                        filters: sub_filters,
                        recurse: None,
                        group_by: Vec::new(),
                        order_by: Vec::new(),
                        limit: None,
                        offset: None,
                        select: IrSelect::Shape(ir_nested),
                    };

                    let val = if is_single {
                        IrShapeValue::SingleObject(Box::new(sub_query))
                    } else {
                        IrShapeValue::MultiObject(Box::new(sub_query))
                    };
                    fields.push(IrShapeField {
                        key: name.clone(),
                        value: val,
                    });
                }
                ShapeField::Computed { alias: key, expr } => {
                    if let Expr::Query(sub_q) = &expr.node {
                        let ir_q = self.lower_query(sub_q, expr.span.clone())?;
                        let value = match ir_q.select {
                            IrSelect::Shape(_) => {
                                if ir_q.source.is_single_row() {
                                    IrShapeValue::SingleObject(Box::new(ir_q))
                                } else {
                                    IrShapeValue::MultiObject(Box::new(ir_q))
                                }
                            }
                            _ => IrShapeValue::Expr(TypedExpr::new(
                                IrExpr::QuerySubquery(Box::new(ir_q)),
                                IrType::ShapeSet,
                                false,
                            )),
                        };
                        fields.push(IrShapeField {
                            key: key.clone(),
                            value,
                        });
                    } else {
                        let lowered = self.lower_expr(expr)?;
                        fields.push(IrShapeField {
                            key: key.clone(),
                            value: IrShapeValue::Expr(lowered),
                        });
                    }
                }
            }
        }

        Ok(IrShape { fields })
    }

    fn inject_policies(
        &mut self,
        entity: &'a EntityType,
        action: PolicyAction,
        alias: &str,
        filters: &mut Vec<TypedExpr>,
    ) -> Result<(), IrError> {
        for policy in &entity.policies {
            if policy.action == action || policy.action == PolicyAction::All {
                self.push_scope();
                self.bind(
                    policy.row_param.clone(),
                    Binding::EntityRow {
                        entity: entity.name.clone(),
                        alias: alias.to_owned(),
                        nullable: false,
                    },
                );
                if let Some(ctx_name) = &policy.ctx_param {
                    self.bind(ctx_name.clone(), Binding::PolicyCtx);
                }
                let cond = self.lower_expr(&policy.expr)?;
                self.pop_scope();
                filters.push(cond);
            }
        }
        Ok(())
    }

    // ========================================================================
    // Expression Lowering
    // ========================================================================

    fn lower_expr(&mut self, expr: &Spanned<Expr>) -> Result<TypedExpr, IrError> {
        match &expr.node {
            Expr::Literal(lit) => Ok(match lit {
                Literal::Int(v) => {
                    TypedExpr::new(IrExpr::Literal(Literal::Int(*v)), IrType::Scalar(ScalarType::Int), false)
                }
                Literal::Float(v) => TypedExpr::new(
                    IrExpr::Literal(Literal::Float(*v)),
                    IrType::Scalar(ScalarType::Float),
                    false,
                ),
                Literal::String(s) => TypedExpr::new(
                    IrExpr::Literal(Literal::String(s.clone())),
                    IrType::Scalar(ScalarType::Str),
                    false,
                ),
                Literal::Bool(b) => TypedExpr::new(
                    IrExpr::Literal(Literal::Bool(*b)),
                    IrType::Scalar(ScalarType::Bool),
                    false,
                ),
                Literal::Null => TypedExpr::new(IrExpr::Literal(Literal::Null), IrType::Null, true),
            }),

            Expr::Param(name) => {
                let p = self.intern_param(name, None);
                Ok(TypedExpr::new(p, IrType::Any, false))
            }

            Expr::SelfRef => {
                let Some(Binding::EntityRow {
                    entity,
                    alias,
                    nullable,
                }) = self.lookup("self").cloned()
                else {
                    return Err(IrError::new(
                        "`self` is only valid inside schema computed fields or checks",
                        Some(expr.span.clone()),
                    ));
                };
                let e = self.get_entity(&entity, Some(expr.span.clone()))?;
                Ok(TypedExpr::new(
                    IrExpr::EntityRef {
                        alias,
                        pk_column: e.pk_column().column_name.clone(),
                        entity,
                    },
                    IrType::Entity(e.name.clone()),
                    nullable,
                ))
            }

            Expr::Ident(name) => {
                if let Some(binding) = self.lookup(name).cloned() {
                    match binding {
                        Binding::EntityRow {
                            entity,
                            alias,
                            nullable,
                        } => {
                            let e = self.get_entity(&entity, Some(expr.span.clone()))?;
                            Ok(TypedExpr::new(
                                IrExpr::EntityRef {
                                    alias,
                                    pk_column: e.pk_column().column_name.clone(),
                                    entity: e.name.clone(),
                                },
                                IrType::Entity(e.name.clone()),
                                nullable,
                            ))
                        }
                        Binding::LetExpr(val) => Ok(val),
                        Binding::LetQuery(q) => {
                            let entity = q.source.entity_name().to_owned();
                            Ok(TypedExpr::new(
                                IrExpr::QuerySubquery(q),
                                IrType::EntitySet(entity),
                                false,
                            ))
                        }
                        Binding::GroupRow { .. } => Err(IrError::new(
                            format!("group binding `{name}` must be accessed via `{name}.key` or `{name}.items`"),
                            Some(expr.span.clone()),
                        )),
                        Binding::PolicyCtx => Err(IrError::new(
                            format!("policy context `{name}` must be accessed via `{name}.<field>`"),
                            Some(expr.span.clone()),
                        )),
                    }
                } else if self.catalog.get_type(name).is_some() {
                    let e = self.catalog.get_type(name).unwrap();
                    let alias = self.fresh_alias("t");
                    let q = IrQuery {
                        alias: alias.clone(),
                        distinct: false,
                        source: IrSource::Table {
                            entity: e.name.clone(),
                            table: e.table_name.clone(),
                        },
                        joins: Vec::new(),
                        filters: Vec::new(),
                        recurse: None,
                        group_by: Vec::new(),
                        order_by: Vec::new(),
                        limit: None,
                        offset: None,
                        select: IrSelect::EntityId {
                            alias,
                            pk_column: e.pk_column().column_name.clone(),
                        },
                    };
                    Ok(TypedExpr::new(
                        IrExpr::QuerySubquery(Box::new(q)),
                        IrType::EntitySet(e.name.clone()),
                        false,
                    ))
                } else {
                    Err(IrError::new(
                        format!("unknown identifier `{name}`"),
                        Some(expr.span.clone()),
                    ))
                }
            }

            Expr::FieldAccess {
                target,
                field,
                optional,
            } => self.lower_field_access(target, field, *optional, &expr.span),

            Expr::MethodCall {
                target,
                method,
                args,
                optional,
            } => self.lower_method_call(target, method, args, *optional, &expr.span),

            Expr::Call { callee, args } => {
                let Expr::Ident(fn_name) = &callee.node else {
                    return Err(IrError::new(
                        "callee must be a function name",
                        Some(callee.span.clone()),
                    ));
                };
                let lowered_args = args
                    .iter()
                    .map(|a| self.lower_expr(a))
                    .collect::<Result<Vec<_>, _>>()?;
                let ty = match fn_name.as_str() {
                    "now" => IrType::Scalar(ScalarType::Timestamptz),
                    "uuidv7" | "uuidv4" | "gen_random_uuid" => IrType::Scalar(ScalarType::Uuid),
                    "lower" | "upper" | "trim" | "concat" => IrType::Scalar(ScalarType::Str),
                    "length" | "char_length" => IrType::Scalar(ScalarType::Int),
                    _ => IrType::Any,
                };
                Ok(TypedExpr::new(
                    IrExpr::FunctionCall {
                        name: fn_name.clone(),
                        args: lowered_args,
                    },
                    ty,
                    false,
                ))
            }

            Expr::List(items) => {
                let mut lowered = Vec::with_capacity(items.len());
                let mut elem_ty = IrType::Any;
                for item in items {
                    let li = self.lower_expr(item)?;
                    if elem_ty == IrType::Any && li.ty != IrType::Any {
                        elem_ty = li.ty.clone();
                    }
                    lowered.push(li);
                }
                Ok(TypedExpr::new(
                    IrExpr::List(lowered),
                    IrType::List(Box::new(elem_ty)),
                    false,
                ))
            }

            Expr::Object(assigns) => {
                let mut pairs = Vec::with_capacity(assigns.len());
                for a in assigns {
                    pairs.push((a.name.clone(), self.lower_expr(&a.value)?));
                }
                Ok(TypedExpr::new(IrExpr::Object(pairs), IrType::Shape, false))
            }

            Expr::Unary { op, expr: inner } => {
                let val = self.lower_expr(inner)?;
                match op {
                    UnaryOp::Not => {
                        ensure_bool_or_any(&val, &inner.span)?;
                        Ok(TypedExpr::new(
                            IrExpr::Unary {
                                op: UnaryOp::Not,
                                expr: Box::new(val),
                            },
                            IrType::Scalar(ScalarType::Bool),
                            false,
                        ))
                    }
                    UnaryOp::Neg => {
                        let ty = val.ty.clone();
                        let nullable = val.nullable;
                        Ok(TypedExpr::new(
                            IrExpr::Unary {
                                op: UnaryOp::Neg,
                                expr: Box::new(val),
                            },
                            ty,
                            nullable,
                        ))
                    }
                }
            }

            Expr::Binary { left, op, right } => self.lower_binary(left, *op, right, &expr.span),

            Expr::Index { target, index } => {
                let arr = self.lower_expr(target)?;
                let idx = self.lower_expr(index)?;
                let elem_ty = match &arr.ty {
                    IrType::List(inner) => inner.as_ref().clone(),
                    IrType::Any => IrType::Any,
                    other => {
                        return Err(IrError::new(
                            format!("cannot index into non-list type `{other:?}`"),
                            Some(target.span.clone()),
                        ));
                    }
                };
                Ok(TypedExpr::new(
                    IrExpr::ArrayIndex {
                        array: Box::new(arr),
                        index: Box::new(idx),
                    },
                    elem_ty,
                    true,
                ))
            }

            Expr::Cast { expr: inner, ty } => {
                let val = self.lower_expr(inner)?;
                let (ir_ty, pg_type) = self.resolve_cast_type(ty, &expr.span)?;
                let nullable = val.nullable;
                Ok(TypedExpr::new(
                    IrExpr::Cast {
                        expr: Box::new(val),
                        pg_type,
                    },
                    ir_ty,
                    nullable,
                ))
            }

            Expr::Unwrap(inner) => {
                let mut val = self.lower_expr(inner)?;
                val.nullable = false;
                Ok(val)
            }

            Expr::Query(q) => {
                let ir_q = self.lower_query(q, expr.span.clone())?;
                let ty = match &ir_q.select {
                    IrSelect::EntityId { .. } => {
                        IrType::EntitySet(ir_q.source.entity_name().to_owned())
                    }
                    IrSelect::Shape(_) => {
                        if ir_q.source.is_single_row() {
                            IrType::Shape
                        } else {
                            IrType::ShapeSet
                        }
                    }
                    IrSelect::Expr(e) => IrType::List(Box::new(e.ty.clone())),
                };
                Ok(TypedExpr::new(IrExpr::QuerySubquery(Box::new(ir_q)), ty, false))
            }

            Expr::Lambda { .. } => Err(IrError::new(
                "lambda expressions are only allowed as arguments to collection methods (e.g. `.any(p => ...)`)",
                Some(expr.span.clone()),
            )),
        }
    }

    fn lower_field_access(
        &mut self,
        target: &Spanned<Expr>,
        field: &str,
        optional: bool,
        span: &Span,
    ) -> Result<TypedExpr, IrError> {
        // 1. Enum variant literal: `Role.Admin`
        if !optional
            && let Expr::Ident(enum_name) = &target.node
            && let Some(e) = self.catalog.get_enum(enum_name)
        {
            if !e.variants.iter().any(|v| v == field) {
                return Err(IrError::new(
                    format!("enum `{enum_name}` has no variant `{field}`"),
                    Some(span.clone()),
                ));
            }
            return Ok(TypedExpr::new(
                IrExpr::EnumLiteral {
                    enum_name: e.name.clone(),
                    variant: field.to_owned(),
                },
                IrType::Enum(e.name.clone()),
                false,
            ));
        }

        // 2. Policy context access: `ctx.user_id` -> parameter `$__ctx_user_id`
        if let Expr::Ident(name) = &target.node
            && matches!(self.lookup(name), Some(Binding::PolicyCtx))
        {
            let param_name = format!("__ctx_{field}");
            let p = self.intern_param(&param_name, None);
            return Ok(TypedExpr::new(p, IrType::Any, optional));
        }

        // 3. Group row access: `g.key`
        if let Expr::Ident(name) = &target.node
            && let Some(Binding::GroupRow { key_expr, .. }) = self.lookup(name).cloned()
        {
            if field == "key" {
                return Ok(key_expr);
            }
            return Err(IrError::new(
                format!("group binding `{name}` only supports `.key` and `.items.<agg>(...)`"),
                Some(span.clone()),
            ));
        }

        // 4. `.first` on a query -> single-row scalar/entity subquery with LIMIT 1
        if field == "first" {
            let lowered = self.lower_expr(target)?;
            if let IrExpr::QuerySubquery(mut q) = lowered.expr {
                q.limit = Some(Box::new(TypedExpr::new(
                    IrExpr::Literal(Literal::Int(1)),
                    IrType::Scalar(ScalarType::Int),
                    false,
                )));
                let ty = match &q.select {
                    IrSelect::EntityId { .. } => {
                        IrType::Entity(q.source.entity_name().to_owned())
                    }
                    IrSelect::Expr(e) => e.ty.clone(),
                    IrSelect::Shape(_) => IrType::Shape,
                };
                return Ok(TypedExpr::new(IrExpr::ScalarSubquery(q), ty, true));
            }
        }

        // 5. Fast-path FK optimization: `p.author.id` -> `t1.author_id` (avoids an unnecessary JOIN!)
        if let Expr::FieldAccess {
            target: parent_target,
            field: link_field,
            optional: link_opt,
        } = &target.node
            && let Ok((parent_entity, parent_alias, parent_nullable)) =
                self.try_resolve_entity_handle(parent_target)
            && let Some(EntityField::SingleLink(link)) = parent_entity.get_field(link_field)
        {
            let target_entity = self.get_entity(&link.target_type, Some(target.span.clone()))?;
            if field == target_entity.pk_field {
                let link_nullable = parent_nullable || link.nullable;
                if link_nullable && !optional {
                    return Err(IrError::new(
                        format!(
                            "cannot access `.{field}` on optional `{}` without `?.`",
                            target_entity.name
                        ),
                        Some(span.clone()),
                    ));
                }
                let _ = link_opt;
                return Ok(TypedExpr::new(
                    IrExpr::Column {
                        alias: parent_alias,
                        column: link.column_name.clone(),
                    },
                    IrType::from_value_type(&target_entity.pk_column().ty),
                    link_nullable,
                ));
            }
        }

        // 6. Entity navigation (table alias + optional single-link joins)
        if let Ok((entity, alias, target_nullable)) = self.try_resolve_entity_handle(target) {
            if target_nullable && !optional {
                return Err(IrError::new(
                    format!(
                        "cannot access `.{field}` on optional `{}?`; use `?.{field}` instead",
                        entity.name
                    ),
                    Some(span.clone()),
                ));
            }
            return self.lower_entity_field_access(entity, &alias, target_nullable, field, span);
        }

        // 7. Struct (`JSONB`) field access: `u.address?.city`
        let lowered_target = self.lower_expr(target)?;
        if lowered_target.nullable && !optional {
            return Err(IrError::new(
                format!("cannot access `.{field}` on optional value; use `?.{field}` instead"),
                Some(span.clone()),
            ));
        }
        if let IrType::Struct(struct_name) = &lowered_target.ty {
            let st = self.catalog.get_struct(struct_name).ok_or_else(|| {
                IrError::new(format!("unknown struct `{struct_name}`"), Some(span.clone()))
            })?;
            let sf = st.fields.iter().find(|f| f.name == field).ok_or_else(|| {
                IrError::new(
                    format!("struct `{struct_name}` has no field `{field}`"),
                    Some(span.clone()),
                )
            })?;
            let nullable = lowered_target.nullable || sf.nullable;
            return Ok(TypedExpr::new(
                IrExpr::JsonField {
                    target: Box::new(lowered_target),
                    field: sf.name.clone(),
                },
                IrType::from_value_type(&sf.ty),
                nullable,
            ));
        }

        Err(IrError::new(
            format!(
                "cannot access field `.{field}` on value of type `{:?}`",
                lowered_target.ty
            ),
            Some(span.clone()),
        ))
    }

    fn lower_entity_field_access(
        &mut self,
        entity: &'a EntityType,
        alias: &str,
        parent_nullable: bool,
        field: &str,
        span: &Span,
    ) -> Result<TypedExpr, IrError> {
        let Some(ef) = entity.get_field(field) else {
            return Err(IrError::new(
                format!("entity `{}` has no field `{field}`", entity.name),
                Some(span.clone()),
            ));
        };

        match ef {
            EntityField::Column(col) => Ok(TypedExpr::new(
                IrExpr::Column {
                    alias: alias.to_owned(),
                    column: col.column_name.clone(),
                },
                IrType::from_value_type(&col.ty),
                parent_nullable || col.nullable,
            )),
            EntityField::SingleLink(link) => {
                // In value position (e.g. `p.author == u` or `c.author in u.friends`), a single link
                // is simply its FK column — no JOIN needed unless a field on the target is accessed!
                Ok(TypedExpr::new(
                    IrExpr::Column {
                        alias: alias.to_owned(),
                        column: link.column_name.clone(),
                    },
                    IrType::Entity(link.target_type.clone()),
                    parent_nullable || link.nullable,
                ))
            }
            EntityField::MultiLink(_) | EntityField::BackLink(_) => {
                let source = self.resolve_link_source(entity, alias, field, span)?;
                let target_entity =
                    self.get_entity(source.entity_name(), Some(span.clone()))?;
                let sub_alias = self.fresh_alias("t");
                let mut sub_filters = Vec::new();
                if self.options.apply_policies {
                    self.frames.push(QueryFrame::new());
                    self.inject_policies(
                        target_entity,
                        PolicyAction::Read,
                        &sub_alias,
                        &mut sub_filters,
                    )?;
                    self.frames.pop();
                }
                let q = IrQuery {
                    alias: sub_alias.clone(),
                    distinct: false,
                    source,
                    joins: Vec::new(),
                    filters: sub_filters,
                    recurse: None,
                    group_by: Vec::new(),
                    order_by: Vec::new(),
                    limit: None,
                    offset: None,
                    select: IrSelect::EntityId {
                        alias: sub_alias,
                        pk_column: target_entity.pk_column().column_name.clone(),
                    },
                };
                Ok(TypedExpr::new(
                    IrExpr::QuerySubquery(Box::new(q)),
                    IrType::EntitySet(target_entity.name.clone()),
                    false,
                ))
            }
            EntityField::Computed(comp) => {
                self.inline_computed(entity, alias, parent_nullable, &comp.name, &comp.expr, span)
            }
        }
    }

    fn inline_computed(
        &mut self,
        entity: &'a EntityType,
        alias: &str,
        nullable: bool,
        comp_name: &str,
        comp_expr: &Spanned<Expr>,
        span: &Span,
    ) -> Result<TypedExpr, IrError> {
        let key = (entity.name.clone(), comp_name.to_owned());
        if self.inlining_computed.contains(&key) {
            return Err(IrError::new(
                format!("cyclic computed field `{}.{comp_name}`", entity.name),
                Some(span.clone()),
            ));
        }
        self.inlining_computed.push(key);
        self.push_scope();
        self.bind(
            "self".to_owned(),
            Binding::EntityRow {
                entity: entity.name.clone(),
                alias: alias.to_owned(),
                nullable,
            },
        );
        let res = self.lower_expr(comp_expr);
        self.pop_scope();
        self.inlining_computed.pop();
        res
    }

    /// Resolves an entity-valued expression (`u`, `self`, `p.author`, `u.best_friend`) to a
    /// concrete `(EntityType, sql_alias, nullable)`, adding a deduplicated JOIN when traversing single-links.
    fn resolve_entity_handle(
        &mut self,
        expr: &Spanned<Expr>,
    ) -> Result<(&'a EntityType, String, bool), IrError> {
        self.try_resolve_entity_handle(expr).map_err(|e| e)
    }

    fn try_resolve_entity_handle(
        &mut self,
        expr: &Spanned<Expr>,
    ) -> Result<(&'a EntityType, String, bool), IrError> {
        match &expr.node {
            Expr::Ident(name) => {
                if let Some(Binding::EntityRow {
                    entity,
                    alias,
                    nullable,
                }) = self.lookup(name).cloned()
                {
                    let e = self.get_entity(&entity, Some(expr.span.clone()))?;
                    Ok((e, alias, nullable))
                } else {
                    Err(IrError::new(
                        format!("`{name}` is not an entity binding"),
                        Some(expr.span.clone()),
                    ))
                }
            }
            Expr::SelfRef => {
                if let Some(Binding::EntityRow {
                    entity,
                    alias,
                    nullable,
                }) = self.lookup("self").cloned()
                {
                    let e = self.get_entity(&entity, Some(expr.span.clone()))?;
                    Ok((e, alias, nullable))
                } else {
                    Err(IrError::new(
                        "`self` is not bound in this context",
                        Some(expr.span.clone()),
                    ))
                }
            }
            Expr::FieldAccess {
                target,
                field,
                optional,
            } => {
                let (parent_entity, parent_alias, parent_nullable) =
                    self.try_resolve_entity_handle(target)?;
                if parent_nullable && !optional {
                    return Err(IrError::new(
                        format!(
                            "cannot traverse `.{field}` on optional `{}?`; use `?.{field}` instead",
                            parent_entity.name
                        ),
                        Some(expr.span.clone()),
                    ));
                }
                let Some(EntityField::SingleLink(link)) = parent_entity.get_field(field) else {
                    return Err(IrError::new(
                        format!(
                            "`{}.{field}` is not a single-link entity",
                            parent_entity.name
                        ),
                        Some(expr.span.clone()),
                    ));
                };
                let target_entity = self.get_entity(&link.target_type, Some(expr.span.clone()))?;
                let link_nullable = parent_nullable || link.nullable;
                let join_kind = if link_nullable {
                    JoinKind::Left
                } else {
                    JoinKind::Inner
                };
                let joined_alias = self.add_join(
                    &parent_alias,
                    &link.column_name,
                    &target_entity.table_name,
                    &target_entity.pk_column().column_name,
                    join_kind,
                );
                Ok((target_entity, joined_alias, link_nullable))
            }
            _ => Err(IrError::new(
                "expression is not an entity handle",
                Some(expr.span.clone()),
            )),
        }
    }

    // ========================================================================
    // Method Calls (Quantifiers, Aggregates, Array helpers)
    // ========================================================================

    fn lower_method_call(
        &mut self,
        target: &Spanned<Expr>,
        method: &str,
        args: &[Spanned<Expr>],
        _optional: bool,
        span: &Span,
    ) -> Result<TypedExpr, IrError> {
        // 1. Group aggregates: `g.items.count()`, `g.items.sum(x => x.views)`, etc.
        if let Expr::FieldAccess {
            target: group_target,
            field,
            optional: false,
        } = &target.node
            && field == "items"
            && let Expr::Ident(group_name) = &group_target.node
            && let Some(Binding::GroupRow {
                item_entity,
                item_alias,
                ..
            }) = self.lookup(group_name).cloned()
        {
            return self.lower_group_aggregate(&item_entity, &item_alias, method, args, span);
        }

        // 2. Methods on an EntitySet (`u.posts.any(...)`, `u.posts.count()`, `(from ...).count()`)
        let lowered_target = self.lower_expr(target)?;
        if let IrExpr::QuerySubquery(sub_q) = lowered_target.expr {
            return self.lower_entity_set_method(*sub_q, method, args, span);
        }

        // 3. Methods on a value List / Array (`u.tags.append("x")`, `u.tags.len()`)
        if let IrType::List(ref elem_ty) = lowered_target.ty {
            let elem_ty = elem_ty.as_ref().clone();
            match method {
                "append" | "push" => {
                    if args.len() != 1 {
                        return Err(IrError::new(
                            format!("`.{method}()` expects 1 argument"),
                            Some(span.clone()),
                        ));
                    }
                    let elem = self.lower_expr(&args[0])?;
                    return Ok(TypedExpr::new(
                        IrExpr::ArrayAppend {
                            array: Box::new(lowered_target),
                            element: Box::new(elem),
                        },
                        IrType::List(Box::new(elem_ty)),
                        false,
                    ));
                }
                "remove" => {
                    if args.len() != 1 {
                        return Err(IrError::new(
                            "`.remove()` expects 1 argument",
                            Some(span.clone()),
                        ));
                    }
                    let elem = self.lower_expr(&args[0])?;
                    return Ok(TypedExpr::new(
                        IrExpr::ArrayRemove {
                            array: Box::new(lowered_target),
                            element: Box::new(elem),
                        },
                        IrType::List(Box::new(elem_ty)),
                        false,
                    ));
                }
                "len" | "count" => {
                    if !args.is_empty() {
                        return Err(IrError::new(
                            format!("`.{method}()` takes no arguments"),
                            Some(span.clone()),
                        ));
                    }
                    return Ok(TypedExpr::new(
                        IrExpr::ArrayLen(Box::new(lowered_target)),
                        IrType::Scalar(ScalarType::Int),
                        false,
                    ));
                }
                _ => {}
            }
        }

        Err(IrError::new(
            format!(
                "unsupported method `.{method}()` on type `{:?}`",
                lowered_target.ty
            ),
            Some(span.clone()),
        ))
    }

    fn lower_group_aggregate(
        &mut self,
        item_entity: &str,
        item_alias: &str,
        method: &str,
        args: &[Spanned<Expr>],
        span: &Span,
    ) -> Result<TypedExpr, IrError> {
        let func = parse_agg_func(method, span)?;
        if func == AggFunc::Count && args.is_empty() {
            return Ok(TypedExpr::new(
                IrExpr::GroupAggregate { func, arg: None },
                IrType::Scalar(ScalarType::Int),
                false,
            ));
        }
        if args.len() != 1 {
            return Err(IrError::new(
                format!("`.{method}()` expects a lambda argument like `x => x.field`"),
                Some(span.clone()),
            ));
        }
        let (param, body) = extract_single_lambda(&args[0])?;
        self.push_scope();
        self.bind(
            param.to_owned(),
            Binding::EntityRow {
                entity: item_entity.to_owned(),
                alias: item_alias.to_owned(),
                nullable: false,
            },
        );
        let lowered_arg = self.lower_expr(body)?;
        self.pop_scope();

        let ret_ty = agg_return_type(func, &lowered_arg.ty);
        Ok(TypedExpr::new(
            IrExpr::GroupAggregate {
                func,
                arg: Some(Box::new(lowered_arg)),
            },
            ret_ty,
            func != AggFunc::Count,
        ))
    }

    fn lower_entity_set_method(
        &mut self,
        mut query: IrQuery,
        method: &str,
        args: &[Spanned<Expr>],
        span: &Span,
    ) -> Result<TypedExpr, IrError> {
        let entity_name = query.source.entity_name().to_owned();
        let alias = query.alias.clone();

        match method {
            "exists" => {
                if !args.is_empty() {
                    return Err(IrError::new("`.exists()` takes no arguments", Some(span.clone())));
                }
                Ok(TypedExpr::new(
                    IrExpr::Exists {
                        query: Box::new(query),
                        negated: false,
                    },
                    IrType::Scalar(ScalarType::Bool),
                    false,
                ))
            }
            "any" | "none" | "all" => {
                if args.len() != 1 {
                    return Err(IrError::new(
                        format!("`.{method}()` expects a lambda predicate `x => ...`"),
                        Some(span.clone()),
                    ));
                }
                let (param, body) = extract_single_lambda(&args[0])?;

                let mut frame = QueryFrame::new();
                frame.joins = std::mem::take(&mut query.joins);
                self.frames.push(frame);
                self.push_scope();
                self.bind(
                    param.to_owned(),
                    Binding::EntityRow {
                        entity: entity_name,
                        alias,
                        nullable: false,
                    },
                );
                let pred = self.lower_expr(body)?;
                ensure_bool_or_any(&pred, &body.span)?;
                self.pop_scope();
                let frame = self.frames.pop().expect("frame balanced");
                query.joins = frame.joins;

                match method {
                    "any" => {
                        query.filters.push(pred);
                        Ok(TypedExpr::new(
                            IrExpr::Exists {
                                query: Box::new(query),
                                negated: false,
                            },
                            IrType::Scalar(ScalarType::Bool),
                            false,
                        ))
                    }
                    "none" => {
                        query.filters.push(pred);
                        Ok(TypedExpr::new(
                            IrExpr::Exists {
                                query: Box::new(query),
                                negated: true,
                            },
                            IrType::Scalar(ScalarType::Bool),
                            false,
                        ))
                    }
                    "all" => {
                        // `all(pred)` === `NOT EXISTS (SELECT 1 FROM ... WHERE NOT (pred))`
                        let negated_pred = TypedExpr::new(
                            IrExpr::Unary {
                                op: UnaryOp::Not,
                                expr: Box::new(pred),
                            },
                            IrType::Scalar(ScalarType::Bool),
                            false,
                        );
                        query.filters.push(negated_pred);
                        Ok(TypedExpr::new(
                            IrExpr::Exists {
                                query: Box::new(query),
                                negated: true,
                            },
                            IrType::Scalar(ScalarType::Bool),
                            false,
                        ))
                    }
                    _ => unreachable!(),
                }
            }
            "count" | "sum" | "avg" | "min" | "max" => {
                let func = parse_agg_func(method, span)?;
                if func == AggFunc::Count && args.is_empty() {
                    return Ok(TypedExpr::new(
                        IrExpr::AggregateSubquery {
                            func,
                            query: Box::new(query),
                            arg: None,
                        },
                        IrType::Scalar(ScalarType::Int),
                        false,
                    ));
                }
                if args.len() != 1 {
                    return Err(IrError::new(
                        format!("`.{method}()` expects a lambda argument like `x => x.field`"),
                        Some(span.clone()),
                    ));
                }
                let (param, body) = extract_single_lambda(&args[0])?;

                let mut frame = QueryFrame::new();
                frame.joins = std::mem::take(&mut query.joins);
                self.frames.push(frame);
                self.push_scope();
                self.bind(
                    param.to_owned(),
                    Binding::EntityRow {
                        entity: entity_name,
                        alias,
                        nullable: false,
                    },
                );
                let arg_expr = self.lower_expr(body)?;
                self.pop_scope();
                let frame = self.frames.pop().expect("frame balanced");
                query.joins = frame.joins;

                let ret_ty = agg_return_type(func, &arg_expr.ty);
                Ok(TypedExpr::new(
                    IrExpr::AggregateSubquery {
                        func,
                        query: Box::new(query),
                        arg: Some(Box::new(arg_expr)),
                    },
                    ret_ty,
                    func != AggFunc::Count,
                ))
            }
            other => Err(IrError::new(
                format!("unknown collection method `.{other}()`"),
                Some(span.clone()),
            )),
        }
    }

    // ========================================================================
    // Binary Operators & `in` Disambiguation
    // ========================================================================

    fn lower_binary(
        &mut self,
        left: &Spanned<Expr>,
        op: BinaryOp,
        right: &Spanned<Expr>,
        span: &Span,
    ) -> Result<TypedExpr, IrError> {
        let lhs = self.lower_expr(left)?;
        let rhs = self.lower_expr(right)?;

        // Propagate inferred parameter types across comparisons/assignments
        self.hint_param_types(&lhs, &rhs);

        if op == BinaryOp::In {
            return self.lower_in_op(lhs, rhs, span);
        }

        if op == BinaryOp::Coalesce {
            let ty = if lhs.ty != IrType::Null && lhs.ty != IrType::Any {
                lhs.ty.clone()
            } else {
                rhs.ty.clone()
            };
            let nullable = rhs.nullable;
            return Ok(TypedExpr::new(
                IrExpr::Binary {
                    left: Box::new(lhs),
                    op,
                    right: Box::new(rhs),
                },
                ty,
                nullable,
            ));
        }

        let (ty, nullable) = match op {
            BinaryOp::Or | BinaryOp::And => {
                ensure_bool_or_any(&lhs, &left.span)?;
                ensure_bool_or_any(&rhs, &right.span)?;
                (IrType::Scalar(ScalarType::Bool), false)
            }
            BinaryOp::Eq | BinaryOp::NotEq => (IrType::Scalar(ScalarType::Bool), false),
            BinaryOp::Lt | BinaryOp::LtEq | BinaryOp::Gt | BinaryOp::GtEq => {
                (IrType::Scalar(ScalarType::Bool), lhs.nullable || rhs.nullable)
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
                let ty = if lhs.ty == IrType::Scalar(ScalarType::Float)
                    || rhs.ty == IrType::Scalar(ScalarType::Float)
                {
                    IrType::Scalar(ScalarType::Float)
                } else if lhs.ty != IrType::Any {
                    lhs.ty.clone()
                } else {
                    rhs.ty.clone()
                };
                (ty, lhs.nullable || rhs.nullable)
            }
            BinaryOp::In | BinaryOp::Coalesce => unreachable!(),
        };

        Ok(TypedExpr::new(
            IrExpr::Binary {
                left: Box::new(lhs),
                op,
                right: Box::new(rhs),
            },
            ty,
            nullable,
        ))
    }

    fn lower_in_op(
        &mut self,
        lhs: TypedExpr,
        rhs: TypedExpr,
        span: &Span,
    ) -> Result<TypedExpr, IrError> {
        match rhs.expr {
            // Case 1: `c.author in u.friends` or `p.author in active_users`
            IrExpr::QuerySubquery(set_q) => {
                if let (IrType::Entity(l_ent), IrType::EntitySet(r_ent)) = (&lhs.ty, &rhs.ty)
                    && l_ent != r_ent
                {
                    return Err(IrError::new(
                        format!(
                            "type mismatch in `in`: cannot check if `{l_ent}` is in `[{r_ent}]`"
                        ),
                        Some(span.clone()),
                    ));
                }
                Ok(TypedExpr::new(
                    IrExpr::EntityInSet {
                        entity_id: Box::new(lhs),
                        set: set_q,
                    },
                    IrType::Scalar(ScalarType::Bool),
                    false,
                ))
            }
            // Case 2: `u.role in [Role.Admin, Role.Mod]`
            IrExpr::List(items) => Ok(TypedExpr::new(
                IrExpr::InList {
                    expr: Box::new(lhs),
                    list: items,
                },
                IrType::Scalar(ScalarType::Bool),
                false,
            )),
            // Case 3: `"rust" in u.tags` (Postgres array column)
            _ if matches!(rhs.ty, IrType::List(_) | IrType::Any) => Ok(TypedExpr::new(
                IrExpr::ArrayContains {
                    array: Box::new(rhs),
                    element: Box::new(lhs),
                },
                IrType::Scalar(ScalarType::Bool),
                false,
            )),
            _ => Err(IrError::new(
                format!("right-hand side of `in` must be a list or relation, found `{:?}`", rhs.ty),
                Some(span.clone()),
            )),
        }
    }

    fn hint_param_types(&mut self, lhs: &TypedExpr, rhs: &TypedExpr) {
        if let IrExpr::Param { index, .. } = &lhs.expr
            && rhs.ty != IrType::Any
            && rhs.ty != IrType::Null
            && self.params[index - 1].inferred_ty.is_none()
        {
            self.params[index - 1].inferred_ty = Some(rhs.ty.clone());
        }
        if let IrExpr::Param { index, .. } = &rhs.expr
            && lhs.ty != IrType::Any
            && lhs.ty != IrType::Null
            && self.params[index - 1].inferred_ty.is_none()
        {
            self.params[index - 1].inferred_ty = Some(lhs.ty.clone());
        }
    }

    fn resolve_cast_type(&self, ty: &TypeRef, span: &Span) -> Result<(IrType, String), IrError> {
        match ty {
            TypeRef::Named(name) => {
                if let Some(s) = ScalarType::from_name(name) {
                    Ok((IrType::Scalar(s), s.pg_type().to_owned()))
                } else if self.catalog.enums.contains_key(name) {
                    Ok((IrType::Enum(name.clone()), "TEXT".to_owned()))
                } else {
                    Err(IrError::new(
                        format!("cannot cast to unknown type `{name}`"),
                        Some(span.clone()),
                    ))
                }
            }
            TypeRef::List(inner) => {
                let (inner_ty, inner_pg) = self.resolve_cast_type(inner, span)?;
                Ok((IrType::List(Box::new(inner_ty)), format!("{inner_pg}[]")))
            }
            TypeRef::Optional(inner) => self.resolve_cast_type(inner, span),
        }
    }

    // ========================================================================
    // Mutation Lowering (Insert / Update / Upsert / Delete)
    // ========================================================================

    fn lower_insert(&mut self, ins: &ast::InsertStmt, span: Span) -> Result<IrInsert, IrError> {
        let entity = self.get_entity(&ins.target, Some(span.clone()))?;
        let mut columns = Vec::new();
        let mut multi_links = Vec::new();
        let mut provided: HashMap<String, ()> = HashMap::new();

        for assign in &ins.fields {
            if provided.insert(assign.name.clone(), ()).is_some() {
                return Err(IrError::new(
                    format!("duplicate field `{}` in insert `{}`", assign.name, entity.name),
                    Some(assign.span.clone()),
                ));
            }
            let Some(ef) = entity.get_field(&assign.name) else {
                return Err(IrError::new(
                    format!("entity `{}` has no field `{}`", entity.name, assign.name),
                    Some(assign.span.clone()),
                ));
            };
            match ef {
                EntityField::Column(col) => {
                    let val = self.lower_expr(&assign.value)?;
                    self.hint_param_for_field(&val, &IrType::from_value_type(&col.ty));
                    columns.push(IrColumnAssign {
                        column: col.column_name.clone(),
                        value: val,
                    });
                }
                EntityField::SingleLink(link) => {
                    let val = self.lower_single_link_value(link, &assign.value)?;
                    columns.push(IrColumnAssign {
                        column: link.column_name.clone(),
                        value: val,
                    });
                }
                EntityField::MultiLink(link) => {
                    let ml = self.lower_multi_link_mutation(link, &assign.value, true)?;
                    multi_links.push(ml);
                }
                EntityField::BackLink(_) | EntityField::Computed(_) => {
                    return Err(IrError::new(
                        format!(
                            "cannot assign virtual/computed field `{}.{}` in insert",
                            entity.name, assign.name
                        ),
                        Some(assign.span.clone()),
                    ));
                }
            }
        }

        // Verify all required columns and single-links without defaults were supplied
        for col in entity.columns() {
            if !col.nullable
                && !col.auto_increment
                && col.default.is_none()
                && !provided.contains_key(&col.name)
            {
                return Err(IrError::new(
                    format!(
                        "missing required field `{}` in insert `{}`",
                        col.name, entity.name
                    ),
                    Some(span.clone()),
                ));
            }
        }
        for link in entity.single_links() {
            if !link.nullable && !provided.contains_key(&link.name) {
                return Err(IrError::new(
                    format!(
                        "missing required link `{}` in insert `{}`",
                        link.name, entity.name
                    ),
                    Some(span.clone()),
                ));
            }
        }

        let returning_alias = self.fresh_alias("t");
        let returning = self.lower_returning(&ins.returning, entity, &returning_alias)?;

        Ok(IrInsert {
            entity: entity.name.clone(),
            table: entity.table_name.clone(),
            pk_column: entity.pk_column().column_name.clone(),
            returning_alias,
            columns,
            multi_links,
            returning,
        })
    }

    fn lower_update(&mut self, upd: &ast::UpdateStmt, span: Span) -> Result<IrUpdate, IrError> {
        let source = self.lower_source(&upd.source)?;
        let entity_name = source.entity_name().to_owned();
        let entity = self.get_entity(&entity_name, Some(span))?;
        let alias = self.fresh_alias("t");

        self.frames.push(QueryFrame::new());
        self.push_scope();
        self.bind(
            upd.binding.clone(),
            Binding::EntityRow {
                entity: entity.name.clone(),
                alias: alias.clone(),
                nullable: false,
            },
        );

        let mut filters = Vec::new();
        if self.options.apply_policies {
            self.inject_policies(entity, PolicyAction::Update, &alias, &mut filters)?;
        }
        for f in &upd.filters {
            let cond = self.lower_expr(f)?;
            ensure_bool_or_any(&cond, &f.span)?;
            filters.push(cond);
        }

        let mut columns = Vec::new();
        let mut multi_links = Vec::new();
        for assign in &upd.set {
            let Some(ef) = entity.get_field(&assign.name) else {
                return Err(IrError::new(
                    format!("entity `{}` has no field `{}`", entity.name, assign.name),
                    Some(assign.span.clone()),
                ));
            };
            match ef {
                EntityField::Column(col) => {
                    let val = self.lower_expr(&assign.value)?;
                    self.hint_param_for_field(&val, &IrType::from_value_type(&col.ty));
                    columns.push(IrColumnAssign {
                        column: col.column_name.clone(),
                        value: val,
                    });
                }
                EntityField::SingleLink(link) => {
                    let val = self.lower_single_link_value(link, &assign.value)?;
                    columns.push(IrColumnAssign {
                        column: link.column_name.clone(),
                        value: val,
                    });
                }
                EntityField::MultiLink(link) => {
                    let ml = self.lower_multi_link_mutation(link, &assign.value, false)?;
                    multi_links.push(ml);
                }
                EntityField::BackLink(_) | EntityField::Computed(_) => {
                    return Err(IrError::new(
                        format!(
                            "cannot update virtual/computed field `{}.{}`",
                            entity.name, assign.name
                        ),
                        Some(assign.span.clone()),
                    ));
                }
            }
        }

        let returning = self.lower_returning(&upd.returning, entity, &alias)?;
        self.pop_scope();
        let frame = self.frames.pop().expect("update frame balanced");

        Ok(IrUpdate {
            entity: entity.name.clone(),
            table: entity.table_name.clone(),
            pk_column: entity.pk_column().column_name.clone(),
            alias,
            joins: frame.joins,
            filters,
            columns,
            multi_links,
            returning,
        })
    }

    fn lower_upsert(&mut self, ups: &ast::UpsertStmt, span: Span) -> Result<IrUpsert, IrError> {
        let entity = self.get_entity(&ups.target, Some(span.clone()))?;

        let mut columns = Vec::new();
        for assign in &ups.fields {
            let Some(ef) = entity.get_field(&assign.name) else {
                return Err(IrError::new(
                    format!("entity `{}` has no field `{}`", entity.name, assign.name),
                    Some(assign.span.clone()),
                ));
            };
            match ef {
                EntityField::Column(col) => {
                    let val = self.lower_expr(&assign.value)?;
                    self.hint_param_for_field(&val, &IrType::from_value_type(&col.ty));
                    columns.push(IrColumnAssign {
                        column: col.column_name.clone(),
                        value: val,
                    });
                }
                EntityField::SingleLink(link) => {
                    let val = self.lower_single_link_value(link, &assign.value)?;
                    columns.push(IrColumnAssign {
                        column: link.column_name.clone(),
                        value: val,
                    });
                }
                _ => {
                    return Err(IrError::new(
                        format!(
                            "upsert `{}` only supports columns and single links (field `{}`)",
                            entity.name, assign.name
                        ),
                        Some(assign.span.clone()),
                    ));
                }
            }
        }

        let mut conflict_columns = Vec::new();
        for col in &ups.conflict_fields {
            let pg_col = entity.resolve_column_name(col).ok_or_else(|| {
                IrError::new(
                    format!("unknown conflict column `{col}` on `{}`", entity.name),
                    Some(span.clone()),
                )
            })?;
            conflict_columns.push(pg_col.to_owned());
        }

        let mut update_columns = Vec::new();
        for assign in &ups.set {
            let pg_col = entity.resolve_column_name(&assign.name).ok_or_else(|| {
                IrError::new(
                    format!(
                        "unknown column `{}` in upsert `set` on `{}`",
                        assign.name, entity.name
                    ),
                    Some(assign.span.clone()),
                )
            })?;
            let val = self.lower_expr(&assign.value)?;
            update_columns.push(IrColumnAssign {
                column: pg_col.to_owned(),
                value: val,
            });
        }

        let returning_alias = self.fresh_alias("t");
        let returning = self.lower_returning(&ups.returning, entity, &returning_alias)?;

        Ok(IrUpsert {
            entity: entity.name.clone(),
            table: entity.table_name.clone(),
            pk_column: entity.pk_column().column_name.clone(),
            returning_alias,
            columns,
            conflict_columns,
            update_columns,
            returning,
        })
    }

    fn lower_delete(&mut self, del: &ast::DeleteStmt, span: Span) -> Result<IrDelete, IrError> {
        let source = self.lower_source(&del.source)?;
        let entity_name = source.entity_name().to_owned();
        let entity = self.get_entity(&entity_name, Some(span))?;
        let alias = self.fresh_alias("t");

        self.frames.push(QueryFrame::new());
        self.push_scope();
        self.bind(
            del.binding.clone(),
            Binding::EntityRow {
                entity: entity.name.clone(),
                alias: alias.clone(),
                nullable: false,
            },
        );

        let mut filters = Vec::new();
        if self.options.apply_policies {
            self.inject_policies(entity, PolicyAction::Delete, &alias, &mut filters)?;
        }
        for f in &del.filters {
            let cond = self.lower_expr(f)?;
            ensure_bool_or_any(&cond, &f.span)?;
            filters.push(cond);
        }

        let returning = self.lower_returning(&del.returning, entity, &alias)?;
        self.pop_scope();
        let frame = self.frames.pop().expect("delete frame balanced");

        Ok(IrDelete {
            entity: entity.name.clone(),
            table: entity.table_name.clone(),
            alias,
            joins: frame.joins,
            filters,
            returning,
        })
    }

    fn lower_single_link_value(
        &mut self,
        link: &SingleLinkField,
        expr: &Spanned<Expr>,
    ) -> Result<TypedExpr, IrError> {
        let val = self.lower_expr(expr)?;
        if let IrType::Entity(ref ent) = val.ty
            && ent != &link.target_type
        {
            return Err(IrError::new(
                format!(
                    "type mismatch on link `{}`: expected `{}`, found `{ent}`",
                    link.name, link.target_type
                ),
                Some(expr.span.clone()),
            ));
        }
        Ok(val)
    }

    fn lower_multi_link_mutation(
        &mut self,
        link: &MultiLinkField,
        expr: &Spanned<Expr>,
        is_insert: bool,
    ) -> Result<IrMultiLinkMut, IrError> {
        let (op, target_expr) = match &expr.node {
            Expr::Call { callee, args } => {
                if let Expr::Ident(fn_name) = &callee.node
                    && matches!(fn_name.as_str(), "add" | "remove")
                {
                    if is_insert && fn_name == "remove" {
                        return Err(IrError::new(
                            "`remove(...)` is not valid in an `insert`",
                            Some(expr.span.clone()),
                        ));
                    }
                    if args.len() != 1 {
                        return Err(IrError::new(
                            format!("`{fn_name}(...)` expects 1 target query argument"),
                            Some(expr.span.clone()),
                        ));
                    }
                    let op = if fn_name == "add" {
                        MultiLinkMutOp::Add
                    } else {
                        MultiLinkMutOp::Remove
                    };
                    (op, &args[0])
                } else {
                    (MultiLinkMutOp::Set, expr)
                }
            }
            _ => (MultiLinkMutOp::Set, expr),
        };

        let lowered = self.lower_expr(target_expr)?;
        let IrExpr::QuerySubquery(target_q) = lowered.expr else {
            return Err(IrError::new(
                format!(
                    "multi-link `{}` assignment expects a query selecting `{}` entities",
                    link.name, link.target_type
                ),
                Some(target_expr.span.clone()),
            ));
        };

        if target_q.source.entity_name() != link.target_type {
            return Err(IrError::new(
                format!(
                    "multi-link `{}` expects `{}`, found `{}`",
                    link.name,
                    link.target_type,
                    target_q.source.entity_name()
                ),
                Some(target_expr.span.clone()),
            ));
        }

        Ok(IrMultiLinkMut {
            join_table: link.join_table.clone(),
            source_column: link.source_column.clone(),
            target_column: link.target_column.clone(),
            op,
            targets: *target_q,
        })
    }

    fn lower_returning(
        &mut self,
        returning: &Option<SelectClause>,
        entity: &'a EntityType,
        alias: &str,
    ) -> Result<Option<IrSelect>, IrError> {
        let Some(ret) = returning else {
            return Ok(None);
        };
        let sel = match ret {
            SelectClause::Shape(shape) => {
                IrSelect::Shape(self.lower_shape(shape, entity, alias)?)
            }
            SelectClause::Expr(expr) => IrSelect::Expr(Box::new(self.lower_expr(expr)?)),
        };
        Ok(Some(sel))
    }

    fn hint_param_for_field(&mut self, val: &TypedExpr, field_ty: &IrType) {
        if let IrExpr::Param { index, .. } = &val.expr
            && self.params[index - 1].inferred_ty.is_none()
        {
            self.params[index - 1].inferred_ty = Some(field_ty.clone());
        }
    }
}

// ============================================================================
// Helpers
// ============================================================================

fn ensure_bool_or_any(expr: &TypedExpr, span: &Span) -> Result<(), IrError> {
    match &expr.ty {
        IrType::Scalar(ScalarType::Bool) | IrType::Any => Ok(()),
        other => Err(IrError::new(
            format!("expected boolean expression, found `{other:?}`"),
            Some(span.clone()),
        )),
    }
}

fn extract_single_lambda(expr: &Spanned<Expr>) -> Result<(&str, &Spanned<Expr>), IrError> {
    match &expr.node {
        Expr::Lambda { params, body } if params.len() == 1 => Ok((params[0].as_str(), body)),
        _ => Err(IrError::new(
            "expected single-parameter lambda `x => expr`",
            Some(expr.span.clone()),
        )),
    }
}

fn parse_agg_func(method: &str, span: &Span) -> Result<AggFunc, IrError> {
    match method {
        "count" => Ok(AggFunc::Count),
        "sum" => Ok(AggFunc::Sum),
        "avg" => Ok(AggFunc::Avg),
        "min" => Ok(AggFunc::Min),
        "max" => Ok(AggFunc::Max),
        other => Err(IrError::new(
            format!("unknown aggregate `{other}`"),
            Some(span.clone()),
        )),
    }
}

fn agg_return_type(func: AggFunc, arg_ty: &IrType) -> IrType {
    match func {
        AggFunc::Count => IrType::Scalar(ScalarType::Int),
        AggFunc::Avg => IrType::Scalar(ScalarType::Float),
        AggFunc::Sum | AggFunc::Min | AggFunc::Max => arg_ty.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        .expect("test catalog failed")
    }

    #[test]
    fn lowers_deep_graph_query_with_outer_scope_and_disambiguation() {
        let catalog = test_catalog();
        let prog = lower_query(
            &catalog,
            r#"
            from u in User
            where u.id == $me && "rust" in u.tags && u.role in [Role.Admin, Role.Mod]
            where u.posts.any(p => p.published && p.views > 100)
            where u.is_adult
            order by u.created_at desc
            limit 20
            select {
                *,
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
        .expect("lowering failed");

        // Parameter `$me` collected and inferred as UUID
        assert_eq!(prog.params.len(), 1);
        assert_eq!(prog.params[0].name, "me");
        assert_eq!(prog.params[0].index, 1);
        assert_eq!(
            prog.params[0].inferred_ty,
            Some(IrType::Scalar(ScalarType::Uuid))
        );

        let IrStatement::Query(q) = &prog.statements[0] else {
            panic!("expected query");
        };
        // `u.best_friend?.name` created 1 deduplicated LEFT JOIN on `user`
        assert_eq!(q.joins.len(), 1);
        assert_eq!(q.joins[0].join_kind, JoinKind::Left);
        assert_eq!(q.joins[0].left_column, "best_friend_id");

        // 3 filters: compound `where`, `.any(...)`, and inlined `u.is_adult` (`u.age >= 18`)
        assert_eq!(q.filters.len(), 3);
        assert!(matches!(q.filters[1].expr, IrExpr::Exists { negated: false, .. }));
        assert!(matches!(
            q.filters[2].expr,
            IrExpr::Binary {
                op: BinaryOp::GtEq,
                ..
            }
        ));

        // Shape expanded `*` (8 scalar/value columns on User) + 4 computed fields = 12
        let IrSelect::Shape(shape) = &q.select else {
            panic!("expected shape");
        };
        assert_eq!(shape.fields.len(), 12);
        assert!(matches!(
            shape.fields.iter().find(|f| f.key == "top_posts").unwrap().value,
            IrShapeValue::MultiObject(_)
        ));
    }

    #[test]
    fn enforces_optional_chaining_null_safety() {
        let catalog = test_catalog();
        // Accessing `.name` on optional `User?` without `?.` must fail!
        let err = lower_query(
            &catalog,
            "from u in User select { x: u.best_friend.name }",
            &LowerOptions::default(),
        )
        .unwrap_err();
        assert!(err.message.contains("?.name"));

        // With `?.` it succeeds and produces a nullable string
        let prog = lower_query(
            &catalog,
            "from u in User select { x: u.best_friend?.name }",
            &LowerOptions::default(),
        )
        .expect("optional chaining should succeed");
        let IrStatement::Query(q) = &prog.statements[0] else {
            panic!("expected query");
        };
        let IrSelect::Shape(shape) = &q.select else {
            panic!("expected shape");
        };
        let IrShapeValue::Expr(ref e) = shape.fields[0].value else {
            panic!("expected expr");
        };
        assert!(e.nullable);
        assert_eq!(e.ty, IrType::Scalar(ScalarType::Str));
    }

    #[test]
    fn injects_access_policies_when_enabled() {
        let catalog = test_catalog();
        let prog = lower_query(
            &catalog,
            "from p in Post select { id, title }",
            &LowerOptions {
                apply_policies: true,
            },
        )
        .expect("policy lowering failed");

        let IrStatement::Query(q) = &prog.statements[0] else {
            panic!("expected query");
        };
        // `policy read(p, ctx) => p.published || p.author.id == ctx.user_id`
        assert_eq!(q.filters.len(), 1);
        // Fast-path FK optimization: `p.author.id` did NOT require a JOIN!
        assert!(q.joins.is_empty());
        assert_eq!(prog.params.len(), 1);
        assert_eq!(prog.params[0].name, "__ctx_user_id");
    }

    #[test]
    fn lowers_group_by_recurse_and_mutations() {
        let catalog = test_catalog();

        // Group by + aggregate
        let g = lower_query(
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
        .expect("group by failed");
        let IrStatement::Query(gq) = &g.statements[0] else {
            panic!("expected query");
        };
        assert_eq!(gq.group_by.len(), 1);
        assert_eq!(gq.joins.len(), 1); // INNER JOIN user for `p.author.name`
        assert_eq!(gq.joins[0].join_kind, JoinKind::Inner);

        // Recurse
        let r = lower_query(
            &catalog,
            r#"
            from c in Comment
            where c.id == $root
            recurse(c.replies, max_depth: 5)
            select { id, body }
            "#,
            &LowerOptions::default(),
        )
        .expect("recurse failed");
        let IrStatement::Query(rq) = &r.statements[0] else {
            panic!("expected query");
        };
        assert!(matches!(
            rq.recurse.as_ref().unwrap().step,
            IrRecurseStep::BackLinkOneToMany { ref fk_column, .. } if fk_column == "parent_id"
        ));

        // Let + Insert + Update (with multi-link `add`) + Delete
        let script = lower_script(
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

            delete u in User
            where u.id == $uid
            returning { id }
            "#,
            &LowerOptions::default(),
        )
        .expect("mutation script failed");

        assert_eq!(script.statements.len(), 3);
        let IrStatement::Update(upd) = &script.statements[1] else {
            panic!("expected update");
        };
        assert_eq!(upd.columns.len(), 2);
        assert_eq!(upd.multi_links.len(), 1);
        assert_eq!(upd.multi_links[0].op, MultiLinkMutOp::Add);
        assert_eq!(upd.multi_links[0].join_table, "user_friends");
    }
}
