use super::{
    PostgresStorage, db_error,
    timeline::{RECORDS, encode_id, integer, numeric_literal, record},
};
use dim_agent_runtime::{
    AgentError, QueryComparison, QueryFilter, QueryOperand, QueryOrderKey, QueryPage, QueryResult,
    QuerySelect, QuerySpec, QueryValue, Result, TimelineQueryDirection, TimelineReadScope,
    evaluate_timeline_query,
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
struct Bindings(Vec<Box<dyn ToSql + Sync + Send>>);
impl Bindings {
    fn add<T: ToSql + Sync + Send + 'static>(&mut self, value: T) -> String {
        self.0.push(Box::new(value));
        format!("${}", self.0.len() + 4)
    }
    fn comparison(&mut self, path: &str, op: QueryComparison, value: &Value) -> Predicate {
        let cmp = match op {
            QueryComparison::Eq => "=",
            QueryComparison::Ne => "<>",
            QueryComparison::Lt => "<",
            QueryComparison::Le => "<=",
            QueryComparison::Gt => ">",
            QueryComparison::Ge => ">=",
        };
        let (col, param) = match (path, value) {
            ("id", Value::String(id))
                if matches!(op, QueryComparison::Eq | QueryComparison::Ne) =>
            {
                let (uuid, id) = encode_id(id);
                let id = self.add(id);
                let uuid = self.add(uuid);
                let comparison = if op == QueryComparison::Eq { "=" } else { "<>" };
                return Predicate::exact(format!(
                    "(e.event_id,e.uuid_id) {comparison} ({id},{uuid})"
                ));
            }
            ("kind" | "position.branch_id", Value::String(s)) if !s.contains('\0') => (
                if path == "kind" {
                    "e.kind COLLATE \"C\""
                } else {
                    "e.branch_id COLLATE \"C\""
                },
                self.add(s.clone()),
            ),
            ("position.sequence" | "create_at", Value::Number(n)) if n.as_i64().is_some() => (
                if path == "position.sequence" {
                    "e.sequence"
                } else {
                    "e.created_at"
                },
                self.add(n.as_i64().unwrap()),
            ),
            ("context.state" | "context.render", Value::Bool(b)) => (
                if path == "context.state" {
                    "e.context_state"
                } else {
                    "e.context_render"
                },
                self.add(*b),
            ),
            ("data.current.at.branch" | "data.current.at.sequence", Value::Number(n)) => (
                if path == "data.current.at.branch" {
                    "e.source_branch"
                } else {
                    "e.source_sequence"
                },
                format!("{}::text::numeric", self.add(numeric_literal(n))),
            ),
            (path, Value::String(s)) => {
                let column = match path {
                    "parent_call_id" => "e.parent_call_id",
                    "data.request_id" => "e.request_id",
                    "data.turn_id" => "e.turn_id",
                    "data.call_id" => "e.call_id",
                    "data.call.id" => "e.nested_call_id",
                    "data.input_id" => "e.input_id",
                    "data.submission_id" => "e.submission_id",
                    "data.task_id" => "e.task_id",
                    "data.op_event_id" => "e.op_event_id",
                    "data.call_event_id" => "e.call_event_id",
                    "data.approval_id" => "e.approval_id",
                    "data.request_event_id" => "e.request_event_id",
                    "data.source.call_id" => "e.source_call_id",
                    "data.source.operation_id" => "e.source_operation_id",
                    "data.source.request_id" => "e.source_request_id",
                    "data.epoch" => "e.epoch",
                    _ => return Predicate::all(false),
                };
                (column, self.add(s.as_bytes().to_vec()))
            }
            _ => return Predicate::all(false),
        };
        Predicate::exact(format!("{col} {cmp} {param}"))
    }
    fn filter(&mut self, f: &QueryFilter) -> Predicate {
        match f {
            QueryFilter::Compare {
                left: QueryOperand::Field { path },
                comparison,
                right: QueryOperand::Value { value },
            } => self.comparison(path, *comparison, value),
            QueryFilter::In {
                value: QueryOperand::Field { path },
                values,
            } => {
                let terms: Vec<_> = values
                    .iter()
                    .map(|v| self.comparison(path, QueryComparison::Eq, v))
                    .collect();
                combine(terms, false)
            }
            QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
                let terms = conditions.iter().map(|f| self.filter(f)).collect();
                combine(terms, matches!(f, QueryFilter::And { .. }))
            }
            QueryFilter::Not { condition } => {
                let before = self.0.len();
                let inner = self.filter(condition);
                if inner.exact {
                    // Missing or differently typed fields yield SQL NULL and a query non-match.
                    Predicate::exact(format!("({}) IS NOT TRUE", inner.sql))
                } else {
                    self.0.truncate(before);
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
                inputs.push(self.filter(condition));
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
pub(super) async fn execute(
    db: &PostgresStorage,
    scope: &TimelineReadScope,
    query: &QuerySpec,
    page: Option<&QueryPage>,
) -> Result<QueryResult> {
    query.validate(page)?;
    let mut bindings = Bindings(Vec::new());
    let mut inputs = Vec::new();
    let mut filter = Predicate::all(true);
    if let Some(condition) = &query.filter {
        filter = bindings.filter(condition);
        bindings.relation_inputs(condition, &mut inputs);
    }
    let correlated = !inputs.is_empty();
    if correlated {
        inputs.push(filter);
        filter = combine(inputs, false);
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
    let scope_sql = "e.session_id=$1 AND e.branch_id=$2 AND e.sequence BETWEEN $3 AND $4";
    let newest_source = matches!(query.order_by.as_slice(), [first, then]
        if matches!(&first.key, QueryOrderKey::Field { path } if path == "data.current.at.sequence")
            && first.direction == TimelineQueryDirection::Descending
            && then.key == QueryOrderKey::Position && then.direction == first.direction);
    let sql = if newest_source
        && page.is_some_and(|p| p.after.is_none())
        && let Some(limit) = limit
    {
        // Per-segment top-k is sufficient for the global page. A plugin can store this path with
        // another JSON type, so let the evaluator rank every candidate without a numeric value.
        format!("WITH candidates AS NOT MATERIALIZED (
            SELECT e.sequence,e.source_sequence FROM timeline_events e WHERE {scope_sql} AND {filter})
            {RECORDS} WHERE {scope_sql} AND e.sequence IN (
                SELECT sequence FROM candidates WHERE source_sequence IS NULL UNION ALL
                (SELECT sequence FROM candidates WHERE source_sequence IS NOT NULL
                 ORDER BY source_sequence DESC,sequence DESC LIMIT {limit})) ORDER BY e.sequence", filter=filter.sql)
    } else {
        let direction = if ordered == Some(false) {
            "DESC"
        } else {
            "ASC"
        };
        let bound = limit
            .filter(|_| ordered.is_some())
            .map(|k| format!(" LIMIT {k}"))
            .unwrap_or_default();
        format!(
            "{RECORDS} WHERE {scope_sql} AND {filter} ORDER BY e.sequence {direction}{bound}",
            filter = filter.sql
        )
    };
    let mut client = db.client().await?;
    let tx = client
        .build_transaction()
        .read_only(true)
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .start()
        .await
        .map_err(db_error)?;
    let mut stored = Vec::with_capacity(scope.segments.len());
    for (ordinal, segment) in scope.segments.iter().enumerate() {
        let mut high = segment.stored_through.min(segment.through);
        let mut low = segment.from;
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
        let mut records = Vec::new();
        if high > 0 && high >= low {
            let low = integer(low)?;
            let high = integer(high)?;
            let mut params: Vec<&(dyn ToSql + Sync)> =
                vec![&scope.key.session_id, &segment.branch_id, &low, &high];
            params.extend(bindings.0.iter().map(|p| p.as_ref() as &(dyn ToSql + Sync)));
            for row in tx.query(&sql, &params).await.map_err(db_error)? {
                records.push(record(&row)?);
            }
            if ordered == Some(false) {
                records.reverse();
            }
        }
        stored.push(records);
    }
    tx.commit().await.map_err(db_error)?;
    evaluate_timeline_query(
        &stored.iter().map(Vec::as_slice).collect::<Vec<_>>(),
        scope,
        query,
        page,
    )
}
