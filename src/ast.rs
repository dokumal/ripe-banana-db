use crate::lexer::Span;

// ============================================================================
// Shared Expression AST (used by both EdgeQL and SDL)
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct Spanned<T> {
    pub node: T,
    pub span: Span,
}

impl<T> Spanned<T> {
    pub fn new(node: T, span: Span) -> Self {
        Self { node, span }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Or,
    And,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    In,
    Coalesce,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeRef {
    Named(String),
    List(Box<TypeRef>),
    Optional(Box<TypeRef>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Literal(Literal),
    Ident(String),
    SelfRef,
    Param(String),
    List(Vec<Spanned<Expr>>),
    Object(Vec<FieldAssign>),
    Unary {
        op: UnaryOp,
        expr: Box<Spanned<Expr>>,
    },
    Binary {
        left: Box<Spanned<Expr>>,
        op: BinaryOp,
        right: Box<Spanned<Expr>>,
    },
    FieldAccess {
        target: Box<Spanned<Expr>>,
        field: String,
        optional: bool,
    },
    MethodCall {
        target: Box<Spanned<Expr>>,
        method: String,
        args: Vec<Spanned<Expr>>,
        optional: bool,
    },
    Call {
        callee: Box<Spanned<Expr>>,
        args: Vec<Spanned<Expr>>,
    },
    Index {
        target: Box<Spanned<Expr>>,
        index: Box<Spanned<Expr>>,
    },
    Cast {
        expr: Box<Spanned<Expr>>,
        ty: TypeRef,
    },
    Unwrap(Box<Spanned<Expr>>),
    Lambda {
        params: Vec<String>,
        body: Box<Spanned<Expr>>,
    },
    Query(Box<Query>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldAssign {
    pub name: String,
    pub value: Spanned<Expr>,
    pub span: Span,
}

// ============================================================================
// SDL AST (Schema Definition Language)
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct SchemaFile {
    pub schema_name: Option<String>,
    pub items: Vec<Spanned<SchemaItem>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SchemaItem {
    Mixin(MixinDef),
    Enum(EnumDef),
    Struct(StructDef),
    Type(TypeDef),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MixinDef {
    pub name: String,
    pub members: Vec<Spanned<TypeMember>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDef {
    pub name: String,
    pub variants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<Spanned<FieldDef>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeDef {
    pub name: String,
    pub mixins: Vec<String>,
    pub members: Vec<Spanned<TypeMember>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeMember {
    Field(FieldDef),
    Computed(ComputedFieldDef),
    Policy(PolicyDef),
    Attribute(Attribute),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDef {
    pub name: String,
    pub ty: TypeRef,
    pub default: Option<Spanned<Expr>>,
    pub via: Option<ViaLink>,
    pub attributes: Vec<Spanned<Attribute>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViaLink {
    pub target_type: String,
    pub target_field: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComputedFieldDef {
    pub name: String,
    pub expr: Spanned<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PolicyDef {
    pub action: String,
    pub params: Vec<String>,
    pub expr: Spanned<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub args: Vec<AttrArg>,
    pub where_clause: Option<Spanned<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttrArg {
    pub expr: Spanned<Expr>,
    pub direction: Option<SortDir>,
}

// ============================================================================
// EdgeQL (Variant 2) AST
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderItem {
    pub expr: Spanned<Expr>,
    pub direction: SortDir,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RecurseClause {
    pub relation: Spanned<Expr>,
    pub max_depth: Option<Spanned<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub distinct: bool,
    pub binding: String,
    pub source: Spanned<Expr>,
    pub filters: Vec<Spanned<Expr>>,
    pub recurse: Option<RecurseClause>,
    pub group_by: Vec<Spanned<Expr>>,
    pub order_by: Vec<OrderItem>,
    pub limit: Option<Spanned<Expr>>,
    pub offset: Option<Spanned<Expr>>,
    pub select: Option<SelectClause>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectClause {
    Shape(Shape),
    Expr(Spanned<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub fields: Vec<Spanned<ShapeField>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ShapeField {
    /// `*` (all scalar fields of the current model)
    Wildcard,
    /// `name` (direct field projection)
    Field(String),
    /// `author: { id, name }` (nested shape projection)
    Nested { name: String, shape: Shape },
    /// `alias: expr` (computed field or nested `from ...` subquery)
    Computed { alias: String, expr: Spanned<Expr> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    Let {
        name: String,
        value: Spanned<Expr>,
        span: Span,
    },
    Query(Spanned<Query>),
    Insert(Spanned<InsertStmt>),
    Update(Spanned<UpdateStmt>),
    Upsert(Spanned<UpsertStmt>),
    Delete(Spanned<DeleteStmt>),
    Expr(Spanned<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct InsertStmt {
    pub target: String,
    pub fields: Vec<FieldAssign>,
    pub returning: Option<SelectClause>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateStmt {
    pub binding: String,
    pub source: Spanned<Expr>,
    pub filters: Vec<Spanned<Expr>>,
    pub set: Vec<FieldAssign>,
    pub returning: Option<SelectClause>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpsertStmt {
    pub target: String,
    pub fields: Vec<FieldAssign>,
    pub conflict_fields: Vec<String>,
    pub set: Vec<FieldAssign>,
    pub returning: Option<SelectClause>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeleteStmt {
    pub binding: String,
    pub source: Spanned<Expr>,
    pub filters: Vec<Spanned<Expr>>,
    pub returning: Option<SelectClause>,
}
