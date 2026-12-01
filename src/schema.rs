use crate::ast::{
    Attribute, Expr, FieldDef, Literal, MixinDef, PolicyDef, SchemaFile, SchemaItem, SortDir,
    Spanned, StructDef, TypeDef, TypeMember, TypeRef,
};
use crate::lexer::{Span, line_col};
use crate::parser::{ParseError, parse_schema};
use std::collections::{BTreeMap, HashSet};
use std::fmt;

// ============================================================================
// Errors
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError {
    pub message: String,
    pub span: Option<Span>,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

impl SchemaError {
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

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.line, self.column) {
            (Some(line), Some(col)) => {
                write!(f, "schema error at {line}:{col}: {}", self.message)
            }
            _ => write!(f, "schema error: {}", self.message),
        }
    }
}

impl std::error::Error for SchemaError {}

impl From<ParseError> for SchemaError {
    fn from(err: ParseError) -> Self {
        Self {
            message: err.message,
            span: Some(err.span),
            line: Some(err.line),
            column: Some(err.column),
        }
    }
}

// ============================================================================
// Resolved Schema IR (Catalog)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScalarType {
    Str,
    Int,
    Int32,
    Float,
    Decimal,
    Bool,
    Uuid,
    Timestamptz,
    Date,
    Bytes,
    Json,
}

impl ScalarType {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "str" | "text" => Some(Self::Str),
            "int" | "int64" | "bigint" => Some(Self::Int),
            "int32" => Some(Self::Int32),
            "float" | "float64" => Some(Self::Float),
            "decimal" | "numeric" => Some(Self::Decimal),
            "bool" => Some(Self::Bool),
            "uuid" => Some(Self::Uuid),
            "timestamptz" | "datetime" => Some(Self::Timestamptz),
            "date" => Some(Self::Date),
            "bytes" => Some(Self::Bytes),
            "json" | "jsonb" => Some(Self::Json),
            _ => None,
        }
    }

    pub fn pg_type(self) -> &'static str {
        match self {
            Self::Str => "TEXT",
            Self::Int => "BIGINT",
            Self::Int32 => "INTEGER",
            Self::Float => "DOUBLE PRECISION",
            Self::Decimal => "NUMERIC",
            Self::Bool => "BOOLEAN",
            Self::Uuid => "UUID",
            Self::Timestamptz => "TIMESTAMPTZ",
            Self::Date => "DATE",
            Self::Bytes => "BYTEA",
            Self::Json => "JSONB",
        }
    }

    pub fn is_integer(self) -> bool {
        matches!(self, Self::Int | Self::Int32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueType {
    Scalar(ScalarType),
    Enum(String),
    Struct(String),
    List(Box<ValueType>),
}

impl ValueType {
    /// Returns the Postgres column type name for this value type.
    pub fn pg_type(&self) -> String {
        match self {
            ValueType::Scalar(s) => s.pg_type().to_owned(),
            // Enums are stored as TEXT + CHECK constraint (or native PG enum);
            // storing as TEXT makes schema migrations painless.
            ValueType::Enum(_) => "TEXT".to_owned(),
            ValueType::Struct(_) => "JSONB".to_owned(),
            ValueType::List(inner) => match inner.as_ref() {
                ValueType::Scalar(s) => format!("{}[]", s.pg_type()),
                ValueType::Enum(_) => "TEXT[]".to_owned(),
                // Nested lists or lists of structs are stored cleanly as JSONB arrays
                ValueType::Struct(_) | ValueType::List(_) => "JSONB".to_owned(),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnDelete {
    Restrict,
    Cascade,
    SetNull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexMethod {
    BTree,
    Gin,
    Hash,
}

impl IndexMethod {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "btree" => Some(Self::BTree),
            "gin" => Some(Self::Gin),
            "hash" => Some(Self::Hash),
            _ => None,
        }
    }

    pub fn pg_name(self) -> &'static str {
        match self {
            Self::BTree => "btree",
            Self::Gin => "gin",
            Self::Hash => "hash",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyAction {
    Read,
    Insert,
    Update,
    Delete,
    All,
}

impl PolicyAction {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "read" | "select" => Some(Self::Read),
            "insert" | "create" => Some(Self::Insert),
            "update" => Some(Self::Update),
            "delete" => Some(Self::Delete),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumType {
    pub name: String,
    pub variants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructField {
    pub name: String,
    pub ty: ValueType,
    pub nullable: bool,
    pub default: Option<Spanned<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructType {
    pub name: String,
    pub fields: Vec<StructField>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnField {
    pub name: String,
    pub column_name: String,
    pub ty: ValueType,
    pub nullable: bool,
    pub is_id: bool,
    pub auto_increment: bool,
    pub unique: bool,
    pub index: Option<IndexMethod>,
    pub default: Option<Spanned<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SingleLinkField {
    pub name: String,
    pub column_name: String,
    pub target_type: String,
    pub nullable: bool,
    pub unique: bool,
    pub on_delete: OnDelete,
    pub index: Option<IndexMethod>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MultiLinkField {
    pub name: String,
    pub target_type: String,
    pub join_table: String,
    pub source_column: String,
    pub target_column: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BackLinkKind {
    /// Target has a `SingleLink` (FK column) pointing to this entity (`1:n`).
    OneToMany {
        fk_table: String,
        fk_column: String,
    },
    /// Target has a `@unique` `SingleLink` pointing to this entity (`1:1`).
    OneToOne {
        fk_table: String,
        fk_column: String,
    },
    /// Target has a `MultiLink` (join table) pointing to this entity (`n:m` reverse).
    ManyToMany {
        join_table: String,
        self_column: String,
        target_column: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct BackLinkField {
    pub name: String,
    pub target_type: String,
    pub target_field: String,
    pub is_list: bool,
    pub kind: BackLinkKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComputedField {
    pub name: String,
    pub expr: Spanned<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EntityField {
    Column(ColumnField),
    SingleLink(SingleLinkField),
    MultiLink(MultiLinkField),
    BackLink(BackLinkField),
    Computed(ComputedField),
}

impl EntityField {
    pub fn name(&self) -> &str {
        match self {
            EntityField::Column(f) => &f.name,
            EntityField::SingleLink(f) => &f.name,
            EntityField::MultiLink(f) => &f.name,
            EntityField::BackLink(f) => &f.name,
            EntityField::Computed(f) => &f.name,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexColumn {
    pub column_name: String,
    pub direction: SortDir,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexDef {
    pub name: String,
    pub method: IndexMethod,
    pub columns: Vec<IndexColumn>,
    pub unique: bool,
    pub where_clause: Option<Spanned<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CheckConstraint {
    pub name: String,
    pub expr: Spanned<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPolicy {
    pub action: PolicyAction,
    pub row_param: String,
    pub ctx_param: Option<String>,
    pub expr: Spanned<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntityType {
    pub name: String,
    pub table_name: String,
    pub pk_field: String,
    pub fields: Vec<EntityField>,
    pub indexes: Vec<IndexDef>,
    pub checks: Vec<CheckConstraint>,
    pub policies: Vec<ResolvedPolicy>,
}

impl EntityType {
    pub fn get_field(&self, name: &str) -> Option<&EntityField> {
        self.fields.iter().find(|f| f.name() == name)
    }

    pub fn pk_column(&self) -> &ColumnField {
        self.fields
            .iter()
            .find_map(|f| match f {
                EntityField::Column(c) if c.name == self.pk_field => Some(c),
                _ => None,
            })
            .expect("entity always has a primary key column")
    }

    /// Resolves an SDL field name to its physical Postgres column name (works for columns and single links).
    pub fn resolve_column_name(&self, field_name: &str) -> Option<&str> {
        match self.get_field(field_name)? {
            EntityField::Column(c) => Some(&c.column_name),
            EntityField::SingleLink(l) => Some(&l.column_name),
            _ => None,
        }
    }

    pub fn columns(&self) -> impl Iterator<Item = &ColumnField> {
        self.fields.iter().filter_map(|f| match f {
            EntityField::Column(c) => Some(c),
            _ => None,
        })
    }

    pub fn single_links(&self) -> impl Iterator<Item = &SingleLinkField> {
        self.fields.iter().filter_map(|f| match f {
            EntityField::SingleLink(l) => Some(l),
            _ => None,
        })
    }

    pub fn multi_links(&self) -> impl Iterator<Item = &MultiLinkField> {
        self.fields.iter().filter_map(|f| match f {
            EntityField::MultiLink(l) => Some(l),
            _ => None,
        })
    }

    pub fn back_links(&self) -> impl Iterator<Item = &BackLinkField> {
        self.fields.iter().filter_map(|f| match f {
            EntityField::BackLink(l) => Some(l),
            _ => None,
        })
    }

    pub fn computed_fields(&self) -> impl Iterator<Item = &ComputedField> {
        self.fields.iter().filter_map(|f| match f {
            EntityField::Computed(c) => Some(c),
            _ => None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    pub schema_name: String,
    pub enums: BTreeMap<String, EnumType>,
    pub structs: BTreeMap<String, StructType>,
    pub types: BTreeMap<String, EntityType>,
    /// Preserves SDL declaration order for deterministic DDL output.
    pub type_order: Vec<String>,
}

impl Catalog {
    pub fn from_source(source: &str) -> Result<Self, SchemaError> {
        let ast = parse_schema(source)?;
        Self::from_ast(&ast).map_err(|e| e.with_source(source))
    }

    pub fn from_ast(file: &SchemaFile) -> Result<Self, SchemaError> {
        Resolver::resolve(file)
    }

    pub fn get_type(&self, name: &str) -> Option<&EntityType> {
        self.types.get(name)
    }

    pub fn get_enum(&self, name: &str) -> Option<&EnumType> {
        self.enums.get(name)
    }

    pub fn get_struct(&self, name: &str) -> Option<&StructType> {
        self.structs.get(name)
    }

    pub fn ordered_types(&self) -> impl Iterator<Item = &EntityType> {
        self.type_order
            .iter()
            .filter_map(|name| self.types.get(name))
    }
}

// ============================================================================
// Multi-Pass Schema Resolver
// ============================================================================

struct PendingBackLink {
    owner_type: String,
    field_name: String,
    target_type: String,
    target_field: String,
    is_list: bool,
    nullable: bool,
    span: Span,
}

struct PendingDirective {
    owner_type: String,
    attr: Attribute,
    span: Span,
}

struct Resolver<'a> {
    mixins: BTreeMap<String, &'a MixinDef>,
    enums: BTreeMap<String, EnumType>,
    raw_structs: BTreeMap<String, (&'a StructDef, Span)>,
    raw_types: BTreeMap<String, (&'a TypeDef, Span)>,
    type_order: Vec<String>,
    structs: BTreeMap<String, StructType>,
    types: BTreeMap<String, EntityType>,
    pending_backlinks: Vec<PendingBackLink>,
    pending_directives: Vec<PendingDirective>,
}

impl<'a> Resolver<'a> {
    fn resolve(file: &'a SchemaFile) -> Result<Catalog, SchemaError> {
        let mut r = Self {
            mixins: BTreeMap::new(),
            enums: BTreeMap::new(),
            raw_structs: BTreeMap::new(),
            raw_types: BTreeMap::new(),
            type_order: Vec::new(),
            structs: BTreeMap::new(),
            types: BTreeMap::new(),
            pending_backlinks: Vec::new(),
            pending_directives: Vec::new(),
        };

        // Pass 1: Register all top-level item names and check for duplicates.
        r.collect_declarations(file)?;

        // Pass 2: Resolve struct fields (value types only, no entity links or cycles).
        r.resolve_structs()?;

        // Pass 3: Flatten mixins and resolve entity fields, computed fields, and policies.
        r.resolve_entities()?;

        // Pass 4: Resolve `via` backlinks against now-known owning links.
        r.resolve_backlinks()?;

        // Pass 5: Resolve type-level directives (@index, @unique, @check) against final columns.
        r.resolve_directives()?;

        Ok(Catalog {
            schema_name: file
                .schema_name
                .clone()
                .unwrap_or_else(|| "public".to_owned()),
            enums: r.enums,
            structs: r.structs,
            types: r.types,
            type_order: r.type_order,
        })
    }

    fn collect_declarations(&mut self, file: &'a SchemaFile) -> Result<(), SchemaError> {
        let mut all_names = HashSet::new();

        for item in &file.items {
            let name = match &item.node {
                SchemaItem::Mixin(m) => &m.name,
                SchemaItem::Enum(e) => &e.name,
                SchemaItem::Struct(s) => &s.name,
                SchemaItem::Type(t) => &t.name,
            };

            if ScalarType::from_name(name).is_some() {
                return Err(SchemaError::new(
                    format!("cannot redefine built-in scalar type `{name}`"),
                    Some(item.span.clone()),
                ));
            }
            if !all_names.insert(name.clone()) {
                return Err(SchemaError::new(
                    format!("duplicate schema declaration `{name}`"),
                    Some(item.span.clone()),
                ));
            }

            match &item.node {
                SchemaItem::Mixin(m) => {
                    self.mixins.insert(m.name.clone(), m);
                }
                SchemaItem::Enum(e) => {
                    if e.variants.is_empty() {
                        return Err(SchemaError::new(
                            format!("enum `{}` must declare at least one variant", e.name),
                            Some(item.span.clone()),
                        ));
                    }
                    let mut seen_variants = HashSet::new();
                    for v in &e.variants {
                        if !seen_variants.insert(v.as_str()) {
                            return Err(SchemaError::new(
                                format!("duplicate variant `{v}` in enum `{}`", e.name),
                                Some(item.span.clone()),
                            ));
                        }
                    }
                    self.enums.insert(
                        e.name.clone(),
                        EnumType {
                            name: e.name.clone(),
                            variants: e.variants.clone(),
                        },
                    );
                }
                SchemaItem::Struct(s) => {
                    self.raw_structs.insert(s.name.clone(), (s, item.span.clone()));
                }
                SchemaItem::Type(t) => {
                    self.type_order.push(t.name.clone());
                    self.raw_types.insert(t.name.clone(), (t, item.span.clone()));
                }
            }
        }

        Ok(())
    }

    fn resolve_structs(&mut self) -> Result<(), SchemaError> {
        let struct_names: Vec<String> = self.raw_structs.keys().cloned().collect();
        for name in &struct_names {
            let (def, _) = self.raw_structs[name];
            let mut seen = HashSet::new();
            let mut fields = Vec::new();

            for field in &def.fields {
                if !seen.insert(field.node.name.clone()) {
                    return Err(SchemaError::new(
                        format!("duplicate field `{}` in struct `{name}`", field.node.name),
                        Some(field.span.clone()),
                    ));
                }
                if field.node.via.is_some() {
                    return Err(SchemaError::new(
                        format!(
                            "`via` links are not allowed on struct field `{name}.{}`",
                            field.node.name
                        ),
                        Some(field.span.clone()),
                    ));
                }
                if !field.node.attributes.is_empty() {
                    return Err(SchemaError::new(
                        format!(
                            "attributes are not supported on struct field `{name}.{}`",
                            field.node.name
                        ),
                        Some(field.span.clone()),
                    ));
                }
                let (ty, nullable) =
                    self.resolve_value_type(&field.node.ty, &field.span, Some(name))?;
                fields.push(StructField {
                    name: field.node.name.clone(),
                    ty,
                    nullable,
                    default: field.node.default.clone(),
                });
            }

            self.structs.insert(
                name.clone(),
                StructType {
                    name: name.clone(),
                    fields,
                },
            );
        }

        // Check for cyclic struct definitions (e.g. struct A { b: B }, struct B { a: A })
        let mut state: BTreeMap<String, u8> = BTreeMap::new(); // 0=unvisited, 1=visiting, 2=done
        for name in &struct_names {
            self.check_struct_cycle(name, &mut state)?;
        }

        Ok(())
    }

    fn check_struct_cycle(
        &self,
        name: &str,
        state: &mut BTreeMap<String, u8>,
    ) -> Result<(), SchemaError> {
        match state.get(name).copied().unwrap_or(0) {
            2 => return Ok(()),
            1 => {
                let span = self.raw_structs.get(name).map(|(_, s)| s.clone());
                return Err(SchemaError::new(
                    format!("cyclic struct definition involving `{name}`"),
                    span,
                ));
            }
            _ => {}
        }
        state.insert(name.to_owned(), 1);
        if let Some(st) = self.structs.get(name) {
            for field in &st.fields {
                if let Some(dep) = referenced_struct(&field.ty) {
                    self.check_struct_cycle(dep, state)?;
                }
            }
        }
        state.insert(name.to_owned(), 2);
        Ok(())
    }

    fn resolve_value_type(
        &self,
        ty: &TypeRef,
        span: &Span,
        in_struct: Option<&str>,
    ) -> Result<(ValueType, bool), SchemaError> {
        let (inner, nullable) = unwrap_optional(ty);
        let val_ty = self.resolve_non_optional_value_type(inner, span, in_struct)?;
        Ok((val_ty, nullable))
    }

    fn resolve_non_optional_value_type(
        &self,
        ty: &TypeRef,
        span: &Span,
        in_struct: Option<&str>,
    ) -> Result<ValueType, SchemaError> {
        match ty {
            TypeRef::Named(name) => {
                if let Some(scalar) = ScalarType::from_name(name) {
                    Ok(ValueType::Scalar(scalar))
                } else if self.enums.contains_key(name) {
                    Ok(ValueType::Enum(name.clone()))
                } else if self.raw_structs.contains_key(name) {
                    Ok(ValueType::Struct(name.clone()))
                } else if self.raw_types.contains_key(name) {
                    let ctx = in_struct
                        .map(|s| format!("struct `{s}` cannot contain entity link to `{name}`"))
                        .unwrap_or_else(|| format!("expected value type, found entity `{name}`"));
                    Err(SchemaError::new(ctx, Some(span.clone())))
                } else {
                    Err(SchemaError::new(
                        format!("unknown type `{name}`"),
                        Some(span.clone()),
                    ))
                }
            }
            TypeRef::List(elem) => {
                let (elem_inner, elem_nullable) = unwrap_optional(elem);
                if elem_nullable {
                    return Err(SchemaError::new(
                        "nullable elements inside list types (`[T?]`) are not supported",
                        Some(span.clone()),
                    ));
                }
                let resolved_elem =
                    self.resolve_non_optional_value_type(elem_inner, span, in_struct)?;
                Ok(ValueType::List(Box::new(resolved_elem)))
            }
            TypeRef::Optional(_) => Err(SchemaError::new(
                "redundant nested optional type (`T??`)",
                Some(span.clone()),
            )),
        }
    }

    fn resolve_entities(&mut self) -> Result<(), SchemaError> {
        let type_names = self.type_order.clone();

        for type_name in type_names {
            let (def, type_span) = {
                let (d, s) = &self.raw_types[&type_name];
                (*d, s.clone())
            };
            let table_name = to_snake_case(&def.name);

            // Collect members: mixins first (in declared order), then the type's own members.
            let mut combined_members: Vec<&Spanned<TypeMember>> = Vec::new();
            let mut used_mixins = HashSet::new();
            for mixin_name in &def.mixins {
                if !used_mixins.insert(mixin_name.as_str()) {
                    return Err(SchemaError::new(
                        format!(
                            "duplicate mixin `{mixin_name}` on type `{}`",
                            def.name
                        ),
                        Some(type_span.clone()),
                    ));
                }
                let Some(mixin) = self.mixins.get(mixin_name) else {
                    return Err(SchemaError::new(
                        format!("unknown mixin `{mixin_name}` on type `{}`", def.name),
                        Some(type_span.clone()),
                    ));
                };
                for m in &mixin.members {
                    combined_members.push(m);
                }
            }
            for m in &def.members {
                combined_members.push(m);
            }

            let mut fields: Vec<EntityField> = Vec::new();
            let mut policies: Vec<ResolvedPolicy> = Vec::new();
            let mut seen_names: HashSet<String> = HashSet::new();
            let mut explicit_pk: Option<String> = None;

            for member in combined_members {
                match &member.node {
                    TypeMember::Field(f) => {
                        if !seen_names.insert(f.name.clone()) {
                            return Err(SchemaError::new(
                                format!("duplicate field `{}` on type `{}`", f.name, def.name),
                                Some(member.span.clone()),
                            ));
                        }
                        if let Some(entity_field) = self.resolve_entity_field(
                            &def.name,
                            &table_name,
                            f,
                            &member.span,
                            &mut explicit_pk,
                        )? {
                            fields.push(entity_field);
                        }
                    }
                    TypeMember::Computed(c) => {
                        if !seen_names.insert(c.name.clone()) {
                            return Err(SchemaError::new(
                                format!(
                                    "duplicate member `{}` on type `{}`",
                                    c.name, def.name
                                ),
                                Some(member.span.clone()),
                            ));
                        }
                        fields.push(EntityField::Computed(ComputedField {
                            name: c.name.clone(),
                            expr: c.expr.clone(),
                        }));
                    }
                    TypeMember::Policy(p) => {
                        policies.push(self.resolve_policy(&def.name, p, &member.span)?);
                    }
                    TypeMember::Attribute(a) => {
                        self.pending_directives.push(PendingDirective {
                            owner_type: def.name.clone(),
                            attr: a.clone(),
                            span: member.span.clone(),
                        });
                    }
                }
            }

            // Inject implicit `id: uuid @id = uuidv7()` when no explicit `@id` was declared.
            let pk_field = match explicit_pk {
                Some(pk) => pk,
                None => {
                    if seen_names.contains("id") {
                        return Err(SchemaError::new(
                            format!(
                                "type `{}` defines field `id` without `@id`; annotate it with `@id` or rename it",
                                def.name
                            ),
                            Some(type_span.clone()),
                        ));
                    }
                    let implicit_id = ColumnField {
                        name: "id".to_owned(),
                        column_name: "id".to_owned(),
                        ty: ValueType::Scalar(ScalarType::Uuid),
                        nullable: false,
                        is_id: true,
                        auto_increment: false,
                        unique: false,
                        index: None,
                        default: Some(Spanned::new(
                            Expr::Call {
                                callee: Box::new(Spanned::new(
                                    Expr::Ident("uuidv7".to_owned()),
                                    0..0,
                                )),
                                args: vec![],
                            },
                            0..0,
                        )),
                    };
                    fields.insert(0, EntityField::Column(implicit_id));
                    "id".to_owned()
                }
            };

            self.types.insert(
                def.name.clone(),
                EntityType {
                    name: def.name.clone(),
                    table_name,
                    pk_field,
                    fields,
                    indexes: Vec::new(),
                    checks: Vec::new(),
                    policies,
                },
            );
        }

        Ok(())
    }

    fn resolve_entity_field(
        &mut self,
        owner_type: &str,
        owner_table: &str,
        field: &FieldDef,
        span: &Span,
        explicit_pk: &mut Option<String>,
    ) -> Result<Option<EntityField>, SchemaError> {
        let (inner_ty, nullable) = unwrap_optional(&field.ty);

        // Case 1: Backlink (`via Target.field`)
        if let Some(via) = &field.via {
            if field.default.is_some() {
                return Err(SchemaError::new(
                    format!("`via` link `{owner_type}.{}` cannot have a default value", field.name),
                    Some(span.clone()),
                ));
            }
            if !field.attributes.is_empty() {
                return Err(SchemaError::new(
                    format!("`via` link `{owner_type}.{}` cannot have field attributes", field.name),
                    Some(span.clone()),
                ));
            }
            let (target_name, is_list) = match inner_ty {
                TypeRef::List(elem) => match elem.as_ref() {
                    TypeRef::Named(name) => (name.as_str(), true),
                    _ => {
                        return Err(SchemaError::new(
                            format!("invalid target type on `via` link `{owner_type}.{}`", field.name),
                            Some(span.clone()),
                        ));
                    }
                },
                TypeRef::Named(name) => (name.as_str(), false),
                TypeRef::Optional(_) => {
                    return Err(SchemaError::new(
                        "redundant nested optional type",
                        Some(span.clone()),
                    ));
                }
            };

            if target_name != via.target_type {
                return Err(SchemaError::new(
                    format!(
                        "`via` target type `{}` does not match field type `{target_name}` on `{owner_type}.{}`",
                        via.target_type, field.name
                    ),
                    Some(via.span.clone()),
                ));
            }

            self.pending_backlinks.push(PendingBackLink {
                owner_type: owner_type.to_owned(),
                field_name: field.name.clone(),
                target_type: via.target_type.clone(),
                target_field: via.target_field.clone(),
                is_list,
                nullable,
                span: span.clone(),
            });
            return Ok(None);
        }

        // Case 2: Entity link (`Target` / `Target?` / `[Target]`)
        if let Some((target_entity, is_multi)) = self.as_entity_link_type(inner_ty, span)? {
            if field.default.is_some() {
                return Err(SchemaError::new(
                    format!("entity link `{owner_type}.{}` cannot have a default value", field.name),
                    Some(span.clone()),
                ));
            }

            if is_multi {
                if nullable {
                    return Err(SchemaError::new(
                        format!(
                            "multi-link `{owner_type}.{}` cannot be optional (`[T]?`); multi-links default to empty",
                            field.name
                        ),
                        Some(span.clone()),
                    ));
                }
                if !field.attributes.is_empty() {
                    return Err(SchemaError::new(
                        format!(
                            "attributes are not supported on multi-link `{owner_type}.{}`",
                            field.name
                        ),
                        Some(span.clone()),
                    ));
                }
                let join_table = format!("{}_{}", owner_table, to_snake_case(&field.name));
                return Ok(Some(EntityField::MultiLink(MultiLinkField {
                    name: field.name.clone(),
                    target_type: target_entity,
                    join_table,
                    source_column: "source_id".to_owned(),
                    target_column: "target_id".to_owned(),
                })));
            } else {
                let mut unique = false;
                let mut on_delete = OnDelete::Restrict;
                let mut index = None;

                for attr in &field.attributes {
                    match attr.node.name.as_str() {
                        "unique" => {
                            ensure_no_args(&attr.node, &attr.span)?;
                            unique = true;
                        }
                        "on_delete" => {
                            on_delete = parse_on_delete_attr(&attr.node, &attr.span)?;
                        }
                        "index" => {
                            index = Some(parse_inline_index_attr(&attr.node, &attr.span)?);
                        }
                        other => {
                            return Err(SchemaError::new(
                                format!(
                                    "unsupported attribute `@{other}` on link `{owner_type}.{}`",
                                    field.name
                                ),
                                Some(attr.span.clone()),
                            ));
                        }
                    }
                }

                if on_delete == OnDelete::SetNull && !nullable {
                    return Err(SchemaError::new(
                        format!(
                            "`@on_delete(set_null)` requires optional link `{target_entity}?` on `{owner_type}.{}`",
                            field.name
                        ),
                        Some(span.clone()),
                    ));
                }

                let column_name = format!("{}_id", to_snake_case(&field.name));
                return Ok(Some(EntityField::SingleLink(SingleLinkField {
                    name: field.name.clone(),
                    column_name,
                    target_type: target_entity,
                    nullable,
                    unique,
                    on_delete,
                    index,
                })));
            }
        }

        // Case 3: Regular column (scalar, enum, struct, or list of value types)
        let value_ty = self.resolve_non_optional_value_type(inner_ty, span, None)?;
        let mut is_id = false;
        let mut auto_increment = false;
        let mut unique = false;
        let mut index = None;

        for attr in &field.attributes {
            match attr.node.name.as_str() {
                "id" => {
                    ensure_no_args(&attr.node, &attr.span)?;
                    is_id = true;
                }
                "auto" => {
                    ensure_no_args(&attr.node, &attr.span)?;
                    auto_increment = true;
                }
                "unique" => {
                    ensure_no_args(&attr.node, &attr.span)?;
                    unique = true;
                }
                "index" => {
                    index = Some(parse_inline_index_attr(&attr.node, &attr.span)?);
                }
                other => {
                    return Err(SchemaError::new(
                        format!(
                            "unsupported attribute `@{other}` on field `{owner_type}.{}`",
                            field.name
                        ),
                        Some(attr.span.clone()),
                    ));
                }
            }
        }

        if is_id {
            if explicit_pk.is_some() {
                return Err(SchemaError::new(
                    format!("type `{owner_type}` declares multiple `@id` fields"),
                    Some(span.clone()),
                ));
            }
            if nullable {
                return Err(SchemaError::new(
                    format!("`@id` field `{owner_type}.{}` cannot be optional", field.name),
                    Some(span.clone()),
                ));
            }
            if !matches!(value_ty, ValueType::Scalar(_)) {
                return Err(SchemaError::new(
                    format!("`@id` field `{owner_type}.{}` must have a scalar type", field.name),
                    Some(span.clone()),
                ));
            }
            *explicit_pk = Some(field.name.clone());
        }

        if auto_increment {
            if !matches!(value_ty, ValueType::Scalar(s) if s.is_integer()) {
                return Err(SchemaError::new(
                    format!(
                        "`@auto` is only valid on integer fields (`{owner_type}.{}`)",
                        field.name
                    ),
                    Some(span.clone()),
                ));
            }
            if field.default.is_some() {
                return Err(SchemaError::new(
                    format!(
                        "`@auto` field `{owner_type}.{}` cannot also specify a default value",
                        field.name
                    ),
                    Some(span.clone()),
                ));
            }
        }

        Ok(Some(EntityField::Column(ColumnField {
            name: field.name.clone(),
            column_name: to_snake_case(&field.name),
            ty: value_ty,
            nullable,
            is_id,
            auto_increment,
            unique,
            index,
            default: field.default.clone(),
        })))
    }

    fn as_entity_link_type(
        &self,
        ty: &TypeRef,
        span: &Span,
    ) -> Result<Option<(String, bool)>, SchemaError> {
        match ty {
            TypeRef::Named(name) if self.raw_types.contains_key(name) => {
                Ok(Some((name.clone(), false)))
            }
            TypeRef::List(elem) => {
                let (elem_inner, elem_nullable) = unwrap_optional(elem);
                if let TypeRef::Named(name) = elem_inner
                    && self.raw_types.contains_key(name)
                {
                    if elem_nullable {
                        return Err(SchemaError::new(
                            "nullable entity elements inside list (`[Entity?]`) are not supported",
                            Some(span.clone()),
                        ));
                    }
                    return Ok(Some((name.clone(), true)));
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn resolve_policy(
        &self,
        owner_type: &str,
        policy: &PolicyDef,
        span: &Span,
    ) -> Result<ResolvedPolicy, SchemaError> {
        let Some(action) = PolicyAction::from_name(&policy.action) else {
            return Err(SchemaError::new(
                format!(
                    "unknown policy action `{}` on type `{owner_type}` (expected read, insert, update, delete, or all)",
                    policy.action
                ),
                Some(span.clone()),
            ));
        };
        if policy.params.is_empty() || policy.params.len() > 2 {
            return Err(SchemaError::new(
                format!(
                    "policy `{}` on type `{owner_type}` must take 1 or 2 parameters: (row) or (row, ctx)",
                    policy.action
                ),
                Some(span.clone()),
            ));
        }
        Ok(ResolvedPolicy {
            action,
            row_param: policy.params[0].clone(),
            ctx_param: policy.params.get(1).cloned(),
            expr: policy.expr.clone(),
        })
    }

    fn resolve_backlinks(&mut self) -> Result<(), SchemaError> {
        let pending = std::mem::take(&mut self.pending_backlinks);
        for pb in pending {
            let Some(target_entity) = self.types.get(&pb.target_type) else {
                return Err(SchemaError::new(
                    format!(
                        "`via` target type `{}` does not exist (referenced by `{}.{}`)",
                        pb.target_type, pb.owner_type, pb.field_name
                    ),
                    Some(pb.span),
                ));
            };

            let Some(target_field) = target_entity.get_field(&pb.target_field) else {
                return Err(SchemaError::new(
                    format!(
                        "`via` target field `{}.{}` does not exist (referenced by `{}.{}`)",
                        pb.target_type, pb.target_field, pb.owner_type, pb.field_name
                    ),
                    Some(pb.span),
                ));
            };

            let kind = match target_field {
                EntityField::SingleLink(link) => {
                    if link.target_type != pb.owner_type {
                        return Err(SchemaError::new(
                            format!(
                                "`via` target `{}.{}` points to `{}`, not `{}`",
                                pb.target_type, pb.target_field, link.target_type, pb.owner_type
                            ),
                            Some(pb.span),
                        ));
                    }
                    if link.unique {
                        if pb.is_list {
                            BackLinkKind::OneToMany {
                                fk_table: target_entity.table_name.clone(),
                                fk_column: link.column_name.clone(),
                            }
                        } else {
                            if !pb.nullable {
                                return Err(SchemaError::new(
                                    format!(
                                        "1:1 inverse link `{}.{}` must be optional (`{}?`)",
                                        pb.owner_type, pb.field_name, pb.target_type
                                    ),
                                    Some(pb.span),
                                ));
                            }
                            BackLinkKind::OneToOne {
                                fk_table: target_entity.table_name.clone(),
                                fk_column: link.column_name.clone(),
                            }
                        }
                    } else {
                        if !pb.is_list {
                            return Err(SchemaError::new(
                                format!(
                                    "inverse link `{}.{}` must be a list `[{}]` because `{}.{}` is not `@unique`",
                                    pb.owner_type,
                                    pb.field_name,
                                    pb.target_type,
                                    pb.target_type,
                                    pb.target_field
                                ),
                                Some(pb.span),
                            ));
                        }
                        BackLinkKind::OneToMany {
                            fk_table: target_entity.table_name.clone(),
                            fk_column: link.column_name.clone(),
                        }
                    }
                }
                EntityField::MultiLink(link) => {
                    if link.target_type != pb.owner_type {
                        return Err(SchemaError::new(
                            format!(
                                "`via` target `{}.{}` points to `{}`, not `{}`",
                                pb.target_type, pb.target_field, link.target_type, pb.owner_type
                            ),
                            Some(pb.span),
                        ));
                    }
                    if !pb.is_list {
                        return Err(SchemaError::new(
                            format!(
                                "inverse link `{}.{}` of multi-link `{}.{}` must be a list `[{}]`",
                                pb.owner_type,
                                pb.field_name,
                                pb.target_type,
                                pb.target_field,
                                pb.target_type
                            ),
                            Some(pb.span),
                        ));
                    }
                    BackLinkKind::ManyToMany {
                        join_table: link.join_table.clone(),
                        self_column: link.target_column.clone(),
                        target_column: link.source_column.clone(),
                    }
                }
                _ => {
                    return Err(SchemaError::new(
                        format!(
                            "`via` target `{}.{}` is not an owning entity link",
                            pb.target_type, pb.target_field
                        ),
                        Some(pb.span),
                    ));
                }
            };

            let owner = self.types.get_mut(&pb.owner_type).unwrap();
            owner.fields.push(EntityField::BackLink(BackLinkField {
                name: pb.field_name,
                target_type: pb.target_type,
                target_field: pb.target_field,
                is_list: pb.is_list,
                kind,
            }));
        }

        Ok(())
    }

    fn resolve_directives(&mut self) -> Result<(), SchemaError> {
        let directives = std::mem::take(&mut self.pending_directives);
        for d in directives {
            let entity = self.types.get_mut(&d.owner_type).unwrap();
            match d.attr.name.as_str() {
                "check" => {
                    if d.attr.args.len() != 1 || d.attr.args[0].direction.is_some() {
                        return Err(SchemaError::new(
                            format!(
                                "`@check` on type `{}` expects a single boolean expression",
                                entity.name
                            ),
                            Some(d.span),
                        ));
                    }
                    if d.attr.where_clause.is_some() {
                        return Err(SchemaError::new(
                            format!("`@check` on type `{}` cannot have a `where` clause", entity.name),
                            Some(d.span),
                        ));
                    }
                    let idx = entity.checks.len();
                    let name = format!("chk_{}_{}", entity.table_name, idx);
                    entity.checks.push(CheckConstraint {
                        name,
                        expr: d.attr.args[0].expr.clone(),
                    });
                }
                "index" | "unique" => {
                    let unique = d.attr.name == "unique";
                    if d.attr.args.is_empty() {
                        return Err(SchemaError::new(
                            format!(
                                "`@{}` on type `{}` requires at least one column",
                                d.attr.name, entity.name
                            ),
                            Some(d.span),
                        ));
                    }
                    let mut columns = Vec::new();
                    for arg in &d.attr.args {
                        let col_name = extract_column_ident(&arg.expr, entity, &d.span)?;
                        columns.push(IndexColumn {
                            column_name: col_name,
                            direction: arg.direction.unwrap_or(SortDir::Asc),
                        });
                    }
                    let prefix = if unique { "uq" } else { "idx" };
                    let cols_part = columns
                        .iter()
                        .map(|c| c.column_name.as_str())
                        .collect::<Vec<_>>()
                        .join("_");
                    let name = format!("{prefix}_{}_{cols_part}", entity.table_name);
                    entity.indexes.push(IndexDef {
                        name,
                        method: IndexMethod::BTree,
                        columns,
                        unique,
                        where_clause: d.attr.where_clause,
                    });
                }
                other => {
                    return Err(SchemaError::new(
                        format!("unsupported type directive `@{other}` on type `{}`", entity.name),
                        Some(d.span),
                    ));
                }
            }
        }
        Ok(())
    }
}

// ============================================================================
// Helper Functions
// ============================================================================

fn unwrap_optional(ty: &TypeRef) -> (&TypeRef, bool) {
    match ty {
        TypeRef::Optional(inner) => (inner.as_ref(), true),
        other => (other, false),
    }
}

fn referenced_struct(ty: &ValueType) -> Option<&str> {
    match ty {
        ValueType::Struct(name) => Some(name.as_str()),
        ValueType::List(inner) => referenced_struct(inner),
        _ => None,
    }
}

fn ensure_no_args(attr: &Attribute, span: &Span) -> Result<(), SchemaError> {
    if !attr.args.is_empty() {
        return Err(SchemaError::new(
            format!("`@{}` does not accept arguments", attr.name),
            Some(span.clone()),
        ));
    }
    Ok(())
}

fn parse_on_delete_attr(attr: &Attribute, span: &Span) -> Result<OnDelete, SchemaError> {
    if attr.args.len() != 1 || attr.args[0].direction.is_some() {
        return Err(SchemaError::new(
            "`@on_delete` expects one argument: `restrict`, `cascade`, or `set_null`",
            Some(span.clone()),
        ));
    }
    match &attr.args[0].expr.node {
        Expr::Ident(s) => match s.as_str() {
            "restrict" => Ok(OnDelete::Restrict),
            "cascade" => Ok(OnDelete::Cascade),
            "set_null" => Ok(OnDelete::SetNull),
            other => Err(SchemaError::new(
                format!("unknown `@on_delete` action `{other}` (expected restrict, cascade, or set_null)"),
                Some(attr.args[0].expr.span.clone()),
            )),
        },
        _ => Err(SchemaError::new(
            "`@on_delete` expects an identifier: `restrict`, `cascade`, or `set_null`",
            Some(attr.args[0].expr.span.clone()),
        )),
    }
}

fn parse_inline_index_attr(attr: &Attribute, span: &Span) -> Result<IndexMethod, SchemaError> {
    if attr.args.is_empty() {
        return Ok(IndexMethod::BTree);
    }
    if attr.args.len() != 1 || attr.args[0].direction.is_some() {
        return Err(SchemaError::new(
            "inline `@index` accepts at most one method argument: `btree`, `gin`, or `hash`",
            Some(span.clone()),
        ));
    }
    match &attr.args[0].expr.node {
        Expr::Ident(s) => IndexMethod::from_name(s).ok_or_else(|| {
            SchemaError::new(
                format!("unknown index method `{s}` (expected btree, gin, or hash)"),
                Some(attr.args[0].expr.span.clone()),
            )
        }),
        Expr::Literal(Literal::String(s)) => IndexMethod::from_name(s).ok_or_else(|| {
            SchemaError::new(
                format!("unknown index method `{s}` (expected btree, gin, or hash)"),
                Some(attr.args[0].expr.span.clone()),
            )
        }),
        _ => Err(SchemaError::new(
            "inline `@index` expects a method name like `btree`, `gin`, or `hash`",
            Some(attr.args[0].expr.span.clone()),
        )),
    }
}

fn extract_column_ident(
    expr: &Spanned<Expr>,
    entity: &EntityType,
    fallback_span: &Span,
) -> Result<String, SchemaError> {
    let field_name = match &expr.node {
        Expr::Ident(name) => name.as_str(),
        _ => {
            return Err(SchemaError::new(
                format!(
                    "expected field name in `@index`/`@unique` on type `{}`",
                    entity.name
                ),
                Some(expr.span.clone()),
            ));
        }
    };
    entity
        .resolve_column_name(field_name)
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            SchemaError::new(
                format!(
                    "field `{field_name}` on type `{}` is not a physical column or single link",
                    entity.name
                ),
                Some(if expr.span.is_empty() {
                    fallback_span.clone()
                } else {
                    expr.span.clone()
                }),
            )
        })
}

/// Converts `PascalCase` or `camelCase` identifiers to Postgres `snake_case`.
pub fn to_snake_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    let chars: Vec<char> = input.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                let prev = chars[i - 1];
                let next_is_lower = chars.get(i + 1).is_some_and(|c| c.is_lowercase());
                if prev.is_lowercase() || prev.is_ascii_digit() || (prev.is_uppercase() && next_is_lower)
                {
                    out.push('_');
                }
            }
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_full_modern_schema_catalog() {
        let sdl = r#"
            schema app

            mixin Timestamps {
                created_at: timestamptz = now()
                updated_at: timestamptz = now()
            }

            enum Role {
                User,
                Admin,
                Mod,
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

                tags: [str] @index(gin)
                best_friend: User? @on_delete(set_null)
                friends: [User]
                posts: [Post] via Post.author

                is_adult => self.age >= 18

                policy read(u, ctx) => u.id == ctx.user_id

                @check(self.age >= 0)
                @unique(email) where self.deleted_at == null
            }

            type Post with Timestamps {
                title: str
                published: bool = false
                views: int = 0
                author: User @on_delete(cascade)
                categories: [Category]
                keywords: [str] @index(gin)

                @index(author, views desc) where self.published
            }

            type Category {
                id: int @id @auto
                slug: str @unique
                posts: [Post] via Post.categories
            }
        "#;

        let catalog = Catalog::from_source(sdl).expect("schema resolution failed");
        assert_eq!(catalog.schema_name, "app");
        assert_eq!(catalog.type_order, vec!["User", "Post", "Category"]);
        assert_eq!(catalog.enums["Role"].variants, vec!["User", "Admin", "Mod"]);
        assert_eq!(catalog.structs["Address"].fields.len(), 2);

        // User: implicit UUID primary key + flattened Timestamps mixin + all fields
        let user = catalog.get_type("User").unwrap();
        assert_eq!(user.table_name, "user");
        assert_eq!(user.pk_field, "id");
        assert_eq!(user.pk_column().ty, ValueType::Scalar(ScalarType::Uuid));
        assert!(user.get_field("created_at").is_some());
        assert!(user.get_field("updated_at").is_some());

        // SingleLink & MultiLink classification
        let Some(EntityField::SingleLink(bf)) = user.get_field("best_friend") else {
            panic!("expected SingleLink best_friend");
        };
        assert_eq!(bf.column_name, "best_friend_id");
        assert!(bf.nullable);
        assert_eq!(bf.on_delete, OnDelete::SetNull);

        let Some(EntityField::MultiLink(friends)) = user.get_field("friends") else {
            panic!("expected MultiLink friends");
        };
        assert_eq!(friends.join_table, "user_friends");

        // 1:n BackLink `User.posts via Post.author`
        let Some(EntityField::BackLink(posts_bl)) = user.get_field("posts") else {
            panic!("expected BackLink posts");
        };
        assert_eq!(
            posts_bl.kind,
            BackLinkKind::OneToMany {
                fk_table: "post".into(),
                fk_column: "author_id".into(),
            }
        );

        // Post index resolved `author` -> `author_id`
        let post = catalog.get_type("Post").unwrap();
        assert_eq!(post.indexes.len(), 1);
        assert_eq!(post.indexes[0].columns[0].column_name, "author_id");
        assert_eq!(post.indexes[0].columns[1].column_name, "views");
        assert_eq!(post.indexes[0].columns[1].direction, SortDir::Desc);
        assert!(post.indexes[0].where_clause.is_some());

        // Category: custom `@id @auto` int PK + n:m reverse BackLink `via Post.categories`
        let category = catalog.get_type("Category").unwrap();
        assert_eq!(category.pk_column().ty, ValueType::Scalar(ScalarType::Int));
        assert!(category.pk_column().auto_increment);
        let Some(EntityField::BackLink(cat_posts)) = category.get_field("posts") else {
            panic!("expected BackLink Category.posts");
        };
        assert_eq!(
            cat_posts.kind,
            BackLinkKind::ManyToMany {
                join_table: "post_categories".into(),
                self_column: "target_id".into(),
                target_column: "source_id".into(),
            }
        );
    }

    #[test]
    fn rejects_invalid_schema_constructs() {
        // @on_delete(set_null) on required link
        let err = Catalog::from_source(
            r#"
            type User { name: str }
            type Post { author: User @on_delete(set_null) }
        "#,
        )
        .unwrap_err();
        assert!(err.message.contains("optional"));

        // Invalid `via` target field
        let err = Catalog::from_source(
            r#"
            type User { posts: [Post] via Post.missing }
            type Post { title: str }
        "#,
        )
        .unwrap_err();
        assert!(err.message.contains("does not exist"));

        // Struct containing entity link
        let err = Catalog::from_source(
            r#"
            type User { name: str }
            struct Bad { owner: User }
        "#,
        )
        .unwrap_err();
        assert!(err.message.contains("entity link"));

        // Cyclic structs
        let err = Catalog::from_source(
            r#"
            struct A { b: B }
            struct B { a: A }
        "#,
        )
        .unwrap_err();
        assert!(err.message.contains("cyclic"));

        // Unknown mixin
        let err = Catalog::from_source("type User with Nope { name: str }").unwrap_err();
        assert!(err.message.contains("unknown mixin"));
    }

    #[test]
    fn snake_case_conversion() {
        assert_eq!(to_snake_case("User"), "user");
        assert_eq!(to_snake_case("BlogPost"), "blog_post");
        assert_eq!(to_snake_case("HTTPRequest"), "http_request");
        assert_eq!(to_snake_case("user_id"), "user_id");
    }
}
