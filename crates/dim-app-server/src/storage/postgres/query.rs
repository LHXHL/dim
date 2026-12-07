use super::{
    PostgresStorage, db_error,
    timeline::{RECORDS, encode_id, integer, numeric_literal, records},
};
use crate::storage::query::request_content_field;
use dim_agent_runtime::{
    AgentError, QueryComparison, QueryFilter, QueryOperand, QueryOrderKey, QueryOutput, QueryPage,
    QueryPick, QueryResult, QuerySelect, QuerySpec, QueryValue, Result, TimelineQueryDirection,
    TimelineReadScope, evaluate_timeline_query,
};
use serde_json::Value;
use tokio_postgres::types::ToSql;

// Each clause is necessary for a result. `exact` additionally permits bounding
// a position-ordered page in SQL. All external values are bound parameters.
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

    fn correlated_comparison(
        &self,
        alias: &str,
        inner_path: &str,
        op: QueryComparison,
        outer: &str,
        outer_path: &str,
    ) -> Predicate {
        let cmp = sql_cmp(op);
        let eq_or_ne = matches!(op, QueryComparison::Eq | QueryComparison::Ne);
        match (inner_path, outer_path) {
            ("id", "id") if eq_or_ne => Predicate::exact(format!(
                "({alias}.event_id,{alias}.uuid_id) {cmp} ({outer}.event_id,{outer}.uuid_id)"
            )),
            (inner, "id") if eq_or_ne => {
                let Some(col) = bytea_column(inner) else {
                    return Predicate::all(false);
                };
                Predicate::exact(format!(
                    "{alias}.{col} {cmp} (CASE WHEN {outer}.uuid_id THEN convert_to((encode({outer}.event_id,'hex')::uuid)::text,'UTF8') ELSE {outer}.event_id END)"
                ))
            }
            (inner, "parent_call_id") if eq_or_ne => {
                let Some(col) = bytea_column(inner) else {
                    return Predicate::all(false);
                };
                Predicate::exact(format!("{alias}.{col} {cmp} {outer}.parent_call_id"))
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
            (inner, "kind" | "position.branch_id") if eq_or_ne => {
                let Some(col) = bytea_column(inner) else {
                    return Predicate::all(false);
                };
                let oc = if outer_path == "kind" {
                    "kind"
                } else {
                    "branch_id"
                };
                Predicate::exact(format!(
                    "{alias}.{col} {cmp} convert_to({outer}.{oc},'UTF8')"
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
            _ => Predicate::all(false),
        }
    }

    fn filter(&mut self, alias: &str, outer: Option<&str>, f: &QueryFilter) -> Predicate {
        match f {
            QueryFilter::Present {
                value: QueryOperand::Field { path },
            } if path == "data" => Predicate::exact("TRUE".into()),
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
            } if outer.is_some() => {
                self.correlated_comparison(alias, path, *comparison, outer.unwrap(), other)
            }
            QueryFilter::Compare {
                left: QueryOperand::Outer { path: other } | QueryOperand::Root { path: other },
                comparison,
                right: QueryOperand::Field { path },
            } if outer.is_some() => self.correlated_comparison(
                alias,
                path,
                flip_cmp(*comparison),
                outer.unwrap(),
                other,
            ),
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
            QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
                let terms = conditions
                    .iter()
                    .map(|f| self.filter(alias, outer, f))
                    .collect();
                combine(terms, matches!(f, QueryFilter::And { .. }))
            }
            QueryFilter::Not { condition } => {
                let before = self.params.len();
                let inner = self.filter(alias, outer, condition);
                if inner.exact {
                    // Missing or differently typed fields yield SQL NULL and a query non-match.
                    Predicate::exact(format!("({}) IS NOT TRUE", inner.sql))
                } else {
                    self.params.truncate(before);
                    Predicate::all(false)
                }
            }
            QueryFilter::Exists { condition } if outer.is_none() => {
                let Some(scope) = self.exists_scope else {
                    return Predicate::all(false);
                };
                let before = self.params.len();
                let mut ranges = Vec::new();
                for segment in &scope.segments {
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
                let inner = self.filter("i", Some(alias), condition);
                if inner.exact {
                    Predicate::exact(format!(
                        "EXISTS (SELECT 1 FROM timeline_events i WHERE i.session_id=$1 AND ({}) AND {})",
                        ranges.join(" OR "),
                        inner.sql
                    ))
                } else {
                    self.params.truncate(before);
                    Predicate::all(false)
                }
            }
            _ => Predicate::all(false),
        }
    }

    // Each relation ranges over every visible segment independently of the outer cursor.
    // Only literal predicates on the inner record can narrow this input. Nested relations
    // contribute their own candidates, and the evaluator still resolves correlated operands.
    fn relation_inputs(&mut self, filter: &QueryFilter, inputs: &mut Vec<Predicate>) {
        match filter {
            QueryFilter::Exists { condition } => {
                inputs.push(self.filter("e", None, condition));
                self.relation_inputs(condition, inputs);
            }
            QueryFilter::TextCandidate { partition_by, .. } if !partition_by.is_empty() => {
                // Other events in the partition can supply text even when outside the outer page.
                inputs.push(Predicate::all(false));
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
    if parts.is_empty() {
        return Predicate::exact(if and { "TRUE" } else { "FALSE" }.into());
    }
    let exact = parts.iter().all(|p| p.exact);
    let sql = parts
        .into_iter()
        .map(|p| p.sql)
        .collect::<Vec<_>>()
        .join(if and { " AND " } else { " OR " });
    Predicate {
        sql: format!("({sql})"),
        exact,
    }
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
fn needs_request(query: &QuerySpec) -> bool {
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
        || query.filter.as_ref().is_some_and(content_filter)
}

enum PlanMode {
    Exists {
        sql: String,
    },
    Count {
        sql: String,
    },
    Records {
        sql: String,
        ordered: Option<bool>,
        seek: Option<(usize, u64)>,
        reverse_rows: bool,
    },
}

struct Plan {
    mode: PlanMode,
    params: Vec<Box<dyn ToSql + Sync + Send>>,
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
        if let Some(condition) = &query.filter {
            filter = bindings.filter("e", None, condition);
            if !filter.exact {
                bindings.relation_inputs(condition, &mut inputs);
            }
        }
        let correlated = !inputs.is_empty();
        if correlated {
            inputs.push(filter);
            filter = combine(inputs, false);
        }
        let scope_sql = "e.session_id=$1 AND e.branch_id=$2 AND e.sequence BETWEEN $3 AND $4";

        if !correlated && filter.exact && all_tails_empty {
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
        let newest_source = matches!(query.order_by.as_slice(), [first, then]
            if matches!(&first.key, QueryOrderKey::Field { path } if path == "data.current.at.sequence")
                && first.direction == TimelineQueryDirection::Descending
                && then.key == QueryOrderKey::Position && then.direction == first.direction);
        let (sql, reverse_rows) = if newest_source
            && page.is_some_and(|p| p.after.is_none())
            && let Some(limit) = limit
        {
            // Per-segment top-k is sufficient for the global page. A plugin can store this path with
            // another JSON type, so let the evaluator rank every candidate without a numeric value.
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
        PlanMode::Records {
            sql,
            ordered,
            seek,
            reverse_rows,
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
                needs_request(query),
                false,
            )
            .await?;
            tx.commit().await.map_err(db_error)?;
            evaluate_timeline_query(
                &stored.iter().map(Vec::as_slice).collect::<Vec<_>>(),
                scope,
                query,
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
        let plan = Plan::build(
            &scope,
            &QuerySpec {
                filter: Some(QueryFilter::Exists {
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
