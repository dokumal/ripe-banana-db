use crate::edgeql::{
    AssignOp, Assignment, BinaryOp, DeleteQuery, Expr, InsertQuery, OrderBy, Query, SelectQuery,
    ShapeElement, SortDirection, UnaryOp, UpdateQuery,
};
use crate::lexer::Span;
use crate::sdl::{Cardinality, Link, ObjectType, Property, ScalarType, Schema, SdlError};
use std::collections::HashSet;
use std::fmt;

/// Typ eines Ausdrucks in der Intermediate Representation (IR).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrType {
    Scalar(ScalarType),
    Object(String),
    /// Platzhalter für leere Set-Literale (`{}`), deren Typ sich aus dem Kontext ergibt.
    Any,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrQuery {
    Select(IrSelect),
    Insert(IrInsert),
    Update(IrUpdate),
    Delete(IrDelete),
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrSelect {
    pub target: String,
    pub shape: Option<Vec<IrShapeElement>>,
    pub filter: Option<IrExpr>,
    pub order_by: Vec<IrOrderBy>,
    pub offset: Option<u64>,
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrShapeElement {
    Id,
    SingleProp {
        name: String,
        scalar_type: ScalarType,
    },
    MultiProp {
        name: String,
        scalar_type: ScalarType,
    },
    SingleLink {
        name: String,
        target: String,
        shape: Vec<IrShapeElement>,
        filter: Option<IrExpr>,
    },
    MultiLink {
        name: String,
        target: String,
        shape: Vec<IrShapeElement>,
        filter: Option<IrExpr>,
        order_by: Vec<IrOrderBy>,
        offset: Option<u64>,
        limit: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrOrderBy {
    pub expr: IrExpr,
    pub direction: SortDirection,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrInsert {
    pub target: String,
    pub single_props: Vec<IrPropAssign>,
    pub multi_props: Vec<IrPropAssign>,
    pub single_links: Vec<IrLinkAssign>,
    pub multi_links: Vec<IrLinkAssign>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrUpdate {
    pub target: String,
    pub filter: Option<IrExpr>,
    pub single_props: Vec<IrPropAssign>,
    pub multi_props: Vec<IrPropAssign>,
    pub single_links: Vec<IrLinkAssign>,
    pub multi_links: Vec<IrLinkAssign>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrDelete {
    pub target: String,
    pub filter: Option<IrExpr>,
    pub order_by: Vec<IrOrderBy>,
    pub offset: Option<u64>,
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrPropAssign {
    pub field: String,
    pub scalar_type: ScalarType,
    pub op: AssignOp,
    pub value: IrExpr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrLinkAssign {
    pub field: String,
    pub target: String,
    pub op: AssignOp,
    pub value: IrExpr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IrExpr {
    pub kind: IrExprKind,
    pub ty: IrType,
    pub cardinality: Cardinality,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrExprKind {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Path(IrPath),
    Set(Vec<IrExpr>),
    Subquery(Box<IrSelect>),
    Unary {
        op: UnaryOp,
        expr: Box<IrExpr>,
    },
    Binary {
        left: Box<IrExpr>,
        op: BinaryOp,
        right: Box<IrExpr>,
    },
}

/// Gegen das Schema aufgelöster Pfad (z. B. `.friends.best_friend.name`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrPath {
    pub root_type: String,
    pub steps: Vec<PathStep>,
    pub result_type: IrType,
    pub cardinality: Cardinality,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathStep {
    Id {
        owner: String,
    },
    SingleProp {
        owner: String,
        name: String,
        scalar_type: ScalarType,
    },
    MultiProp {
        owner: String,
        name: String,
        scalar_type: ScalarType,
    },
    SingleLink {
        owner: String,
        name: String,
        target: String,
    },
    MultiLink {
        owner: String,
        name: String,
        target: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum IrError {
    InvalidSchema(SdlError),
    UnknownType {
        name: String,
        span: Span,
    },
    UnknownField {
        type_name: String,
        field: String,
        span: Span,
    },
    TypeError {
        message: String,
        span: Span,
    },
    CardinalityError {
        message: String,
        span: Span,
    },
    MissingRequiredField {
        type_name: String,
        field: String,
        span: Span,
    },
}

impl From<SdlError> for IrError {
    fn from(err: SdlError) -> Self {
        Self::InvalidSchema(err)
    }
}

impl fmt::Display for IrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSchema(err) => write!(f, "{err}"),
            Self::UnknownType { name, span } => write!(
                f,
                "Unbekannter Typ '{name}' an {}..{}",
                span.start, span.end
            ),
            Self::UnknownField {
                type_name,
                field,
                span,
            } => write!(
                f,
                "Typ '{type_name}' hat kein Feld '{field}' (Position {}..{})",
                span.start, span.end
            ),
            Self::TypeError { message, span } => {
                write!(f, "Typfehler an {}..{}: {message}", span.start, span.end)
            }
            Self::CardinalityError { message, span } => write!(
                f,
                "Kardinalitätsfehler an {}..{}: {message}",
                span.start, span.end
            ),
            Self::MissingRequiredField {
                type_name,
                field,
                span,
            } => write!(
                f,
                "Pflichtfeld '{type_name}.{field}' fehlt im INSERT (Position {}..{})",
                span.start, span.end
            ),
        }
    }
}

impl std::error::Error for IrError {}

/// Übersetzt einen geparsten EdgeQL-AST gegen das `Schema` in die typisierte & aufgelöste IR.
pub fn lower_query(schema: &Schema, query: &Query) -> Result<IrQuery, IrError> {
    schema.validate()?;
    let lowerer = Lowerer { schema };

    match query {
        Query::Select(sel) => Ok(IrQuery::Select(lowerer.lower_select(sel)?)),
        Query::Insert(ins) => Ok(IrQuery::Insert(lowerer.lower_insert(ins)?)),
        Query::Update(upd) => Ok(IrQuery::Update(lowerer.lower_update(upd)?)),
        Query::Delete(del) => Ok(IrQuery::Delete(lowerer.lower_delete(del)?)),
    }
}

struct Lowerer<'a> {
    schema: &'a Schema,
}

impl<'a> Lowerer<'a> {
    fn resolve_type(&self, name: &str, span: &Span) -> Result<&'a ObjectType, IrError> {
        self.schema
            .get_type(name)
            .ok_or_else(|| IrError::UnknownType {
                name: name.to_string(),
                span: span.clone(),
            })
    }

    fn lower_select(&self, sel: &SelectQuery) -> Result<IrSelect, IrError> {
        let obj = self.resolve_type(&sel.target, &sel.span)?;

        let shape = match &sel.shape {
            Some(elems) => Some(self.lower_shape(obj, elems)?),
            None => None,
        };

        let filter = match &sel.filter {
            Some(expr) => Some(self.lower_filter_expr(obj, expr, &sel.span)?),
            None => None,
        };

        let order_by = self.lower_order_by(obj, &sel.order_by, &sel.span)?;

        Ok(IrSelect {
            target: obj.name.clone(),
            shape,
            filter,
            order_by,
            offset: sel.offset,
            limit: sel.limit,
        })
    }

    fn lower_shape(
        &self,
        obj: &'a ObjectType,
        elements: &[ShapeElement],
    ) -> Result<Vec<IrShapeElement>, IrError> {
        let mut out = Vec::with_capacity(elements.len());
        let mut seen = HashSet::new();

        for elem in elements {
            if !seen.insert(elem.name.as_str()) {
                return Err(IrError::TypeError {
                    message: format!("Feld '{}' kommt doppelt im Shape vor", elem.name),
                    span: elem.span.clone(),
                });
            }

            if elem.name == "id" {
                if elem.shape.is_some() {
                    return Err(IrError::TypeError {
                        message: "Skalar-Feld 'id' kann keinen verschachtelten Shape haben".into(),
                        span: elem.span.clone(),
                    });
                }
                out.push(IrShapeElement::Id);
                continue;
            }

            if let Some(prop) = find_prop(obj, &elem.name) {
                if elem.shape.is_some() {
                    return Err(IrError::TypeError {
                        message: format!(
                            "Property '{}.{}' ist ein Skalar und kann keinen verschachtelten Shape haben",
                            obj.name, prop.name
                        ),
                        span: elem.span.clone(),
                    });
                }
                match prop.cardinality {
                    Cardinality::Single => out.push(IrShapeElement::SingleProp {
                        name: prop.name.clone(),
                        scalar_type: prop.scalar_type,
                    }),
                    Cardinality::Multi => out.push(IrShapeElement::MultiProp {
                        name: prop.name.clone(),
                        scalar_type: prop.scalar_type,
                    }),
                }
                continue;
            }

            if let Some(link) = find_link(obj, &elem.name) {
                let target_obj = self.resolve_type(&link.target, &elem.span)?;
                let nested_shape = match &elem.shape {
                    Some(sub) => self.lower_shape(target_obj, sub)?,
                    // Link ohne `: { ... }` liefert standardmäßig `{ id }`
                    None => vec![IrShapeElement::Id],
                };
                let filter = match &elem.filter {
                    Some(expr) => Some(self.lower_filter_expr(target_obj, expr, &elem.span)?),
                    None => None,
                };

                match link.cardinality {
                    Cardinality::Single => {
                        if !elem.order_by.is_empty() || elem.offset.is_some() || elem.limit.is_some()
                        {
                            return Err(IrError::CardinalityError {
                                message: format!(
                                    "ORDER BY / OFFSET / LIMIT sind auf single link '{}.{}' nicht sinnvoll",
                                    obj.name, link.name
                                ),
                                span: elem.span.clone(),
                            });
                        }
                        out.push(IrShapeElement::SingleLink {
                            name: link.name.clone(),
                            target: target_obj.name.clone(),
                            shape: nested_shape,
                            filter,
                        });
                    }
                    Cardinality::Multi => {
                        let order_by =
                            self.lower_order_by(target_obj, &elem.order_by, &elem.span)?;
                        out.push(IrShapeElement::MultiLink {
                            name: link.name.clone(),
                            target: target_obj.name.clone(),
                            shape: nested_shape,
                            filter,
                            order_by,
                            offset: elem.offset,
                            limit: elem.limit,
                        });
                    }
                }
                continue;
            }

            return Err(IrError::UnknownField {
                type_name: obj.name.clone(),
                field: elem.name.clone(),
                span: elem.span.clone(),
            });
        }

        Ok(out)
    }

    fn lower_insert(&self, ins: &InsertQuery) -> Result<IrInsert, IrError> {
        let obj = self.resolve_type(&ins.target, &ins.span)?;
        let (single_props, multi_props, single_links, multi_links, assigned) =
            self.lower_assignments(obj, &ins.assignments, false)?;

        // Pflichtfelder prüfen (single properties ohne default & required single links)
        for prop in &obj.properties {
            if prop.required
                && prop.cardinality == Cardinality::Single
                && prop.default.is_none()
                && !assigned.contains(prop.name.as_str())
            {
                return Err(IrError::MissingRequiredField {
                    type_name: obj.name.clone(),
                    field: prop.name.clone(),
                    span: ins.span.clone(),
                });
            }
        }
        for link in &obj.links {
            if link.required
                && link.cardinality == Cardinality::Single
                && !assigned.contains(link.name.as_str())
            {
                return Err(IrError::MissingRequiredField {
                    type_name: obj.name.clone(),
                    field: link.name.clone(),
                    span: ins.span.clone(),
                });
            }
        }

        Ok(IrInsert {
            target: obj.name.clone(),
            single_props,
            multi_props,
            single_links,
            multi_links,
        })
    }

    fn lower_update(&self, upd: &UpdateQuery) -> Result<IrUpdate, IrError> {
        let obj = self.resolve_type(&upd.target, &upd.span)?;
        let filter = match &upd.filter {
            Some(expr) => Some(self.lower_filter_expr(obj, expr, &upd.span)?),
            None => None,
        };
        let (single_props, multi_props, single_links, multi_links, _) =
            self.lower_assignments(obj, &upd.assignments, true)?;

        Ok(IrUpdate {
            target: obj.name.clone(),
            filter,
            single_props,
            multi_props,
            single_links,
            multi_links,
        })
    }

    fn lower_delete(&self, del: &DeleteQuery) -> Result<IrDelete, IrError> {
        let obj = self.resolve_type(&del.target, &del.span)?;
        let filter = match &del.filter {
            Some(expr) => Some(self.lower_filter_expr(obj, expr, &del.span)?),
            None => None,
        };
        let order_by = self.lower_order_by(obj, &del.order_by, &del.span)?;

        Ok(IrDelete {
            target: obj.name.clone(),
            filter,
            order_by,
            offset: del.offset,
            limit: del.limit,
        })
    }

    #[allow(clippy::type_complexity)]
    fn lower_assignments<'b>(
        &self,
        obj: &'a ObjectType,
        assignments: &'b [Assignment],
        allow_multi_ops: bool,
    ) -> Result<
        (
            Vec<IrPropAssign>,
            Vec<IrPropAssign>,
            Vec<IrLinkAssign>,
            Vec<IrLinkAssign>,
            HashSet<&'b str>,
        ),
        IrError,
    > {
        let mut single_props = Vec::new();
        let mut multi_props = Vec::new();
        let mut single_links = Vec::new();
        let mut multi_links = Vec::new();
        let mut assigned = HashSet::new();

        for assign in assignments {
            if assign.field == "id" {
                return Err(IrError::TypeError {
                    message: "Feld 'id' wird automatisch verwaltet und kann nicht zugewiesen werden"
                        .into(),
                    span: assign.span.clone(),
                });
            }

            // Bei UPDATE dürfen z. B. `tags += 'a'` und `tags -= 'b'` zusammen vorkommen,
            // bei INSERT ist ein doppeltes Feld ein Fehler.
            if !allow_multi_ops && !assigned.insert(assign.field.as_str()) {
                return Err(IrError::TypeError {
                    message: format!("Feld '{}' wird im INSERT doppelt zugewiesen", assign.field),
                    span: assign.span.clone(),
                });
            } else {
                assigned.insert(assign.field.as_str());
            }

            let value = self.lower_expr(obj, &assign.value, &assign.span)?;

            if let Some(prop) = find_prop(obj, &assign.field) {
                match prop.cardinality {
                    Cardinality::Single => {
                        if assign.op != AssignOp::Set {
                            return Err(IrError::CardinalityError {
                                message: format!(
                                    "Operator {:?} ist nur auf multi-Feldern erlaubt, nicht auf single property '{}.{}'",
                                    assign.op, obj.name, prop.name
                                ),
                                span: assign.span.clone(),
                            });
                        }
                        if value.cardinality != Cardinality::Single && value.ty != IrType::Any {
                            return Err(IrError::CardinalityError {
                                message: format!(
                                    "Single property '{}.{}' kann kein Multi-Set zugewiesen bekommen",
                                    obj.name, prop.name
                                ),
                                span: assign.span.clone(),
                            });
                        }
                        if value.ty == IrType::Any && prop.required {
                            return Err(IrError::CardinalityError {
                                message: format!(
                                    "Pflichtfeld '{}.{}' kann nicht auf leeres Set '{{}}' gesetzt werden",
                                    obj.name, prop.name
                                ),
                                span: assign.span.clone(),
                            });
                        }
                        check_scalar_assignable(prop.scalar_type, &value.ty, &assign.span)?;
                        single_props.push(IrPropAssign {
                            field: prop.name.clone(),
                            scalar_type: prop.scalar_type,
                            op: assign.op,
                            value,
                        });
                    }
                    Cardinality::Multi => {
                        check_scalar_assignable(prop.scalar_type, &value.ty, &assign.span)?;
                        multi_props.push(IrPropAssign {
                            field: prop.name.clone(),
                            scalar_type: prop.scalar_type,
                            op: assign.op,
                            value,
                        });
                    }
                }
                continue;
            }

            if let Some(link) = find_link(obj, &assign.field) {
                match link.cardinality {
                    Cardinality::Single => {
                        if assign.op != AssignOp::Set {
                            return Err(IrError::CardinalityError {
                                message: format!(
                                    "Operator {:?} ist nur auf multi-Feldern erlaubt, nicht auf single link '{}.{}'",
                                    assign.op, obj.name, link.name
                                ),
                                span: assign.span.clone(),
                            });
                        }
                        if value.ty == IrType::Any && link.required {
                            return Err(IrError::CardinalityError {
                                message: format!(
                                    "Pflicht-Link '{}.{}' kann nicht auf leeres Set '{{}}' gesetzt werden",
                                    obj.name, link.name
                                ),
                                span: assign.span.clone(),
                            });
                        }
                        check_link_assignable(&link.target, &value.ty, &assign.span)?;
                        single_links.push(IrLinkAssign {
                            field: link.name.clone(),
                            target: link.target.clone(),
                            op: assign.op,
                            value,
                        });
                    }
                    Cardinality::Multi => {
                        check_link_assignable(&link.target, &value.ty, &assign.span)?;
                        multi_links.push(IrLinkAssign {
                            field: link.name.clone(),
                            target: link.target.clone(),
                            op: assign.op,
                            value,
                        });
                    }
                }
                continue;
            }

            return Err(IrError::UnknownField {
                type_name: obj.name.clone(),
                field: assign.field.clone(),
                span: assign.span.clone(),
            });
        }

        Ok((single_props, multi_props, single_links, multi_links, assigned))
    }

    fn lower_filter_expr(
        &self,
        obj: &'a ObjectType,
        expr: &Expr,
        span: &Span,
    ) -> Result<IrExpr, IrError> {
        let ir = self.lower_expr(obj, expr, span)?;
        if ir.ty != IrType::Scalar(ScalarType::Bool) {
            return Err(IrError::TypeError {
                message: format!("FILTER-Ausdruck muss bool ergeben, nicht {:?}", ir.ty),
                span: span.clone(),
            });
        }
        Ok(ir)
    }

    fn lower_order_by(
        &self,
        obj: &'a ObjectType,
        order_by: &[OrderBy],
        span: &Span,
    ) -> Result<Vec<IrOrderBy>, IrError> {
        let mut out = Vec::with_capacity(order_by.len());
        for ob in order_by {
            let expr = self.lower_expr(obj, &ob.expr, span)?;
            if expr.cardinality != Cardinality::Single {
                return Err(IrError::CardinalityError {
                    message: "ORDER BY-Ausdruck muss Kardinalität 'single' haben".into(),
                    span: span.clone(),
                });
            }
            if !matches!(expr.ty, IrType::Scalar(_)) {
                return Err(IrError::TypeError {
                    message: format!("ORDER BY benötigt einen Skalar-Typ, nicht {:?}", expr.ty),
                    span: span.clone(),
                });
            }
            out.push(IrOrderBy {
                expr,
                direction: ob.direction,
            });
        }
        Ok(out)
    }

    fn lower_expr(&self, obj: &'a ObjectType, expr: &Expr, span: &Span) -> Result<IrExpr, IrError> {
        match expr {
            Expr::Str(s) => Ok(IrExpr {
                kind: IrExprKind::Str(s.clone()),
                ty: IrType::Scalar(ScalarType::Str),
                cardinality: Cardinality::Single,
            }),
            Expr::Int(n) => Ok(IrExpr {
                kind: IrExprKind::Int(*n),
                ty: IrType::Scalar(ScalarType::Int64),
                cardinality: Cardinality::Single,
            }),
            Expr::Float(f) => Ok(IrExpr {
                kind: IrExprKind::Float(*f),
                ty: IrType::Scalar(ScalarType::Float64),
                cardinality: Cardinality::Single,
            }),
            Expr::Bool(b) => Ok(IrExpr {
                kind: IrExprKind::Bool(*b),
                ty: IrType::Scalar(ScalarType::Bool),
                cardinality: Cardinality::Single,
            }),
            Expr::Path(segments) => {
                let path = self.lower_path(obj, segments, span)?;
                let ty = path.result_type.clone();
                let cardinality = path.cardinality;
                Ok(IrExpr {
                    kind: IrExprKind::Path(path),
                    ty,
                    cardinality,
                })
            }
            Expr::Set(items) => {
                if items.is_empty() {
                    return Ok(IrExpr {
                        kind: IrExprKind::Set(Vec::new()),
                        ty: IrType::Any,
                        cardinality: Cardinality::Multi,
                    });
                }
                let mut lowered = Vec::with_capacity(items.len());
                let mut elem_ty = IrType::Any;
                for item in items {
                    let ir = self.lower_expr(obj, item, span)?;
                    if elem_ty == IrType::Any {
                        elem_ty = ir.ty.clone();
                    } else if let Some(unified) = unify_types(&elem_ty, &ir.ty) {
                        elem_ty = unified;
                    } else {
                        return Err(IrError::TypeError {
                            message: format!(
                                "Inkompatible Typen im Set-Literal: {:?} und {:?}",
                                elem_ty, ir.ty
                            ),
                            span: span.clone(),
                        });
                    }
                    lowered.push(ir);
                }
                Ok(IrExpr {
                    kind: IrExprKind::Set(lowered),
                    ty: elem_ty,
                    cardinality: Cardinality::Multi,
                })
            }
            Expr::Subquery(sub) => {
                let ir_sub = self.lower_select(sub)?;
                let ty = IrType::Object(ir_sub.target.clone());
                Ok(IrExpr {
                    kind: IrExprKind::Subquery(Box::new(ir_sub)),
                    ty,
                    cardinality: Cardinality::Multi,
                })
            }
            Expr::Unary { op, expr } => {
                let inner = self.lower_expr(obj, expr, span)?;
                match op {
                    UnaryOp::Not => {
                        if inner.ty != IrType::Scalar(ScalarType::Bool) {
                            return Err(IrError::TypeError {
                                message: format!(
                                    "NOT erwartet bool, gefunden {:?}",
                                    inner.ty
                                ),
                                span: span.clone(),
                            });
                        }
                        Ok(IrExpr {
                            kind: IrExprKind::Unary {
                                op: *op,
                                expr: Box::new(inner),
                            },
                            ty: IrType::Scalar(ScalarType::Bool),
                            cardinality: Cardinality::Single,
                        })
                    }
                    UnaryOp::Neg => {
                        if !matches!(
                            inner.ty,
                            IrType::Scalar(ScalarType::Int64 | ScalarType::Float64)
                        ) {
                            return Err(IrError::TypeError {
                                message: format!(
                                    "Unäres '-' erwartet Zahl, gefunden {:?}",
                                    inner.ty
                                ),
                                span: span.clone(),
                            });
                        }
                        let ty = inner.ty.clone();
                        Ok(IrExpr {
                            kind: IrExprKind::Unary {
                                op: *op,
                                expr: Box::new(inner),
                            },
                            ty,
                            cardinality: Cardinality::Single,
                        })
                    }
                    UnaryOp::Exists => Ok(IrExpr {
                        kind: IrExprKind::Unary {
                            op: *op,
                            expr: Box::new(inner),
                        },
                        ty: IrType::Scalar(ScalarType::Bool),
                        cardinality: Cardinality::Single,
                    }),
                }
            }
            Expr::Binary { left, op, right } => {
                let l = self.lower_expr(obj, left, span)?;
                let r = self.lower_expr(obj, right, span)?;
                let result_ty = check_binary_op(*op, &l, &r, span)?;
                Ok(IrExpr {
                    kind: IrExprKind::Binary {
                        left: Box::new(l),
                        op: *op,
                        right: Box::new(r),
                    },
                    ty: result_ty,
                    cardinality: Cardinality::Single,
                })
            }
        }
    }

    fn lower_path(
        &self,
        root: &'a ObjectType,
        segments: &[String],
        span: &Span,
    ) -> Result<IrPath, IrError> {
        let mut current_obj: Option<&'a ObjectType> = Some(root);
        let mut steps = Vec::with_capacity(segments.len());
        let mut cardinality = Cardinality::Single;
        let mut result_type = IrType::Object(root.name.clone());

        for seg in segments {
            let Some(obj) = current_obj else {
                return Err(IrError::TypeError {
                    message: format!(
                        "Kann nicht weiter über '.{seg}' navigieren, da vorheriger Pfad ein Skalar ist"
                    ),
                    span: span.clone(),
                });
            };

            if seg == "id" {
                steps.push(PathStep::Id {
                    owner: obj.name.clone(),
                });
                result_type = IrType::Scalar(ScalarType::Uuid);
                current_obj = None;
                continue;
            }

            if let Some(prop) = find_prop(obj, seg) {
                match prop.cardinality {
                    Cardinality::Single => steps.push(PathStep::SingleProp {
                        owner: obj.name.clone(),
                        name: prop.name.clone(),
                        scalar_type: prop.scalar_type,
                    }),
                    Cardinality::Multi => {
                        cardinality = Cardinality::Multi;
                        steps.push(PathStep::MultiProp {
                            owner: obj.name.clone(),
                            name: prop.name.clone(),
                            scalar_type: prop.scalar_type,
                        });
                    }
                }
                result_type = IrType::Scalar(prop.scalar_type);
                current_obj = None;
                continue;
            }

            if let Some(link) = find_link(obj, seg) {
                let target_obj = self.resolve_type(&link.target, span)?;
                match link.cardinality {
                    Cardinality::Single => steps.push(PathStep::SingleLink {
                        owner: obj.name.clone(),
                        name: link.name.clone(),
                        target: target_obj.name.clone(),
                    }),
                    Cardinality::Multi => {
                        cardinality = Cardinality::Multi;
                        steps.push(PathStep::MultiLink {
                            owner: obj.name.clone(),
                            name: link.name.clone(),
                            target: target_obj.name.clone(),
                        });
                    }
                }
                result_type = IrType::Object(target_obj.name.clone());
                current_obj = Some(target_obj);
                continue;
            }

            return Err(IrError::UnknownField {
                type_name: obj.name.clone(),
                field: seg.clone(),
                span: span.clone(),
            });
        }

        Ok(IrPath {
            root_type: root.name.clone(),
            steps,
            result_type,
            cardinality,
        })
    }
}

fn find_prop<'a>(obj: &'a ObjectType, name: &str) -> Option<&'a Property> {
    obj.properties.iter().find(|p| p.name == name)
}

fn find_link<'a>(obj: &'a ObjectType, name: &str) -> Option<&'a Link> {
    obj.links.iter().find(|l| l.name == name)
}

fn unify_types(a: &IrType, b: &IrType) -> Option<IrType> {
    if a == b {
        return Some(a.clone());
    }
    match (a, b) {
        (IrType::Any, other) | (other, IrType::Any) => Some(other.clone()),
        (IrType::Scalar(ScalarType::Int64), IrType::Scalar(ScalarType::Float64))
        | (IrType::Scalar(ScalarType::Float64), IrType::Scalar(ScalarType::Int64)) => {
            Some(IrType::Scalar(ScalarType::Float64))
        }
        (IrType::Scalar(ScalarType::Uuid), IrType::Scalar(ScalarType::Str))
        | (IrType::Scalar(ScalarType::Str), IrType::Scalar(ScalarType::Uuid)) => {
            Some(IrType::Scalar(ScalarType::Uuid))
        }
        _ => None,
    }
}

fn check_scalar_assignable(
    expected: ScalarType,
    actual: &IrType,
    span: &Span,
) -> Result<(), IrError> {
    match (expected, actual) {
        (_, IrType::Any) => Ok(()),
        (e, IrType::Scalar(a)) if e == *a => Ok(()),
        (ScalarType::Float64, IrType::Scalar(ScalarType::Int64)) => Ok(()),
        (ScalarType::Uuid, IrType::Scalar(ScalarType::Str)) => Ok(()),
        _ => Err(IrError::TypeError {
            message: format!("Erwartet Skalar-Typ {expected:?}, gefunden {actual:?}"),
            span: span.clone(),
        }),
    }
}

fn check_link_assignable(
    expected_target: &str,
    actual: &IrType,
    span: &Span,
) -> Result<(), IrError> {
    match actual {
        IrType::Any => Ok(()),
        IrType::Object(t) if t == expected_target => Ok(()),
        _ => Err(IrError::TypeError {
            message: format!("Link erwartet Zieltyp '{expected_target}', gefunden {actual:?}"),
            span: span.clone(),
        }),
    }
}

fn check_binary_op(
    op: BinaryOp,
    left: &IrExpr,
    right: &IrExpr,
    span: &Span,
) -> Result<IrType, IrError> {
    match op {
        BinaryOp::And | BinaryOp::Or => {
            if left.ty != IrType::Scalar(ScalarType::Bool)
                || right.ty != IrType::Scalar(ScalarType::Bool)
            {
                return Err(IrError::TypeError {
                    message: format!(
                        "{op:?} erwartet bool auf beiden Seiten, gefunden {:?} und {:?}",
                        left.ty, right.ty
                    ),
                    span: span.clone(),
                });
            }
            Ok(IrType::Scalar(ScalarType::Bool))
        }
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div => {
            if left.cardinality != Cardinality::Single || right.cardinality != Cardinality::Single {
                return Err(IrError::CardinalityError {
                    message: format!("Arithmetik-Operator {op:?} benötigt single-Werte"),
                    span: span.clone(),
                });
            }
            match (&left.ty, &right.ty) {
                (IrType::Scalar(ScalarType::Int64), IrType::Scalar(ScalarType::Int64)) => {
                    Ok(IrType::Scalar(ScalarType::Int64))
                }
                (
                    IrType::Scalar(ScalarType::Int64 | ScalarType::Float64),
                    IrType::Scalar(ScalarType::Int64 | ScalarType::Float64),
                ) => Ok(IrType::Scalar(ScalarType::Float64)),
                _ => Err(IrError::TypeError {
                    message: format!(
                        "Arithmetik-Operator {op:?} erwartet Zahlen, gefunden {:?} und {:?}",
                        left.ty, right.ty
                    ),
                    span: span.clone(),
                }),
            }
        }
        BinaryOp::Eq
        | BinaryOp::NotEq
        | BinaryOp::Lt
        | BinaryOp::LtEq
        | BinaryOp::Gt
        | BinaryOp::GtEq
        | BinaryOp::In
        | BinaryOp::NotIn => {
            if unify_types(&left.ty, &right.ty).is_none() {
                return Err(IrError::TypeError {
                    message: format!(
                        "Kann {:?} und {:?} nicht mit {op:?} vergleichen",
                        left.ty, right.ty
                    ),
                    span: span.clone(),
                });
            }
            Ok(IrType::Scalar(ScalarType::Bool))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edgeql::parse_query;
    use crate::sdl::parse_sdl;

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

                type Post {
                    required title: str;
                    required author: User;
                }
            }
            "#,
        )
        .unwrap()
    }

    #[test]
    fn lower_select_resolves_nested_shapes_and_multi_paths() {
        let schema = test_schema();
        let query = parse_query(
            r#"
            SELECT User {
                id,
                name,
                tags,
                friends: { name } FILTER .age >= 18 LIMIT 5
            }
            FILTER .friends.best_friend.name = 'Bob' AND 'rust' IN .tags
            ORDER BY .name ASC;
            "#,
        )
        .unwrap();

        let IrQuery::Select(sel) = lower_query(&schema, &query).unwrap() else {
            panic!("Erwartete IrSelect");
        };

        assert_eq!(sel.target, "User");
        let shape = sel.shape.unwrap();
        assert_eq!(shape[0], IrShapeElement::Id);
        assert!(matches!(shape[1], IrShapeElement::SingleProp { .. }));
        assert!(matches!(shape[2], IrShapeElement::MultiProp { .. }));
        assert!(matches!(
            &shape[3],
            IrShapeElement::MultiLink {
                name,
                target,
                limit: Some(5),
                ..
            } if name == "friends" && target == "User"
        ));

        // Prüfe aufgelösten Multi-Pfad `.friends.best_friend.name`
        let filter = sel.filter.unwrap();
        let IrExprKind::Binary { left, .. } = filter.kind else {
            panic!("Erwartete Binary AND");
        };
        let IrExprKind::Binary { left: path_expr, .. } = left.kind else {
            panic!("Erwartete Binary Eq");
        };
        assert_eq!(path_expr.cardinality, Cardinality::Multi);
        assert_eq!(path_expr.ty, IrType::Scalar(ScalarType::Str));
        let IrExprKind::Path(path) = path_expr.kind else {
            panic!("Erwartete IrPath");
        };
        assert_eq!(
            path.steps,
            vec![
                PathStep::MultiLink {
                    owner: "User".into(),
                    name: "friends".into(),
                    target: "User".into(),
                },
                PathStep::SingleLink {
                    owner: "User".into(),
                    name: "best_friend".into(),
                    target: "User".into(),
                },
                PathStep::SingleProp {
                    owner: "User".into(),
                    name: "name".into(),
                    scalar_type: ScalarType::Str,
                },
            ]
        );
    }

    #[test]
    fn lower_insert_checks_required_fields_and_link_types() {
        let schema = test_schema();

        // Gültiges INSERT mit multi property & multi link
        let ok_q = parse_query(
            r#"
            INSERT User {
                name := 'Alice',
                tags := {'rust', 'postgres'},
                friends := (SELECT User FILTER .name = 'Bob')
            };
            "#,
        )
        .unwrap();
        let IrQuery::Insert(ins) = lower_query(&schema, &ok_q).unwrap() else {
            panic!("Erwartete IrInsert");
        };
        assert_eq!(ins.single_props.len(), 1);
        assert_eq!(ins.multi_props.len(), 1);
        assert_eq!(ins.multi_links.len(), 1);

        // Fehlendes Pflichtfeld `name`
        let missing_q = parse_query("INSERT User { tags := {'rust'} };").unwrap();
        let err = lower_query(&schema, &missing_q).unwrap_err();
        assert!(matches!(
            err,
            IrError::MissingRequiredField { field, .. } if field == "name"
        ));

        // Falscher Link-Zieltyp (`Post` statt `User`)
        let wrong_link = parse_query(
            "INSERT User { name := 'Alice', best_friend := (SELECT Post) };",
        )
        .unwrap();
        let err = lower_query(&schema, &wrong_link).unwrap_err();
        assert!(matches!(err, IrError::TypeError { .. }));
    }

    #[test]
    fn reject_plus_assign_on_single_property() {
        let schema = test_schema();
        let q = parse_query("UPDATE User FILTER .name = 'Alice' SET { name += '!' };").unwrap();
        let err = lower_query(&schema, &q).unwrap_err();
        assert!(matches!(err, IrError::CardinalityError { .. }));
    }

    #[test]
    fn reject_type_mismatch_in_filter() {
        let schema = test_schema();
        let q = parse_query("SELECT User FILTER .age = 'achtzehn';").unwrap();
        let err = lower_query(&schema, &q).unwrap_err();
        assert!(matches!(err, IrError::TypeError { .. }));
    }

    #[test]
    fn reject_traversing_through_scalar() {
        let schema = test_schema();
        let q = parse_query("SELECT User FILTER .name.sub = 'x';").unwrap();
        let err = lower_query(&schema, &q).unwrap_err();
        assert!(matches!(err, IrError::TypeError { .. }));
    }
}
