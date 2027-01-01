use super::{
    PostgresStorage, db_error,
    timeline::{RECORDS, decode, decode_id, encode_id, integer, numeric_literal, records},
};
use crate::storage::query::request_content_field;
use dim_agent_runtime::{
    AgentError, QueryComparison, QueryCursor, QueryFilter, QueryOperand, QueryOrderKey,
    QueryOutput, QueryPage, QueryPick, QueryResult, QueryRow, QuerySelect, QuerySpec, QueryValue,
    Result, TimelineQueryDirection, TimelineReadScope, evaluate_timeline_query_with_filter,
    text_candidate_terms,
};
use dim_agent_types::TimelinePosition;
use serde_json::Value;
use tokio_postgres::types::ToSql;

struct Predicate {
    sql: String,
    exact: bool,
}
impl Predicate {
    fn all(exact: bool) -> Self {
        Self {
            sql: "TRUE".into(),
            exact,
        }
    }
    fn exact(sql: String) -> Self {
        Self { sql, exact: true }
    }
}

fn sql_cmp(op: QueryComparison) -> &'static str {
    match op {
        QueryComparison::Eq => "=",
        QueryComparison::Ne => "<>",
        QueryComparison::Lt => "<",
        QueryComparison::Le => "<=",
        QueryComparison::Gt => ">",
        QueryComparison::Ge => ">=",
    }
}

fn flip_cmp(op: QueryComparison) -> QueryComparison {
    match op {
        QueryComparison::Eq => QueryComparison::Eq,
        QueryComparison::Ne => QueryComparison::Ne,
        QueryComparison::Lt => QueryComparison::Gt,
        QueryComparison::Le => QueryComparison::Ge,
        QueryComparison::Gt => QueryComparison::Lt,
        QueryComparison::Ge => QueryComparison::Le,
    }
}

fn bytea_column(path: &str) -> Option<&'static str> {
    Some(match path {
        "parent_call_id" => "parent_call_id",
        "data.request_id" => "request_id",
        "data.turn_id" => "turn_id",
        "data.call_id" => "call_id",
        "data.call.id" => "nested_call_id",
        "data.input_id" => "input_id",
        "data.submission_id" => "submission_id",
        "data.task_id" => "task_id",
        "data.op_event_id" => "op_event_id",
        "data.call_event_id" => "call_event_id",
        "data.approval_id" => "approval_id",
        "data.request_event_id" => "request_event_id",
        "data.source.call_id" => "source_call_id",
        "data.source.operation_id" => "source_operation_id",
        "data.source.request_id" => "source_request_id",
        "data.epoch" => "epoch",
        _ => return None,
    })
}

fn is_reserved_kind(value: &Value) -> bool {
    value
        .as_str()
        .and_then(|kind| kind.split_once('/'))
        .is_some_and(|(domain, _)| dim_agent_types::RESERVED_DOMAINS.contains(&domain))
}

fn filter_implies_core_kind(filter: &QueryFilter) -> bool {
    match filter {
        QueryFilter::Compare {
            left: QueryOperand::Field { path },
            comparison: QueryComparison::Eq,
            right: QueryOperand::Value { value },
        }
        | QueryFilter::Compare {
            left: QueryOperand::Value { value },
            comparison: QueryComparison::Eq,
            right: QueryOperand::Field { path },
        } if path == "kind" => is_reserved_kind(value),
        QueryFilter::In {
            value: QueryOperand::Field { path },
            values,
        } if path == "kind" => !values.is_empty() && values.iter().all(is_reserved_kind),
        QueryFilter::And { conditions } => conditions.iter().any(filter_implies_core_kind),
        QueryFilter::Or { conditions } => {
            !conditions.is_empty() && conditions.iter().all(filter_implies_core_kind)
        }
        _ => false,
    }
}

fn flatten_and<'a>(filter: &'a QueryFilter, out: &mut Vec<&'a QueryFilter>) {
    match filter {
        QueryFilter::And { conditions } => {
            for condition in conditions {
                flatten_and(condition, out);
            }
        }
        other => out.push(other),
    }
}

#[derive(Clone, Copy)]
enum FilterScope<'a> {
    TopLevel,
    Candidate,
    Inner { outer: &'a str, outer_core: bool },
}

struct Bindings<'a> {
    params: Vec<Box<dyn ToSql + Sync + Send>>,
    exists_scope: Option<&'a TimelineReadScope>,
}

impl<'a> Bindings<'a> {
    fn new(exists_scope: Option<&'a TimelineReadScope>) -> Self {
        Self {
            params: Vec::new(),
            exists_scope,
        }
    }

    fn add<T: ToSql + Sync + Send + 'static>(&mut self, value: T) -> String {
        self.params.push(Box::new(value));
        format!("${}", self.params.len() + 4)
    }

    fn comparison(
        &mut self,
        alias: &str,
        path: &str,
        op: QueryComparison,
        value: &Value,
    ) -> Predicate {
        let cmp = sql_cmp(op);
        let (col, param) = match (path, value) {
            ("id", Value::String(id))
                if matches!(op, QueryComparison::Eq | QueryComparison::Ne) =>
            {
                let (uuid, id) = encode_id(id);
                let id = self.add(id);
                let uuid = self.add(uuid);
                return Predicate::exact(format!(
                    "({alias}.event_id,{alias}.uuid_id) {cmp} ({id},{uuid})"
                ));
            }
            ("kind" | "position.branch_id", Value::String(s)) if !s.contains('\0') => (
                if path == "kind" {
                    format!("{alias}.kind COLLATE \"C\"")
                } else {
                    format!("{alias}.branch_id COLLATE \"C\"")
                },
                self.add(s.clone()),
            ),
            ("position.sequence" | "create_at", Value::Number(n)) if n.as_i64().is_some() => (
                if path == "position.sequence" {
                    format!("{alias}.sequence")
                } else {
                    format!("{alias}.created_at")
                },
                self.add(n.as_i64().unwrap()),
            ),
            ("context.state" | "context.render", Value::Bool(b)) => (
                if path == "context.state" {
                    format!("{alias}.context_state")
                } else {
                    format!("{alias}.context_render")
                },
                self.add(*b),
            ),
            ("data.current.at.branch" | "data.current.at.sequence", Value::Number(n)) => (
                if path == "data.current.at.branch" {
                    format!("{alias}.source_branch")
                } else {
                    format!("{alias}.source_sequence")
                },
                format!("{}::text::numeric", self.add(numeric_literal(n))),
            ),
            (path, Value::String(s)) => {
                let Some(column) = bytea_column(path) else {
                    return Predicate::all(false);
                };
                (format!("{alias}.{column}"), self.add(s.as_bytes().to_vec()))
            }
            _ => return Predicate::all(false),
        };
        Predicate::exact(format!("{col} {cmp} {param}"))
    }

    fn present(alias: &str, path: &str) -> Predicate {
        match path {
            "data" => Predicate::exact("TRUE".into()),
            "parent_call_id" => Predicate::exact(format!("{alias}.parent_call_id IS NOT NULL")),
            _ => Predicate::all(false),
        }
    }

    fn correlated_comparison(
        (alias, inner_path, inner_core): (&str, &str, bool),
        op: QueryComparison,
        (outer, outer_path, outer_core): (&str, &str, bool),
    ) -> Predicate {
        let cmp = sql_cmp(op);
        let eq_or_ne = matches!(op, QueryComparison::Eq | QueryComparison::Ne);
        let id_text = |a: &str| {
            format!(
                "(CASE WHEN {a}.uuid_id THEN convert_to((encode({a}.event_id,'hex')::uuid)::text,'UTF8') ELSE {a}.event_id END)"
            )
        };
        match (inner_path, outer_path) {
            ("id", "id") if eq_or_ne => Predicate::exact(format!(
                "({alias}.event_id,{alias}.uuid_id) {cmp} ({outer}.event_id,{outer}.uuid_id)"
            )),
            (inner, "id") if eq_or_ne => {
                let Some(col) = bytea_column(inner) else {
                    return Predicate::all(false);
                };
                Predicate::exact(format!("{alias}.{col} {cmp} {}", id_text(outer)))
            }
            ("id", outer_p) if eq_or_ne => {
                let Some(col) = bytea_column(outer_p) else {
                    return Predicate::all(false);
                };
                Predicate::exact(format!("{} {cmp} {outer}.{col}", id_text(alias)))
            }
            ("kind" | "position.branch_id", "kind" | "position.branch_id") => {
                let ic = if inner_path == "kind" {
                    "kind"
                } else {
                    "branch_id"
                };
                let oc = if outer_path == "kind" {
                    "kind"
                } else {
                    "branch_id"
                };
                Predicate::exact(format!(
                    "{alias}.{ic} COLLATE \"C\" {cmp} {outer}.{oc} COLLATE \"C\""
                ))
            }
            (
                "position.sequence"
                | "create_at"
                | "data.current.at.branch"
                | "data.current.at.sequence",
                "position.sequence" | "create_at",
            ) => {
                let ic = match inner_path {
                    "position.sequence" => "sequence",
                    "create_at" => "created_at",
                    "data.current.at.branch" => "source_branch",
                    _ => "source_sequence",
                };
                let oc = if outer_path == "position.sequence" {
                    "sequence"
                } else {
                    "created_at"
                };
                Predicate::exact(format!("{alias}.{ic} {cmp} {outer}.{oc}"))
            }
            ("context.state" | "context.render", "context.state" | "context.render")
                if eq_or_ne =>
            {
                let ic = if inner_path == "context.state" {
                    "context_state"
                } else {
                    "context_render"
                };
                let oc = if outer_path == "context.state" {
                    "context_state"
                } else {
                    "context_render"
                };
                Predicate::exact(format!("{alias}.{ic} {cmp} {outer}.{oc}"))
            }
            (inner, outer_p)
                if eq_or_ne
                    && (inner == "parent_call_id"
                        || outer_p == "parent_call_id"
                        || inner_core
                        || outer_core) =>
            {
                let (Some(ic), Some(oc)) = (bytea_column(inner), bytea_column(outer_p)) else {
                    return Predicate::all(false);
                };
                Predicate::exact(format!("{alias}.{ic} {cmp} {outer}.{oc}"))
            }
            _ => Predicate::all(false),
        }
    }

    fn filter(
        &mut self,
        alias: &str,
        payload_alias: Option<&str>,
        scope: FilterScope<'_>,
        inner_core: bool,
        f: &QueryFilter,
    ) -> Predicate {
        match f {
            QueryFilter::Present {
                value: QueryOperand::Field { path },
            } => Self::present(alias, path),
            QueryFilter::Compare {
                left: QueryOperand::Field { path },
                comparison,
                right: QueryOperand::Value { value },
            } => self.comparison(alias, path, *comparison, value),
            QueryFilter::Compare {
                left: QueryOperand::Value { value },
                comparison,
                right: QueryOperand::Field { path },
            } => self.comparison(alias, path, flip_cmp(*comparison), value),
            QueryFilter::Compare {
                left: QueryOperand::Field { path },
                comparison,
                right: QueryOperand::Outer { path: other } | QueryOperand::Root { path: other },
            } if let FilterScope::Inner { outer, outer_core } = scope => {
                Self::correlated_comparison(
                    (alias, path, inner_core),
                    *comparison,
                    (outer, other, outer_core),
                )
            }
            QueryFilter::Compare {
                left: QueryOperand::Outer { path: other } | QueryOperand::Root { path: other },
                comparison,
                right: QueryOperand::Field { path },
            } if let FilterScope::Inner { outer, outer_core } = scope => {
                Self::correlated_comparison(
                    (alias, path, inner_core),
                    flip_cmp(*comparison),
                    (outer, other, outer_core),
                )
            }
            QueryFilter::In {
                value: QueryOperand::Field { path },
                values,
            } => {
                let terms: Vec<_> = values
                    .iter()
                    .map(|v| self.comparison(alias, path, QueryComparison::Eq, v))
                    .collect();
                combine(terms, false)
            }
            QueryFilter::And { conditions } => {
                let inner_core = inner_core || conditions.iter().any(filter_implies_core_kind);
                let terms = conditions
                    .iter()
                    .map(|f| self.filter(alias, payload_alias, scope, inner_core, f))
                    .collect();
                combine(terms, true)
            }
            QueryFilter::Or { conditions } => {
                let terms = conditions
                    .iter()
                    .map(|f| self.filter(alias, payload_alias, scope, inner_core, f))
                    .collect();
                combine(terms, false)
            }
            QueryFilter::Not { condition } => {
                let before = self.params.len();
                let inner = self.filter(alias, payload_alias, scope, inner_core, condition);
                if inner.exact {
                    Predicate::exact(format!("({}) IS NOT TRUE", inner.sql))
                } else {
                    self.params.truncate(before);
                    Predicate::all(false)
                }
            }
            QueryFilter::TextCandidate {
                field,
                partition_by,
                terms,
            } if field == "data" && partition_by.is_empty() => {
                let terms = text_candidate_terms(terms);
                if terms.is_empty() {
                    Predicate::exact("TRUE".into())
                } else if let Some(payload) = payload_alias {
                    let checks: Vec<String> = terms
                        .into_iter()
                        .map(|term| {
                            let needle = self.add(term);
                            format!(
                                "strpos(translate(convert_from({payload}.body,'UTF8'),'ABCDEFGHIJKLMNOPQRSTUVWXYZ\u{212A}\u{0130}','abcdefghijklmnopqrstuvwxyzki'),{needle}) > 0"
                            )
                        })
                        .collect();
                    Predicate {
                        sql: format!(
                            "({alias}.request_refs IS NOT NULL OR ({}))",
                            checks.join(" AND ")
                        ),
                        exact: false,
                    }
                } else {
                    Predicate::all(false)
                }
            }
            QueryFilter::Exists { condition } if matches!(scope, FilterScope::TopLevel) => {
                let Some(read_scope) = self.exists_scope else {
                    return Predicate::all(false);
                };
                let before = self.params.len();
                let mut ranges = Vec::new();
                for segment in &read_scope.segments {
                    let high = segment.stored_through.min(segment.through);
                    let low = segment.from;
                    if high > 0 && high >= low {
                        let Ok(low) = integer(low) else {
                            self.params.truncate(before);
                            return Predicate::all(false);
                        };
                        let Ok(high) = integer(high) else {
                            self.params.truncate(before);
                            return Predicate::all(false);
                        };
                        let branch = self.add(segment.branch_id.clone());
                        let low = self.add(low);
                        let high = self.add(high);
                        ranges.push(format!(
                            "(i.branch_id={branch} AND i.sequence BETWEEN {low} AND {high})"
                        ));
                    }
                }
                if ranges.is_empty() {
                    self.params.truncate(before);
                    return Predicate::exact("FALSE".into());
                }
                let sub_core = filter_implies_core_kind(condition);
                let sub_payload = payload_alias.map(|_| "ip");
                let inner = self.filter(
                    "i",
                    sub_payload,
                    FilterScope::Inner {
                        outer: alias,
                        outer_core: inner_core,
                    },
                    sub_core,
                    condition,
                );
                if inner.sql == "TRUE" && !inner.exact {
                    self.params.truncate(before);
                    Predicate::all(false)
                } else {
                    debug_assert!(!inner.exact || !inner.sql.contains("ip.body"));
                    let join = if inner.sql.contains("ip.body") {
                        " JOIN timeline_payloads ip USING(session_id,branch_id,sequence)"
                    } else {
                        ""
                    };
                    Predicate {
                        sql: format!(
                            "EXISTS (SELECT 1 FROM timeline_events i{join} WHERE i.session_id=$1 AND ({}) AND {})",
                            ranges.join(" OR "),
                            inner.sql
                        ),
                        exact: inner.exact,
                    }
                }
            }
            _ => Predicate::all(false),
        }
    }

    fn relation_inputs(&mut self, filter: &QueryFilter, inputs: &mut Vec<Predicate>) {
        match filter {
            QueryFilter::Exists { condition } => {
                let sub_core = filter_implies_core_kind(condition);
                inputs.push(self.filter(
                    "e",
                    Some("p"),
                    FilterScope::Candidate,
                    sub_core,
                    condition,
                ));
                self.relation_inputs(condition, inputs);
            }
            QueryFilter::TextCandidate {
                field,
                partition_by,
                terms,
            } if !partition_by.is_empty() => {
                if field == "data.delta"
                    && partition_by == &["kind", "data.request_id"]
                    && !text_candidate_terms(terms).is_empty()
                {
                    let step_text = self.add("step/text".to_owned());
                    inputs.push(Predicate {
                        sql: format!(
                            "(e.kind COLLATE \"C\" = {step_text} AND e.request_id IS NOT NULL)"
                        ),
                        exact: false,
                    });
                }
            }
            QueryFilter::Not { condition } => self.relation_inputs(condition, inputs),
            QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
                for condition in conditions {
                    self.relation_inputs(condition, inputs);
                }
            }
            _ => {}
        }
    }
}

fn combine(parts: Vec<Predicate>, and: bool) -> Predicate {
    let identity = if and { "TRUE" } else { "FALSE" };
    let exact = parts.iter().all(|p| p.exact);
    let kept: Vec<_> = parts
        .into_iter()
        .map(|p| p.sql)
        .filter(|sql| sql != identity)
        .collect();
    if kept.is_empty() {
        return Predicate {
            sql: identity.into(),
            exact,
        };
    }
    let sql = if kept.len() == 1 {
        kept.into_iter().next().unwrap()
    } else {
        format!("({})", kept.join(if and { " AND " } else { " OR " }))
    };
    Predicate { sql, exact }
}
fn content_operand(value: &QueryOperand) -> bool {
    match value {
        QueryOperand::Field { path }
        | QueryOperand::Outer { path }
        | QueryOperand::Root { path } => request_content_field(path),
        QueryOperand::Concat { parts } => parts.iter().any(content_operand),
        QueryOperand::Element { .. } | QueryOperand::Value { .. } => false,
    }
}
fn content_filter(filter: &QueryFilter) -> bool {
    match filter {
        QueryFilter::Compare { left, right, .. } => content_operand(left) || content_operand(right),
        QueryFilter::In { value, .. }
        | QueryFilter::Present { value }
        | QueryFilter::Prefix { value, .. }
        | QueryFilter::Contains { value, .. } => content_operand(value),
        QueryFilter::Any { field, condition } => {
            request_content_field(field) || content_filter(condition)
        }
        QueryFilter::TextCandidate {
            field,
            partition_by,
            ..
        } => {
            request_content_field(field)
                || partition_by.iter().any(|path| request_content_field(path))
        }
        QueryFilter::Or { conditions } | QueryFilter::And { conditions } => {
            conditions.iter().any(content_filter)
        }
        QueryFilter::Not { condition } | QueryFilter::Exists { condition } => {
            content_filter(condition)
        }
    }
}
fn needs_request(query: &QuerySpec, residual_filter: Option<&QueryFilter>) -> bool {
    let select = match &query.select {
        QuerySelect::Events => true,
        QuerySelect::Fields { fields } => fields.iter().any(|path| request_content_field(path)),
        QuerySelect::Characters { field } => request_content_field(field),
        QuerySelect::Count | QuerySelect::Exists => false,
    };
    select
        || query
            .group_by
            .iter()
            .any(|path| request_content_field(path))
        || query.order_by.iter().any(
            |order| matches!(&order.key, QueryOrderKey::Field{path} if request_content_field(path)),
        )
        || residual_filter.is_some_and(content_filter)
}

#[derive(Clone, Copy)]
enum HeaderSlot {
    Id(usize, usize),
    Kind(usize),
    Position,
    PositionBranchId,
    PositionSequence,
    CreateAt(usize),
    ParentCallId(usize),
    Tags(usize),
    Bytea(usize),
}

fn build_header_projection(
    fields: &[String],
    core_kind: bool,
    scope_sql: &str,
    filter_sql: &str,
    descending: bool,
) -> Option<(String, Vec<HeaderSlot>)> {
    let mut cols: Vec<String> = vec!["e.sequence".into()];
    let mut column_index = |expr: &str| -> usize {
        if let Some(pos) = cols.iter().position(|existing| existing == expr) {
            pos
        } else {
            cols.push(expr.to_owned());
            cols.len() - 1
        }
    };
    let mut slots = Vec::with_capacity(fields.len());
    for path in fields {
        let slot = match path.as_str() {
            "id" => HeaderSlot::Id(column_index("e.uuid_id"), column_index("e.event_id")),
            "kind" => HeaderSlot::Kind(column_index("e.kind")),
            "position" => HeaderSlot::Position,
            "position.branch_id" => HeaderSlot::PositionBranchId,
            "position.sequence" => HeaderSlot::PositionSequence,
            "create_at" => HeaderSlot::CreateAt(column_index("e.created_at")),
            "parent_call_id" => HeaderSlot::ParentCallId(column_index("e.parent_call_id")),
            "tags" => HeaderSlot::Tags(column_index("e.tags")),
            _ if core_kind => {
                let col = bytea_column(path)?;
                HeaderSlot::Bytea(column_index(&format!("e.{col}")))
            }
            _ => return None,
        };
        slots.push(slot);
    }
    let direction = if descending { "DESC" } else { "ASC" };
    let sql = format!(
        "SELECT {} FROM timeline_events e WHERE {scope_sql} AND {filter_sql} ORDER BY e.sequence {direction}",
        cols.join(",")
    );
    Some((sql, slots))
}

fn decode_header_row(
    row: &tokio_postgres::Row,
    branch_id: &str,
    slots: &[HeaderSlot],
) -> Result<(u64, QueryRow)> {
    let sequence = row.get::<_, i64>(0) as u64;
    let mut values = Vec::with_capacity(slots.len());
    for slot in slots {
        let value = match *slot {
            HeaderSlot::Id(uuid_col, id_col) => QueryValue::Value {
                value: Value::String(decode_id(row.get(uuid_col), row.get(id_col))?),
            },
            HeaderSlot::Kind(col) => QueryValue::Value {
                value: Value::String(row.get(col)),
            },
            HeaderSlot::Position => QueryValue::Value {
                value: serde_json::to_value(TimelinePosition {
                    branch_id: branch_id.to_owned(),
                    sequence,
                })
                .map_err(|e| AgentError::Storage(e.to_string()))?,
            },
            HeaderSlot::PositionBranchId => QueryValue::Value {
                value: Value::String(branch_id.to_owned()),
            },
            HeaderSlot::PositionSequence => QueryValue::Value {
                value: sequence.into(),
            },
            HeaderSlot::CreateAt(col) => QueryValue::Value {
                value: (row.get::<_, i64>(col) as u64).into(),
            },
            HeaderSlot::ParentCallId(col) | HeaderSlot::Bytea(col) => {
                let bytes: Option<&[u8]> = row.get(col);
                match bytes {
                    Some(bytes) => QueryValue::Value {
                        value: Value::String(
                            std::str::from_utf8(bytes)
                                .map_err(|_| AgentError::Storage("invalid Timeline text".into()))?
                                .to_owned(),
                        ),
                    },
                    None => QueryValue::Missing,
                }
            }
            HeaderSlot::Tags(col) => {
                let bytes: Option<&[u8]> = row.get(col);
                match bytes {
                    Some(bytes) => {
                        let tags: Vec<String> = decode(bytes)?;
                        QueryValue::Value {
                            value: serde_json::to_value(tags)
                                .map_err(|e| AgentError::Storage(e.to_string()))?,
                        }
                    }
                    None => QueryValue::Missing,
                }
            }
        };
        values.push(value);
    }
    Ok((
        sequence,
        QueryRow {
            group: Vec::new(),
            values,
        },
    ))
}

enum PlanMode {
    Exists {
        sql: String,
    },
    Count {
        sql: String,
    },
    HeaderFields {
        sql: String,
        slots: Vec<HeaderSlot>,
        descending: bool,
        seek: Option<(usize, u64)>,
        limit: usize,
        single_pick: bool,
        binding: String,
        explicit_position_order: bool,
    },
    KindBatch {
        sql: String,
        seek: Option<(usize, u64)>,
    },
    Records {
        sql: String,
        ordered: Option<bool>,
        seek: Option<(usize, u64)>,
        reverse_rows: bool,
        residual_filter: Option<QueryFilter>,
    },
}

struct Plan {
    mode: PlanMode,
    params: Vec<Box<dyn ToSql + Sync + Send>>,
}

fn batch_kinds(filter: &QueryFilter) -> Option<(&[Value], &'static str)> {
    let (kind, predicate) = match filter {
        QueryFilter::And { conditions } => {
            let [
                kind,
                QueryFilter::TextCandidate {
                    field,
                    partition_by,
                    terms,
                },
                QueryFilter::Present {
                    value: QueryOperand::Field { path },
                },
            ] = conditions.as_slice()
            else {
                return None;
            };
            if field != "data"
                || !partition_by.is_empty()
                || terms.as_slice() != ["creation_key"]
                || path != "data.creation_key"
            {
                return None;
            }
            (
                kind,
                r#"AND position('"creation_key":'::bytea in p.body) > 0"#,
            )
        }
        other => (other, ""),
    };
    let QueryFilter::In {
        value: QueryOperand::Field { path },
        values,
    } = kind
    else {
        return None;
    };
    if path != "kind"
        || !values
            .iter()
            .all(|v| v.as_str().is_some_and(|s| !s.contains('\0')))
        || (!predicate.is_empty() && !values.iter().all(|v| v == "branch/create"))
    {
        return None;
    }
    Some((values, predicate))
}

impl Plan {
    fn build(
        scope: &TimelineReadScope,
        query: &QuerySpec,
        page: Option<&QueryPage>,
    ) -> Result<Self> {
        query.validate(page)?;
        scope.validate_tails()?;
        let all_tails_empty = scope.segments.iter().all(|segment| segment.tail.is_empty());
        let mut bindings = Bindings::new(all_tails_empty.then_some(scope));
        let mut inputs = Vec::new();
        let mut filter = Predicate::all(true);
        let mut residual_filter: Option<QueryFilter> = None;
        let outer_core = query.filter.as_ref().is_some_and(filter_implies_core_kind);
        if let Some(condition) = &query.filter {
            if all_tails_empty {
                let mut conjuncts = Vec::new();
                flatten_and(condition, &mut conjuncts);
                let mut parts = Vec::with_capacity(conjuncts.len());
                let mut exact_conjuncts = Vec::new();
                let mut residual = Vec::new();
                for conjunct in conjuncts {
                    let pred = bindings.filter(
                        "e",
                        Some("p"),
                        FilterScope::TopLevel,
                        outer_core,
                        conjunct,
                    );
                    if !pred.exact {
                        bindings.relation_inputs(conjunct, &mut inputs);
                        residual.push(conjunct.clone());
                    } else {
                        exact_conjuncts.push(conjunct);
                    }
                    parts.push(pred);
                }
                filter = combine(parts, true);
                if inputs.is_empty() {
                    residual_filter = match residual.len() {
                        0 => None,
                        1 => Some(residual.pop().unwrap()),
                        _ => Some(QueryFilter::And {
                            conditions: residual,
                        }),
                    };
                } else {
                    for conjunct in exact_conjuncts {
                        bindings.relation_inputs(conjunct, &mut inputs);
                    }
                    residual_filter = Some(condition.clone());
                }
            } else {
                filter =
                    bindings.filter("e", Some("p"), FilterScope::TopLevel, outer_core, condition);
                if !filter.exact {
                    bindings.relation_inputs(condition, &mut inputs);
                }
                residual_filter = Some(condition.clone());
            }
        }
        let correlated = !inputs.is_empty();
        if correlated {
            inputs.push(filter);
            filter = combine(inputs, false);
        }
        let scope_sql = "e.session_id=$1 AND e.branch_id=$2 AND e.sequence BETWEEN $3 AND $4";

        if !correlated && filter.exact && all_tails_empty {
            debug_assert!(!filter.sql.contains("p.body"));
            if matches!(query.select, QuerySelect::Exists) {
                return Ok(Self {
                    mode: PlanMode::Exists {
                        sql: format!(
                            "SELECT 1 FROM timeline_events e WHERE {scope_sql} AND {} LIMIT 1",
                            filter.sql
                        ),
                    },
                    params: bindings.params,
                });
            }
            if matches!(query.select, QuerySelect::Count) && query.group_by.is_empty() {
                return Ok(Self {
                    mode: PlanMode::Count {
                        sql: format!(
                            "SELECT count(*)::bigint FROM timeline_events e WHERE {scope_sql} AND {}",
                            filter.sql
                        ),
                    },
                    params: bindings.params,
                });
            }
            if query.group_by.is_empty()
                && let QuerySelect::Fields { fields } = &query.select
                && let Some(page) = page
            {
                let position_order = match query.order_by.as_slice() {
                    [] => Some(false),
                    [o] if o.key == QueryOrderKey::Position => {
                        Some(o.direction == TimelineQueryDirection::Descending)
                    }
                    _ => None,
                };
                if let Some(order_desc) = position_order {
                    if let Some(pick) = query.pick {
                        let descending = pick == QueryPick::Last;
                        if page.after.is_none()
                            && let Some((sql, slots)) = build_header_projection(
                                fields,
                                outer_core,
                                scope_sql,
                                &filter.sql,
                                descending,
                            )
                        {
                            return Ok(Self {
                                mode: PlanMode::HeaderFields {
                                    sql,
                                    slots,
                                    descending,
                                    seek: None,
                                    limit: 1,
                                    single_pick: true,
                                    binding: String::new(),
                                    explicit_position_order: false,
                                },
                                params: bindings.params,
                            });
                        }
                    } else {
                        let binding = scope.query_binding(query)?;
                        let explicit_position_order = !query.order_by.is_empty();
                        let expected_keys = if explicit_position_order { 4 } else { 2 };
                        let valid_seek = match &page.after {
                            None => Some(None),
                            Some(cursor)
                                if cursor.binding == binding
                                    && cursor.keys.len() == expected_keys =>
                            {
                                match cursor.keys.as_slice() {
                                    [
                                        QueryValue::Value { value: ord },
                                        QueryValue::Value { value: seq },
                                        rest @ ..,
                                    ] if rest.is_empty() || rest == &cursor.keys[..2] => ord
                                        .as_u64()
                                        .and_then(|o| usize::try_from(o).ok())
                                        .zip(seq.as_u64())
                                        .map(Some),
                                    _ => None,
                                }
                            }
                            Some(_) => None,
                        };
                        if let Some(seek) = valid_seek
                            && let Some((sql, slots)) = build_header_projection(
                                fields,
                                outer_core,
                                scope_sql,
                                &filter.sql,
                                order_desc,
                            )
                        {
                            let limit = usize::try_from(page.limit.get()).unwrap_or(usize::MAX);
                            return Ok(Self {
                                mode: PlanMode::HeaderFields {
                                    sql,
                                    slots,
                                    descending: order_desc,
                                    seek,
                                    limit,
                                    single_pick: false,
                                    binding,
                                    explicit_position_order,
                                },
                                params: bindings.params,
                            });
                        }
                    }
                }
            }
        }

        let single_pick = query.group_by.is_empty() && query.pick.is_some();
        if single_pick && !correlated && filter.exact {
            let descending = query.pick == Some(QueryPick::Last);
            let direction = if descending { "DESC" } else { "ASC" };
            return Ok(Self {
                mode: PlanMode::Records {
                    sql: format!(
                        "{RECORDS} WHERE {scope_sql} AND {} ORDER BY e.sequence {direction} LIMIT 1",
                        filter.sql
                    ),
                    ordered: None,
                    seek: None,
                    reverse_rows: descending,
                    residual_filter,
                },
                params: bindings.params,
            });
        }

        let ungrouped_rows = query.group_by.is_empty()
            && query.pick.is_none()
            && matches!(
                query.select,
                QuerySelect::Fields { .. } | QuerySelect::Events
            );
        let ordered = if ungrouped_rows {
            match query.order_by.as_slice() {
                [] => Some(true),
                [o] if o.key == QueryOrderKey::Position => {
                    Some(o.direction == TimelineQueryDirection::Ascending)
                }
                _ => None,
            }
        } else {
            None
        };
        let seek = if ordered.is_some() && !correlated {
            page.and_then(|p| p.after.as_ref())
                .and_then(|c| match c.keys.as_slice() {
                    [
                        QueryValue::Value { value: ordinal },
                        QueryValue::Value { value: sequence },
                        ..,
                    ] => Some((usize::try_from(ordinal.as_u64()?).ok()?, sequence.as_u64()?)),
                    _ => None,
                })
        } else {
            None
        };
        let limit = page
            .filter(|_| !correlated && filter.exact && ungrouped_rows)
            .map(|p| p.limit.get().saturating_add(1).min(i64::MAX as u64));
        if !scope.segments.is_empty()
            && all_tails_empty
            && ungrouped_rows
            && query.order_by.is_empty()
            && matches!(query.select, QuerySelect::Fields { .. })
            && let Some(page) = page
            && let Some((values, predicate)) = query.filter.as_ref().and_then(batch_kinds)
            && (scope.segments.len() > 1 || !predicate.is_empty())
        {
            let limit = page.limit.get().saturating_add(1).min(i64::MAX as u64);
            let kinds: Vec<_> = values
                .iter()
                .map(|value| value.as_str().expect("exact kind filter").to_owned())
                .collect();
            return Ok(Self {
                mode: PlanMode::KindBatch {
                    sql: format!(
                        "SELECT r.*,s.ord FROM unnest($2::text[],$3::bigint[],$4::bigint[])
                         WITH ORDINALITY AS s(branch,lo,hi,ord)
                         CROSS JOIN (SELECT DISTINCT unnest($5::text[]) COLLATE \"C\" AS kind) k
                         CROSS JOIN LATERAL (
                             {RECORDS} WHERE e.session_id=$1 AND e.branch_id=s.branch
                             AND e.sequence BETWEEN s.lo AND s.hi AND e.kind=k.kind {predicate}
                             ORDER BY e.sequence LIMIT {limit}
                         ) r ORDER BY s.ord,r.sequence LIMIT {limit}"
                    ),
                    seek,
                },
                params: vec![Box::new(kinds)],
            });
        }
        let newest_source = matches!(query.order_by.as_slice(), [first, then]
            if matches!(&first.key, QueryOrderKey::Field { path } if path == "data.current.at.sequence")
                && first.direction == TimelineQueryDirection::Descending
                && then.key == QueryOrderKey::Position && then.direction == first.direction);
        let (sql, reverse_rows) = if newest_source
            && page.is_some_and(|p| p.after.is_none())
            && let Some(limit) = limit
        {
            debug_assert!(!filter.sql.contains("p.body"));
            (
                format!(
                    "WITH candidates AS NOT MATERIALIZED (
                SELECT e.sequence,e.source_sequence FROM timeline_events e WHERE {scope_sql} AND {filter})
                {RECORDS} WHERE {scope_sql} AND e.sequence IN (
                    SELECT sequence FROM candidates WHERE source_sequence IS NULL UNION ALL
                    (SELECT sequence FROM candidates WHERE source_sequence IS NOT NULL
                     ORDER BY source_sequence DESC,sequence DESC LIMIT {limit})) ORDER BY e.sequence",
                    filter = filter.sql
                ),
                false,
            )
        } else {
            let descending = ordered == Some(false);
            let direction = if descending { "DESC" } else { "ASC" };
            let bound = limit
                .filter(|_| ordered.is_some())
                .map(|k| format!(" LIMIT {k}"))
                .unwrap_or_default();
            (
                format!(
                    "{RECORDS} WHERE {scope_sql} AND {filter} ORDER BY e.sequence {direction}{bound}",
                    filter = filter.sql
                ),
                descending,
            )
        };
        Ok(Self {
            mode: PlanMode::Records {
                sql,
                ordered,
                seek,
                reverse_rows,
                residual_filter,
            },
            params: bindings.params,
        })
    }
}

pub(super) async fn execute(
    db: &PostgresStorage,
    scope: &TimelineReadScope,
    query: &QuerySpec,
    page: Option<&QueryPage>,
) -> Result<QueryResult> {
    let plan = Plan::build(scope, query, page)?;
    let mut client = db.client().await?;
    let tx = client
        .build_transaction()
        .read_only(true)
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .start()
        .await
        .map_err(db_error)?;
    if matches!(plan.mode, PlanMode::KindBatch { .. }) {
        return execute_plan(tx, plan, scope, query, page).await;
    }
    for segment in &scope.segments {
        let high = segment.stored_through.min(segment.through);
        let head: i64 = tx
            .query_one(
                "SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id=$2",
                &[&scope.key.session_id, &segment.branch_id],
            )
            .await
            .map_err(db_error)?
            .get(0);
        if high > head as u64 {
            return Err(AgentError::Storage(
                "property read exceeds stored history".into(),
            ));
        }
    }
    execute_plan(tx, plan, scope, query, page).await
}

pub(super) async fn execute_at_head(
    db: &PostgresStorage,
    key: &dim_agent_runtime::TimelineKey,
    query: &QuerySpec,
    page: Option<&QueryPage>,
) -> Result<dim_agent_runtime::TimelineQueryReply> {
    query.validate(page)?;
    if page.is_some_and(|page| page.after.is_some()) {
        return Err(AgentError::InvalidInput(
            "continued queries require the original through".into(),
        ));
    }
    let mut client = db.client().await?;
    let tx = client
        .build_transaction()
        .read_only(true)
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .start()
        .await
        .map_err(db_error)?;
    let head: i64 = tx
        .query_one(
            "SELECT sequence FROM timeline_branches WHERE session_id=$1 AND branch_id=$2",
            &[&key.session_id, &key.branch_id],
        )
        .await
        .map_err(db_error)?
        .get(0);
    let head = u64::try_from(head)
        .map_err(|_| AgentError::Storage("negative branch head sequence".into()))?;
    let scope = TimelineReadScope {
        key: key.clone(),
        through: head,
        segments: vec![dim_agent_runtime::TimelineReadSegment {
            branch_id: key.branch_id.clone(),
            from: 1,
            through: head,
            stored_through: head,
            tail: Vec::new(),
        }],
    };
    let plan = Plan::build(&scope, query, page)?;
    let reply = execute_plan(tx, plan, &scope, query, page).await?;
    Ok(dim_agent_runtime::TimelineQueryReply {
        through: head,
        result: reply.result,
        next: reply.next,
    })
}

async fn execute_plan(
    tx: deadpool_postgres::Transaction<'_>,
    plan: Plan,
    scope: &TimelineReadScope,
    query: &QuerySpec,
    page: Option<&QueryPage>,
) -> Result<QueryResult> {
    match plan.mode {
        PlanMode::Exists { sql } => {
            for segment in &scope.segments {
                let high = segment.stored_through.min(segment.through);
                let low = segment.from;
                if high > 0 && high >= low {
                    let low = integer(low)?;
                    let high = integer(high)?;
                    let mut params: Vec<&(dyn ToSql + Sync)> =
                        vec![&scope.key.session_id, &segment.branch_id, &low, &high];
                    params.extend(
                        plan.params
                            .iter()
                            .map(|p| p.as_ref() as &(dyn ToSql + Sync)),
                    );
                    if tx
                        .query_opt(&sql, &params)
                        .await
                        .map_err(db_error)?
                        .is_some()
                    {
                        tx.commit().await.map_err(db_error)?;
                        return Ok(QueryResult {
                            result: QueryOutput::Exists { exists: true },
                            next: None,
                        });
                    }
                }
            }
            tx.commit().await.map_err(db_error)?;
            Ok(QueryResult {
                result: QueryOutput::Exists { exists: false },
                next: None,
            })
        }
        PlanMode::Count { sql } => {
            let mut count = 0u64;
            for segment in &scope.segments {
                let high = segment.stored_through.min(segment.through);
                let low = segment.from;
                if high > 0 && high >= low {
                    let low = integer(low)?;
                    let high = integer(high)?;
                    let mut params: Vec<&(dyn ToSql + Sync)> =
                        vec![&scope.key.session_id, &segment.branch_id, &low, &high];
                    params.extend(
                        plan.params
                            .iter()
                            .map(|p| p.as_ref() as &(dyn ToSql + Sync)),
                    );
                    let segment_count: i64 =
                        tx.query_one(&sql, &params).await.map_err(db_error)?.get(0);
                    count = count.saturating_add(segment_count as u64);
                }
            }
            tx.commit().await.map_err(db_error)?;
            Ok(QueryResult {
                result: QueryOutput::Count { count },
                next: None,
            })
        }
        PlanMode::HeaderFields {
            sql,
            slots,
            descending,
            seek,
            limit,
            single_pick,
            binding,
            explicit_position_order,
        } => {
            let target = if single_pick {
                1usize
            } else {
                limit.saturating_add(1)
            };
            let mut rows: Vec<(usize, u64, QueryRow)> = Vec::new();
            let ordinals: Vec<usize> = if descending {
                (0..scope.segments.len()).rev().collect()
            } else {
                (0..scope.segments.len()).collect()
            };
            for ordinal in ordinals {
                if rows.len() >= target {
                    break;
                }
                let segment = &scope.segments[ordinal];
                let mut high = segment.stored_through.min(segment.through);
                let mut low = segment.from;
                if let Some((at, seq)) = seek {
                    if ordinal == at {
                        if descending {
                            high = high.min(seq.saturating_sub(1));
                        } else {
                            low = low.max(seq.saturating_add(1));
                        }
                    } else if (ordinal < at) == !descending {
                        high = 0;
                    }
                }
                if high > 0 && high >= low {
                    let low = integer(low)?;
                    let high = integer(high)?;
                    let remaining = ((target - rows.len()) as u64).min(i64::MAX as u64);
                    let segment_sql = format!("{sql} LIMIT {remaining}");
                    let mut params: Vec<&(dyn ToSql + Sync)> =
                        vec![&scope.key.session_id, &segment.branch_id, &low, &high];
                    params.extend(
                        plan.params
                            .iter()
                            .map(|p| p.as_ref() as &(dyn ToSql + Sync)),
                    );
                    for row in tx.query(&segment_sql, &params).await.map_err(db_error)? {
                        let (sequence, decoded) =
                            decode_header_row(&row, &segment.branch_id, &slots)?;
                        rows.push((ordinal, sequence, decoded));
                    }
                }
            }
            tx.commit().await.map_err(db_error)?;
            let more = !single_pick && rows.len() > limit;
            if more {
                rows.truncate(limit);
            }
            let next = if more {
                rows.last().map(|(ordinal, sequence, _)| {
                    let ord = QueryValue::Value {
                        value: (*ordinal as u64).into(),
                    };
                    let seq = QueryValue::Value {
                        value: (*sequence).into(),
                    };
                    let keys = if explicit_position_order {
                        vec![ord.clone(), seq.clone(), ord, seq]
                    } else {
                        vec![ord, seq]
                    };
                    QueryCursor { binding, keys }
                })
            } else {
                None
            };
            Ok(QueryResult {
                result: QueryOutput::Rows {
                    rows: rows.into_iter().map(|(_, _, row)| row).collect(),
                },
                next,
            })
        }
        PlanMode::KindBatch { sql, seek } => {
            let session = &scope.key.session_id;
            let branches: Vec<_> = scope
                .segments
                .iter()
                .map(|s| s.branch_id.as_str())
                .collect();
            let heads = tx
                .query(
                    "SELECT b.sequence FROM unnest($2::text[]) WITH ORDINALITY AS s(branch,ord)
                     LEFT JOIN timeline_branches b ON b.session_id=$1 AND b.branch_id=s.branch
                     ORDER BY s.ord",
                    &[session, &branches],
                )
                .await
                .map_err(db_error)?;
            let mut lows = Vec::with_capacity(branches.len());
            let mut highs = Vec::with_capacity(branches.len());
            for (ordinal, (segment, head)) in scope.segments.iter().zip(heads).enumerate() {
                let high = segment.stored_through.min(segment.through);
                if head
                    .get::<_, Option<i64>>(0)
                    .is_none_or(|h| high > h as u64)
                {
                    return Err(AgentError::Storage(
                        "property read exceeds stored history".into(),
                    ));
                }
                let mut low = segment.from;
                if let Some((at, seq)) = seek
                    && at == ordinal
                {
                    low = low.max(seq.saturating_add(1));
                }
                let skip = low > high || seek.is_some_and(|(at, _)| ordinal < at);
                lows.push(if skip { 1 } else { integer(low)? });
                highs.push(if skip { 0 } else { integer(high)? });
            }
            let mut params: Vec<&(dyn ToSql + Sync)> = vec![session, &branches, &lows, &highs];
            params.extend(
                plan.params
                    .iter()
                    .map(|p| p.as_ref() as &(dyn ToSql + Sync)),
            );
            let mut segments = vec![Vec::new(); branches.len()];
            for row in tx.query(&sql, &params).await.map_err(db_error)? {
                let ordinal = row.get::<_, i64>("ord") as usize - 1;
                segments[ordinal].push(row);
            }
            let stored =
                records(&*tx, session, &segments, needs_request(query, None), false).await?;
            tx.commit().await.map_err(db_error)?;
            evaluate_timeline_query_with_filter(
                &stored.iter().map(Vec::as_slice).collect::<Vec<_>>(),
                scope,
                query,
                None,
                page,
            )
        }
        PlanMode::Records {
            sql,
            ordered,
            seek,
            reverse_rows,
            residual_filter,
        } => {
            let mut segments = Vec::with_capacity(scope.segments.len());
            for (ordinal, segment) in scope.segments.iter().enumerate() {
                let mut high = segment.stored_through.min(segment.through);
                let mut low = segment.from;
                if let Some((at, seq)) = seek {
                    if ordinal == at {
                        if ordered == Some(false) {
                            high = high.min(seq.saturating_sub(1));
                        } else {
                            low = low.max(seq.saturating_add(1));
                        }
                    } else if (ordinal < at) == (ordered == Some(true)) {
                        high = 0;
                    }
                }
                let mut segment_records = Vec::new();
                if high > 0 && high >= low {
                    let low = integer(low)?;
                    let high = integer(high)?;
                    let mut params: Vec<&(dyn ToSql + Sync)> =
                        vec![&scope.key.session_id, &segment.branch_id, &low, &high];
                    params.extend(
                        plan.params
                            .iter()
                            .map(|p| p.as_ref() as &(dyn ToSql + Sync)),
                    );
                    segment_records = tx.query(&sql, &params).await.map_err(db_error)?;
                    if reverse_rows {
                        segment_records.reverse();
                    }
                }
                segments.push(segment_records);
            }
            let stored = records(
                &*tx,
                &scope.key.session_id,
                &segments,
                needs_request(query, residual_filter.as_ref()),
                false,
            )
            .await?;
            tx.commit().await.map_err(db_error)?;
            evaluate_timeline_query_with_filter(
                &stored.iter().map(Vec::as_slice).collect::<Vec<_>>(),
                scope,
                query,
                residual_filter.as_ref(),
                page,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dim_agent_runtime::{TimelineKey, TimelineReadSegment};
    use serde_json::json;
    use std::num::NonZeroU64;

    fn test_scope(segments: Vec<TimelineReadSegment>) -> TimelineReadScope {
        let through = segments.last().map_or(0, |s| s.through);
        TimelineReadScope {
            key: TimelineKey {
                session_id: "s".into(),
                branch_id: "main".into(),
            },
            through,
            segments,
        }
    }

    fn stored_segment(branch: &str, through: u64) -> TimelineReadSegment {
        TimelineReadSegment {
            branch_id: branch.into(),
            from: 1,
            through,
            stored_through: through,
            tail: vec![],
        }
    }

    fn max_placeholder(sql: &str) -> usize {
        let mut max = 0;
        let bytes = sql.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'$' {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i > start {
                    let n: usize = sql[start..i].parse().unwrap();
                    max = max.max(n);
                }
            } else {
                i += 1;
            }
        }
        max
    }

    #[test]
    fn header_only_exists_count_pick_and_correlated_anti_join_push_down_to_sql() {
        let scope = test_scope(vec![stored_segment("main", 10), stored_segment("child", 5)]);
        let live_inputs_filter = QueryFilter::And {
            conditions: vec![
                QueryFilter::Compare {
                    left: QueryOperand::Field {
                        path: "kind".into(),
                    },
                    comparison: QueryComparison::Eq,
                    right: QueryOperand::Value {
                        value: json!("input/message"),
                    },
                },
                QueryFilter::Not {
                    condition: Box::new(QueryFilter::Exists {
                        condition: Box::new(QueryFilter::And {
                            conditions: vec![
                                QueryFilter::In {
                                    value: QueryOperand::Field {
                                        path: "kind".into(),
                                    },
                                    values: vec![json!("input/consumed"), json!("input/deleted")],
                                },
                                QueryFilter::Present {
                                    value: QueryOperand::Field {
                                        path: "data".into(),
                                    },
                                },
                                QueryFilter::Compare {
                                    left: QueryOperand::Field {
                                        path: "data.input_id".into(),
                                    },
                                    comparison: QueryComparison::Eq,
                                    right: QueryOperand::Outer { path: "id".into() },
                                },
                            ],
                        }),
                    }),
                },
            ],
        };

        let exists_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(live_inputs_filter.clone()),
                select: QuerySelect::Exists,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            None,
        )
        .unwrap();
        let PlanMode::Exists { sql } = exists_plan.mode else {
            panic!("expected Exists fast path");
        };
        assert!(!sql.contains("timeline_payloads"), "{sql}");
        assert!(
            sql.contains("EXISTS (SELECT 1 FROM timeline_events i"),
            "{sql}"
        );
        assert!(
            sql.contains("convert_to((encode(e.event_id,'hex')::uuid)::text,'UTF8')"),
            "{sql}"
        );
        assert_eq!(max_placeholder(&sql), exists_plan.params.len() + 4);

        let count_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(live_inputs_filter.clone()),
                select: QuerySelect::Count,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            None,
        )
        .unwrap();
        let PlanMode::Count { sql } = count_plan.mode else {
            panic!("expected Count fast path");
        };
        assert!(!sql.contains("timeline_payloads"), "{sql}");
        assert!(sql.contains("SELECT count(*)::bigint"), "{sql}");
        assert_eq!(max_placeholder(&sql), count_plan.params.len() + 4);

        let pick_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(live_inputs_filter),
                select: QuerySelect::Events,
                group_by: vec![],
                pick: Some(QueryPick::Last),
                order_by: vec![],
            },
            Some(&QueryPage {
                limit: NonZeroU64::MIN,
                after: None,
            }),
        )
        .unwrap();
        let PlanMode::Records {
            sql, reverse_rows, ..
        } = pick_plan.mode
        else {
            panic!("expected Records pick plan");
        };
        assert!(reverse_rows);
        assert!(sql.ends_with("ORDER BY e.sequence DESC LIMIT 1"), "{sql}");
        assert_eq!(max_placeholder(&sql), pick_plan.params.len() + 4);
    }

    #[test]
    fn unsupported_exists_rolls_back_bindings_without_leaking_parameters() {
        let scope = test_scope(vec![stored_segment("main", 10)]);
        for filter in [
            QueryFilter::Not {
                condition: Box::new(QueryFilter::Exists {
                    condition: Box::new(QueryFilter::And {
                        conditions: vec![
                            QueryFilter::Compare {
                                left: QueryOperand::Field {
                                    path: "kind".into(),
                                },
                                comparison: QueryComparison::Eq,
                                right: QueryOperand::Value {
                                    value: json!("step/text"),
                                },
                            },
                            QueryFilter::Contains {
                                value: QueryOperand::Field {
                                    path: "data.delta".into(),
                                },
                                text: "needle".into(),
                            },
                        ],
                    }),
                }),
            },
            QueryFilter::Exists {
                condition: Box::new(QueryFilter::Contains {
                    value: QueryOperand::Field {
                        path: "data.delta".into(),
                    },
                    text: "needle".into(),
                }),
            },
        ] {
            let plan = Plan::build(
                &scope,
                &QuerySpec {
                    filter: Some(filter),
                    select: QuerySelect::Count,
                    group_by: vec![],
                    pick: None,
                    order_by: vec![],
                },
                None,
            )
            .unwrap();
            let PlanMode::Records { sql, .. } = plan.mode else {
                panic!("unsupported EXISTS must fall back to Records");
            };
            assert!(!sql.contains("EXISTS ("), "{sql}");
            assert_eq!(max_placeholder(&sql), plan.params.len() + 4);
        }
    }

    #[test]
    fn core_bytea_correlations_envelope_presence_and_positive_exists_push_down() {
        let scope = test_scope(vec![stored_segment("main", 20)]);
        let eq_val = |path: &str, value: Value| QueryFilter::Compare {
            left: QueryOperand::Field { path: path.into() },
            comparison: QueryComparison::Eq,
            right: QueryOperand::Value { value },
        };
        let eq_outer = |inner: &str, outer: &str| QueryFilter::Compare {
            left: QueryOperand::Field { path: inner.into() },
            comparison: QueryComparison::Eq,
            right: QueryOperand::Outer { path: outer.into() },
        };

        let model_call_filter = QueryFilter::And {
            conditions: vec![
                eq_val("kind", json!("model/call")),
                QueryFilter::Not {
                    condition: Box::new(QueryFilter::Present {
                        value: QueryOperand::Field {
                            path: "parent_call_id".into(),
                        },
                    }),
                },
                QueryFilter::Not {
                    condition: Box::new(QueryFilter::Exists {
                        condition: Box::new(QueryFilter::And {
                            conditions: vec![
                                eq_val("kind", json!("step/model-output-end")),
                                eq_outer("data.turn_id", "data.turn_id"),
                                eq_outer("data.request_id", "data.request_id"),
                            ],
                        }),
                    }),
                },
            ],
        };
        let count_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(model_call_filter),
                select: QuerySelect::Count,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            None,
        )
        .unwrap();
        let PlanMode::Count { sql } = count_plan.mode else {
            panic!("expected Count fast path for core bytea anti-join");
        };
        assert!(!sql.contains("timeline_payloads"), "{sql}");
        assert!(sql.contains("e.parent_call_id IS NOT NULL"), "{sql}");
        assert!(sql.contains("i.turn_id = e.turn_id"), "{sql}");
        assert!(sql.contains("i.request_id = e.request_id"), "{sql}");
        assert_eq!(max_placeholder(&sql), count_plan.params.len() + 4);

        let positive_filter = QueryFilter::And {
            conditions: vec![
                eq_val("kind", json!("input/consumed")),
                QueryFilter::Exists {
                    condition: Box::new(QueryFilter::And {
                        conditions: vec![
                            eq_val("kind", json!("input/message")),
                            eq_outer("id", "data.input_id"),
                        ],
                    }),
                },
            ],
        };
        let positive_spec = QuerySpec {
            filter: Some(positive_filter.clone()),
            select: QuerySelect::Fields {
                fields: vec!["id".into(), "data.input_id".into()],
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        };
        let binding = scope.query_binding(&positive_spec).unwrap();
        let positive_plan = Plan::build(
            &scope,
            &positive_spec,
            Some(&QueryPage {
                limit: NonZeroU64::new(5).unwrap(),
                after: Some(dim_agent_runtime::QueryCursor {
                    binding,
                    keys: vec![
                        QueryValue::Value { value: json!(0) },
                        QueryValue::Value { value: json!(3) },
                    ],
                }),
            }),
        )
        .unwrap();
        let PlanMode::HeaderFields {
            sql,
            seek,
            limit,
            single_pick,
            ..
        } = positive_plan.mode
        else {
            panic!("expected HeaderFields plan for core header-only Fields");
        };
        assert!(!sql.contains("timeline_payloads"), "{sql}");
        assert_eq!(seek, Some((0, 3)));
        assert_eq!(limit, 5);
        assert!(!single_pick);
        assert!(
            sql.contains("EXISTS (SELECT 1 FROM timeline_events i"),
            "{sql}"
        );
        assert!(sql.ends_with("ORDER BY e.sequence ASC"), "{sql}");
        assert_eq!(max_placeholder(&sql), positive_plan.params.len() + 4);

        let positive_events_spec = QuerySpec {
            filter: Some(positive_filter),
            select: QuerySelect::Events,
            group_by: vec![],
            pick: None,
            order_by: vec![],
        };
        let events_binding = scope.query_binding(&positive_events_spec).unwrap();
        let positive_events_plan = Plan::build(
            &scope,
            &positive_events_spec,
            Some(&QueryPage {
                limit: NonZeroU64::new(5).unwrap(),
                after: Some(dim_agent_runtime::QueryCursor {
                    binding: events_binding,
                    keys: vec![
                        QueryValue::Value { value: json!(0) },
                        QueryValue::Value { value: json!(3) },
                    ],
                }),
            }),
        )
        .unwrap();
        let PlanMode::Records {
            sql,
            seek,
            residual_filter,
            ..
        } = positive_events_plan.mode
        else {
            panic!("expected Records plan for QuerySelect::Events");
        };
        assert!(residual_filter.is_none(), "{residual_filter:?}");
        assert_eq!(seek, Some((0, 3)));
        assert!(sql.ends_with("ORDER BY e.sequence ASC LIMIT 6"), "{sql}");
        assert_eq!(max_placeholder(&sql), positive_events_plan.params.len() + 4);

        let repeated_id_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: None,
                select: QuerySelect::Fields {
                    fields: vec!["id".into(); 832],
                },
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            Some(&QueryPage {
                limit: NonZeroU64::new(1).unwrap(),
                after: None,
            }),
        )
        .unwrap();
        let PlanMode::HeaderFields { sql, slots, .. } = repeated_id_plan.mode else {
            panic!("expected HeaderFields plan for repeated header fields");
        };
        assert_eq!(slots.len(), 832);
        assert!(
            sql.starts_with("SELECT e.sequence,e.uuid_id,e.event_id FROM timeline_events e"),
            "repeated fields must deduplicate physical SQL columns: {sql}"
        );
        assert_eq!(max_placeholder(&sql), repeated_id_plan.params.len() + 4);

        let non_core_data_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: None,
                select: QuerySelect::Fields {
                    fields: vec!["id".into(), "data.task_id".into()],
                },
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            Some(&QueryPage {
                limit: NonZeroU64::new(5).unwrap(),
                after: None,
            }),
        )
        .unwrap();
        assert!(
            matches!(non_core_data_plan.mode, PlanMode::Records { .. }),
            "unconstrained data.* field projection must stay on Records for Extension numeric parity"
        );

        let core_numeric_and_context_eq = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(QueryFilter::And {
                    conditions: vec![
                        eq_val("kind", json!("input/message")),
                        QueryFilter::Exists {
                            condition: Box::new(QueryFilter::And {
                                conditions: vec![
                                    eq_val("kind", json!("input/message")),
                                    eq_outer("position.sequence", "position.sequence"),
                                    eq_outer("context.render", "context.render"),
                                ],
                            }),
                        },
                    ],
                }),
                select: QuerySelect::Count,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            None,
        )
        .unwrap();
        let PlanMode::Count { sql } = core_numeric_and_context_eq.mode else {
            panic!("expected Count fast path for core sequence/context Eq correlation");
        };
        assert!(sql.contains("i.sequence = e.sequence"), "{sql}");
        assert!(sql.contains("i.context_render = e.context_render"), "{sql}");
        assert_eq!(
            max_placeholder(&sql),
            core_numeric_and_context_eq.params.len() + 4
        );

        let ext_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(QueryFilter::And {
                    conditions: vec![
                        eq_val("kind", json!("custom/start")),
                        QueryFilter::Exists {
                            condition: Box::new(QueryFilter::And {
                                conditions: vec![
                                    eq_val("kind", json!("custom/end")),
                                    eq_outer("data.task_id", "data.task_id"),
                                ],
                            }),
                        },
                    ],
                }),
                select: QuerySelect::Count,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            None,
        )
        .unwrap();
        let PlanMode::Records {
            sql,
            residual_filter,
            ..
        } = ext_plan.mode
        else {
            panic!("extension bytea correlation must not push down as exact SQL");
        };
        assert!(!sql.contains("i.task_id"), "{sql}");
        assert!(residual_filter.is_some());
        assert_eq!(max_placeholder(&sql), ext_plan.params.len() + 4);
    }

    #[test]
    fn mixed_and_keeps_seek_without_loading_anti_join_inner_rows_and_narrows_text_candidates() {
        let scope = test_scope(vec![stored_segment("main", 50)]);
        let eq_val = |path: &str, value: Value| QueryFilter::Compare {
            left: QueryOperand::Field { path: path.into() },
            comparison: QueryComparison::Eq,
            right: QueryOperand::Value { value },
        };
        let eq_outer = |inner: &str, outer: &str| QueryFilter::Compare {
            left: QueryOperand::Field { path: inner.into() },
            comparison: QueryComparison::Eq,
            right: QueryOperand::Outer { path: outer.into() },
        };

        let mixed_spec = QuerySpec {
            filter: Some(QueryFilter::And {
                conditions: vec![
                    eq_val("kind", json!("input/message")),
                    eq_val("data.mode", json!("queue")),
                    QueryFilter::Not {
                        condition: Box::new(QueryFilter::Exists {
                            condition: Box::new(QueryFilter::And {
                                conditions: vec![
                                    QueryFilter::In {
                                        value: QueryOperand::Field {
                                            path: "kind".into(),
                                        },
                                        values: vec![
                                            json!("input/consumed"),
                                            json!("input/deleted"),
                                        ],
                                    },
                                    eq_outer("data.input_id", "id"),
                                ],
                            }),
                        }),
                    },
                ],
            }),
            select: QuerySelect::Fields {
                fields: vec!["id".into()],
            },
            group_by: vec![],
            pick: None,
            order_by: vec![],
        };
        let binding = scope.query_binding(&mixed_spec).unwrap();
        let mixed_plan = Plan::build(
            &scope,
            &mixed_spec,
            Some(&QueryPage {
                limit: NonZeroU64::new(10).unwrap(),
                after: Some(dim_agent_runtime::QueryCursor {
                    binding,
                    keys: vec![
                        QueryValue::Value { value: json!(0) },
                        QueryValue::Value { value: json!(4) },
                    ],
                }),
            }),
        )
        .unwrap();
        let PlanMode::Records {
            sql,
            seek,
            residual_filter,
            ..
        } = mixed_plan.mode
        else {
            panic!("expected Records plan");
        };
        assert_eq!(seek, Some((0, 4)));
        assert!(
            sql.contains("EXISTS (SELECT 1 FROM timeline_events i"),
            "{sql}"
        );
        assert!(
            !sql.contains(" OR ("),
            "inner rows must not be unioned: {sql}"
        );
        assert_eq!(residual_filter, Some(eq_val("data.mode", json!("queue"))));
        assert_eq!(max_placeholder(&sql), mixed_plan.params.len() + 4);

        let recall_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(QueryFilter::Or {
                    conditions: vec![
                        QueryFilter::And {
                            conditions: vec![
                                eq_val("kind", json!("input/consumed")),
                                QueryFilter::Exists {
                                    condition: Box::new(QueryFilter::And {
                                        conditions: vec![
                                            eq_val("kind", json!("input/message")),
                                            eq_outer("id", "data.input_id"),
                                            QueryFilter::TextCandidate {
                                                field: "data".into(),
                                                partition_by: vec![],
                                                terms: vec!["needle".into()],
                                            },
                                        ],
                                    }),
                                },
                            ],
                        },
                        QueryFilter::And {
                            conditions: vec![
                                eq_val("kind", json!("step/model-start")),
                                QueryFilter::Exists {
                                    condition: Box::new(QueryFilter::And {
                                        conditions: vec![
                                            eq_val("kind", json!("step/text")),
                                            eq_outer("data.request_id", "data.request_id"),
                                            QueryFilter::TextCandidate {
                                                field: "data.delta".into(),
                                                partition_by: vec![
                                                    "kind".into(),
                                                    "data.request_id".into(),
                                                ],
                                                terms: vec!["needle".into()],
                                            },
                                        ],
                                    }),
                                },
                            ],
                        },
                    ],
                }),
                select: QuerySelect::Fields {
                    fields: vec!["id".into()],
                },
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            Some(&QueryPage {
                limit: NonZeroU64::new(10).unwrap(),
                after: None,
            }),
        )
        .unwrap();
        let PlanMode::Records { sql, .. } = recall_plan.mode else {
            panic!("expected Records plan");
        };
        assert!(!sql.contains(" OR TRUE"), "{sql}");
        assert!(
            sql.contains("JOIN timeline_payloads ip"),
            "non-exact EXISTS with TextCandidate should filter outer input/consumed: {sql}"
        );
        assert!(sql.contains("e.request_id IS NOT NULL"), "{sql}");
        assert!(sql.contains("convert_from(p.body,'UTF8')"), "{sql}");
        assert_eq!(max_placeholder(&sql), recall_plan.params.len() + 4);

        let scoped_text_filter = QueryFilter::And {
            conditions: vec![
                eq_val("data.request_id", json!("req-1")),
                QueryFilter::TextCandidate {
                    field: "data.delta".into(),
                    partition_by: vec!["kind".into(), "data.request_id".into()],
                    terms: vec!["needle".into()],
                },
            ],
        };
        let scoped_text_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(scoped_text_filter.clone()),
                select: QuerySelect::Fields {
                    fields: vec!["id".into()],
                },
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            Some(&QueryPage {
                limit: NonZeroU64::new(10).unwrap(),
                after: None,
            }),
        )
        .unwrap();
        let PlanMode::Records {
            sql,
            residual_filter,
            ..
        } = scoped_text_plan.mode
        else {
            panic!("expected Records plan");
        };
        assert_eq!(residual_filter, Some(scoped_text_filter));
        assert_eq!(max_placeholder(&sql), scoped_text_plan.params.len() + 4);

        let nested_root_filter = QueryFilter::And {
            conditions: vec![
                eq_val("kind", json!("input/consumed")),
                QueryFilter::Exists {
                    condition: Box::new(QueryFilter::And {
                        conditions: vec![
                            eq_val("kind", json!("approval/request")),
                            QueryFilter::Exists {
                                condition: Box::new(QueryFilter::And {
                                    conditions: vec![
                                        eq_val("kind", json!("input/message")),
                                        QueryFilter::Compare {
                                            left: QueryOperand::Field { path: "id".into() },
                                            comparison: QueryComparison::Eq,
                                            right: QueryOperand::Root {
                                                path: "data.input_id".into(),
                                            },
                                        },
                                    ],
                                }),
                            },
                        ],
                    }),
                },
            ],
        };
        let nested_root_plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(nested_root_filter.clone()),
                select: QuerySelect::Count,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            None,
        )
        .unwrap();
        let PlanMode::Records {
            sql,
            residual_filter,
            ..
        } = nested_root_plan.mode
        else {
            panic!("nested Exists with Root must stay in Records");
        };
        assert!(
            !sql.contains("e.input_id"),
            "candidate collection must not bind Root to the intermediate candidate alias: {sql}"
        );
        assert_eq!(residual_filter, Some(nested_root_filter));
        assert_eq!(max_placeholder(&sql), nested_root_plan.params.len() + 4);
    }
}
