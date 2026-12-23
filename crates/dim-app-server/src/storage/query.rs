use super::{
    codec::{Reader, WireEvent},
    compact::{encode_event_id, encode_tagged_id},
    sqlite::error,
    timeline::read_sequence,
};
use dim_agent_runtime::{
    AgentError, QueryComparison, QueryCursor, QueryEvent, QueryFilter, QueryOperand, QueryOrderKey,
    QueryOutput, QueryPage, QueryPick, QueryResult, QueryRow, QuerySelect, QuerySpec, QueryValue,
    Result, TimelineQueryDirection, TimelineReadScope, event_property, event_property_present,
};
use dim_agent_types::TimelinePosition;
use rusqlite::{
    Connection, functions::FunctionFlags, params, params_from_iter, types::Value as SqlValue,
};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

#[cfg(feature = "testing")]
#[derive(Debug, Clone, serde::Serialize)]
pub struct QueryStatementStats {
    pub stage: &'static str,
    pub plan: Vec<String>,
    pub parameters: usize,
    pub rows: usize,
    pub full_scan_steps: i32,
    pub vm_steps: i32,
    pub sorts: i32,
    pub automatic_index_rows: i32,
    pub sqlite_bytes: i64,
    pub sqlite_peak_bytes: i64,
}

#[cfg(feature = "testing")]
pub fn sqlite_memory(reset_peak: bool) -> (i64, i64) {
    let (mut current, mut peak) = (0, 0);
    // SAFETY: both output pointers remain valid for the duration of the call.
    let result = unsafe {
        rusqlite::ffi::sqlite3_status64(
            rusqlite::ffi::SQLITE_STATUS_MEMORY_USED,
            &mut current,
            &mut peak,
            i32::from(reset_peak),
        )
    };
    assert_eq!(result, rusqlite::ffi::SQLITE_OK);
    (current, peak)
}

#[cfg(feature = "testing")]
pub(super) type Statistics = std::sync::Mutex<Option<Vec<QueryStatementStats>>>;

#[cfg(feature = "testing")]
pub(super) fn record_statement(
    statistics: &Statistics,
    connection: &Connection,
    statement: &rusqlite::Statement<'_>,
    sql: &str,
    parameters: &[SqlValue],
    stage: &'static str,
) -> Result<()> {
    record_statement_with_rows(statistics, connection, statement, sql, parameters, 0, stage)
}

#[cfg(feature = "testing")]
fn record_statement_with_rows(
    statistics: &Statistics,
    connection: &Connection,
    statement: &rusqlite::Statement<'_>,
    sql: &str,
    parameters: &[SqlValue],
    rows: usize,
    stage: &'static str,
) -> Result<()> {
    use rusqlite::StatementStatus;
    let mut statistics = statistics.lock().unwrap();
    let Some(statistics) = statistics.as_mut() else {
        return Ok(());
    };
    let (sqlite_bytes, sqlite_peak_bytes) = sqlite_memory(false);
    let plan = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .map_err(error)?
        .query_map(params_from_iter(parameters), |row| row.get(3))
        .map_err(error)?
        .collect::<rusqlite::Result<Vec<String>>>()
        .map_err(error)?;
    statistics.push(QueryStatementStats {
        stage,
        plan,
        parameters: parameters.len(),
        rows,
        full_scan_steps: statement.get_status(StatementStatus::FullscanStep),
        vm_steps: statement.get_status(StatementStatus::VmStep),
        sorts: statement.get_status(StatementStatus::Sort),
        automatic_index_rows: statement.get_status(StatementStatus::AutoIndex),
        sqlite_bytes,
        sqlite_peak_bytes,
    });
    Ok(())
}

fn balanced(mut parts: Vec<String>, operator: &str) -> String {
    if parts.is_empty() {
        return "0".into();
    }
    while parts.len() > 1 {
        let mut next = Vec::with_capacity(parts.len().div_ceil(2));
        let mut iter = parts.into_iter();
        while let Some(left) = iter.next() {
            next.push(match iter.next() {
                Some(right) => format!("({left}{operator}{right})"),
                None => left,
            });
        }
        parts = next;
    }
    format!("({})", parts.remove(0))
}

fn match_key(value: &Value) -> Option<Vec<u8>> {
    let value = QueryValue::Value {
        value: value.clone(),
    };
    matches!(value.scalar_kind(), Some(1..=4))
        .then(|| value.scalar_key().ok())
        .flatten()
}

const PHYSICAL_MEMBERS: usize = 1000;

fn property(text: Option<String>) -> rusqlite::Result<QueryValue> {
    text.map_or(Ok(QueryValue::Missing), |text| {
        serde_json::from_str(&text)
            .map(|value| QueryValue::Value { value })
            .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))
    })
}

pub(super) fn register(connection: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    connection
        .create_scalar_function("query_characters", 1, flags, |ctx| {
            Ok(match property(ctx.get(0)?)? {
                QueryValue::Value {
                    value: Value::String(text),
                } => text.chars().count() as i64,
                _ => 0,
            })
        })
        .map_err(error)?;
    for (name, prefix) in [("query_prefix", true), ("query_contains", false)] {
        connection
            .create_scalar_function(name, 2, flags, move |ctx| {
                let QueryValue::Value {
                    value: Value::String(value),
                } = property(ctx.get(0)?)?
                else {
                    return Ok(false);
                };
                let text: String = ctx.get(1)?;
                Ok(if prefix {
                    value.starts_with(&text)
                } else {
                    value.contains(&text)
                })
            })
            .map_err(error)?;
    }
    connection
        .create_scalar_function("query_scalar_key", 1, flags, |ctx| {
            property(ctx.get(0)?)?
                .scalar_key()
                .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))
        })
        .map_err(error)?;
    connection
        .create_scalar_function("query_match_key", 1, flags, |ctx| {
            let value = property(ctx.get(0)?)?;
            matches!(value.scalar_kind(), Some(1..=4))
                .then(|| value.scalar_key())
                .transpose()
                .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))
        })
        .map_err(error)?;
    connection
        .create_scalar_function("query_concat", -1, flags, |ctx| {
            let mut text = String::new();
            for index in 0..ctx.len() {
                let QueryValue::Value {
                    value: Value::String(value),
                } = property(ctx.get(index)?)?
                else {
                    return Ok(None::<String>);
                };
                text.push_str(&value);
            }
            Ok(Some(serde_json::to_string(&text).expect("string JSON")))
        })
        .map_err(error)?;
    connection
        .create_scalar_function("query_compare", 3, flags, |ctx| {
            let comparison = match ctx.get::<i64>(2)? {
                0 => QueryComparison::Eq,
                1 => QueryComparison::Ne,
                2 => QueryComparison::Lt,
                3 => QueryComparison::Le,
                4 => QueryComparison::Gt,
                5 => QueryComparison::Ge,
                _ => {
                    return Err(rusqlite::Error::UserFunctionError(
                        "invalid comparison".into(),
                    ));
                }
            };
            Ok(comparison.matches(&property(ctx.get(0)?)?, &property(ctx.get(1)?)?))
        })
        .map_err(error)
}

#[derive(Default)]
struct Requirement {
    value: bool,
    join: bool,
}

struct Compiler<'a> {
    fields: Vec<(&'a str, Requirement)>,
    parameters: Vec<SqlValue>,
    alias: usize,
    position_after: Option<(u64, u64, bool)>,
    relation_scope: bool,
    candidate_limit: Option<(u64, bool)>,
    inline_text: Vec<(&'a QueryFilter, String)>,
    text_candidates: Vec<(&'a QueryFilter, Option<String>)>,
    prefixes: Vec<&'a QueryFilter>,
    direct_relations: bool,
    expand_outputs: bool,
    physical_candidates: Option<String>,
    physical_ids: Option<Vec<String>>,
    physical_kinds: Option<&'a [Value]>,
    candidate_index: &'static str,
    candidate_field_order: Option<bool>,
    resolved_relations: Vec<(&'a QueryFilter, String)>,
}

fn kind_values(filter: &QueryFilter) -> Option<&[Value]> {
    match filter {
        QueryFilter::In {
            value: QueryOperand::Field { path },
            values,
        } if path == "kind" => Some(values),
        QueryFilter::Compare {
            left: QueryOperand::Field { path },
            comparison: QueryComparison::Eq,
            right: QueryOperand::Value { value },
        } if path == "kind" => Some(std::slice::from_ref(value)),
        QueryFilter::And { conditions } => conditions.iter().find_map(kind_values),
        _ => None,
    }
}

fn prefix_filters<'a>(filter: &'a QueryFilter, prefixes: &mut Vec<&'a QueryFilter>) {
    match filter {
        QueryFilter::Prefix {
            value: QueryOperand::Field { path },
            ..
        } if !references(path) => {
            if !prefixes.contains(&filter) {
                prefixes.push(filter);
            }
        }
        QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
            for condition in conditions {
                prefix_filters(condition, prefixes);
            }
        }
        QueryFilter::Not { condition }
        | QueryFilter::Exists { condition }
        | QueryFilter::Any { condition, .. } => prefix_filters(condition, prefixes),
        _ => {}
    }
}

fn has_present_field(filter: &QueryFilter, field: &str) -> bool {
    match filter {
        QueryFilter::Present {
            value: QueryOperand::Field { path },
        } => path == field,
        QueryFilter::And { conditions } => conditions
            .iter()
            .any(|condition| has_present_field(condition, field)),
        _ => false,
    }
}

fn equality_values(filter: &QueryFilter, field: &str) -> Option<Vec<Value>> {
    match filter {
        QueryFilter::Compare {
            left: QueryOperand::Field { path },
            comparison: QueryComparison::Eq,
            right: QueryOperand::Value { value },
        }
        | QueryFilter::Compare {
            right: QueryOperand::Field { path },
            comparison: QueryComparison::Eq,
            left: QueryOperand::Value { value },
        } if path == field => Some(vec![value.clone()]),
        QueryFilter::In {
            value: QueryOperand::Field { path },
            values,
        } if path == field => Some(values.clone()),
        QueryFilter::And { conditions } => conditions
            .iter()
            .find_map(|condition| equality_values(condition, field)),
        QueryFilter::Or { conditions } => conditions
            .iter()
            .map(|condition| equality_values(condition, field))
            .collect::<Option<Vec<_>>>()
            .map(|values| values.into_iter().flatten().collect()),
        _ => None,
    }
}

impl<'a> Compiler<'a> {
    fn new(query: &'a QuerySpec) -> Self {
        let mut fields = BTreeMap::new();
        if let Some(filter) = &query.filter {
            required_filter(filter, &mut fields);
        }
        if let QuerySelect::Characters { field } = &query.select {
            fields
                .entry(field.as_str())
                .or_insert_with(Requirement::default)
                .value = true;
        }
        for field in &query.group_by {
            fields
                .entry(field.as_str())
                .or_insert_with(Requirement::default)
                .value = true;
        }
        for order in &query.order_by {
            if let QueryOrderKey::Field { path } = &order.key {
                fields
                    .entry(path)
                    .or_insert_with(Requirement::default)
                    .value = true;
            }
        }
        let mut prefixes = Vec::new();
        if let Some(filter) = &query.filter {
            prefix_filters(filter, &mut prefixes);
        }
        Self {
            fields: fields.into_iter().collect(),
            parameters: Vec::new(),
            alias: 0,
            position_after: None,
            relation_scope: false,
            candidate_limit: None,
            inline_text: Vec::new(),
            text_candidates: Vec::new(),
            prefixes,
            direct_relations: false,
            expand_outputs: true,
            physical_candidates: None,
            physical_ids: None,
            physical_kinds: query.filter.as_ref().and_then(kind_values),
            candidate_field_order: None,
            candidate_index: if query.filter.as_ref().is_some_and(|filter| {
                kind_values(filter).is_some_and(|kinds| kinds == [Value::String("input/message".into())])
                    && equality_values(filter, "data.submission_id").is_some_and(|values| {
                        !values.is_empty()
                            && values.len() <= PHYSICAL_MEMBERS
                            && values.iter().all(Value::is_string)
                    })
            }) { "timeline_input_submissions" }
            else if query.filter.as_ref().is_some_and(|filter| {
                kind_values(filter).is_some_and(|kinds| kinds == [Value::String("context/scope".into())])
                    && ["data.scope.kind", "data.scope.timeline", "data.scope.id", "data.status"].iter().all(|field| equality_values(filter, field).is_some_and(|values| values.len() == 1 && values[0].is_string()))
            }) { "timeline_events_scopes" }
            else if query.filter.as_ref().is_some_and(|filter| {
                kind_values(filter).is_some_and(|kinds| kinds == [Value::String("context-usage/recovered".into())])
                    && equality_values(filter, "data.epoch").is_some_and(|values| values.len() == 1 && values[0].is_string())
                    && equality_values(filter, "data.current.at.branch").is_some_and(|values| values.len() == 1 && values[0].as_u64().is_some())
                    && query.order_by.first().is_some_and(|order| matches!(&order.key, QueryOrderKey::Field { path } if path == "data.current.at.sequence"))
            }) { "timeline_events_source_positions" }
            else if query.filter.as_ref().is_some_and(|filter| {
                kind_values(filter).is_some_and(|kinds| kinds == [Value::String("stop/interrupt".into())])
                    && equality_values(filter, "data.scope")
                        .is_some_and(|values| values == [Value::String("branch".into())])
            }) { "timeline_events_branch_interrupts" }
            else if let Some(index) = [
                ("data.request_id", "timeline_events_requests"),
                ("data.input_id", "timeline_events_inputs"),
                ("data.turn_id", "timeline_events_turns"),
            ]
            .into_iter()
            .find_map(|(field, index)| {
                query
                    .filter
                    .as_ref()
                    .and_then(|filter| equality_values(filter, field))
                    .filter(|values| {
                        !values.is_empty()
                            && values.len() <= PHYSICAL_MEMBERS
                            && values.iter().all(Value::is_string)
                    })
                    .map(|_| index)
            }) { index }
            else if query
                .filter
                .as_ref()
                .is_some_and(|filter| has_present_field(filter, "data.user"))
            {
                "timeline_events_users"
            }
            else { "timeline_events_by_kind" },
            resolved_relations: Vec::new(),
        }
    }

    fn bind(&mut self, value: impl Into<SqlValue>) -> String {
        self.parameters.push(value.into());
        format!("?{}", self.parameters.len())
    }

    fn column(&self, alias: &str, field: &str) -> String {
        let index = self
            .fields
            .iter()
            .position(|(path, _)| *path == field)
            .expect("query fields are compiled once");
        format!("{alias}.p{index}")
    }

    fn text_candidate(
        &self,
        filter: &QueryFilter,
        row: &str,
        physical: bool,
        indexed_only: bool,
    ) -> String {
        let QueryFilter::TextCandidate { field, .. } = filter else {
            unreachable!()
        };
        if let Some((_, predicate)) = self
            .inline_text
            .iter()
            .find(|(candidate, _)| *candidate == filter)
        {
            let mut predicate = predicate
                .replace(
                    "$branch",
                    &format!("{row}.{}", if physical { "branch_id" } else { "branch" }),
                )
                .replace(
                    "$sequence",
                    &format!("{row}.{}", if physical { "sequence" } else { "seq" }),
                )
                .replace(
                    "$last_sequence",
                    &format!("{row}.{}", if physical { "last_sequence" } else { "seq" }),
                );
            if predicate.contains("$request_id") {
                let req = if physical {
                    format!("{row}.request_id")
                } else {
                    let col = self.column(row, "data.request_id");
                    format!(
                        "compact_encode_tagged(CASE WHEN json_type({col})='text' THEN json_extract({col},'$') END)"
                    )
                };
                predicate = predicate.replace("$request_id", &req);
            }
            let kind = if physical {
                format!("{row}.kind")
            } else {
                format!("json_extract({},'$')", self.column(row, "kind"))
            };
            let unsupported = if field == "data.delta" {
                format!("{kind}<>'step/text'")
            } else {
                format!(
                    "(NOT ({}) OR {kind} IN ('step/text','step/thinking'))",
                    super::text::data_index_sql(&kind)
                )
            };
            return format!("({unsupported} OR ({predicate}))");
        }
        let Some((_, Some(table))) = self
            .text_candidates
            .iter()
            .find(|(candidate, _)| *candidate == filter)
        else {
            return "1".into();
        };
        let kind = if physical {
            format!("{row}.kind")
        } else {
            format!("json_extract({},'$')", self.column(row, "kind"))
        };
        let unsupported = if field == "data.delta" {
            format!("{kind}<>'step/text'")
        } else {
            format!("NOT ({})", super::text::data_index_sql(&kind))
        };
        let selected = if physical {
            format!(
                "EXISTS(SELECT 1 FROM {table} hit WHERE hit.ord=s.ord AND hit.seq={row}.sequence)"
            )
        } else {
            format!(
                "COALESCE((SELECT hit.last_seq FROM {table} hit WHERE hit.ord={row}.ord AND hit.seq<={row}.seq ORDER BY hit.seq DESC LIMIT 1),0)>={row}.seq"
            )
        };
        if indexed_only {
            selected
        } else {
            format!("({unsupported} OR {selected})")
        }
    }

    fn operand(
        &mut self,
        value: &QueryOperand,
        row: &str,
        root: &str,
        outer: Option<&str>,
        element: Option<&str>,
    ) -> String {
        match value {
            QueryOperand::Field { path } => self.column(row, path),
            QueryOperand::Root { path } => self.column(root, path),
            QueryOperand::Concat { parts } => {
                let parts = parts
                    .iter()
                    .map(|part| self.operand(part, row, root, outer, element))
                    .collect::<Vec<_>>();
                format!("query_concat({})", parts.join(","))
            }
            QueryOperand::Outer { path } => {
                self.column(outer.expect("validated outer reference"), path)
            }
            QueryOperand::Element { path } => {
                let path = self.bind(json_path(path));
                format!("({} -> {path})", element.expect("validated array element"))
            }
            QueryOperand::Value { value } => self.bind(value.to_string()),
        }
    }

    fn filter(
        &mut self,
        filter: &QueryFilter,
        row: &str,
        root: &str,
        outer: Option<&str>,
        element: Option<&str>,
    ) -> String {
        match filter {
            QueryFilter::Compare {
                left,
                comparison,
                right,
            } => {
                if *comparison == QueryComparison::Eq
                    && let (
                        QueryOperand::Field { path: inner },
                        QueryOperand::Outer { path: other },
                    )
                    | (
                        QueryOperand::Outer { path: other },
                        QueryOperand::Field { path: inner },
                    ) = (left, right)
                    && !inner.starts_with("element.")
                    && !other.starts_with("element.")
                {
                    let inner = self.column(row, inner).replace(".p", ".k");
                    let other = self
                        .column(outer.expect("validated outer reference"), other)
                        .replace(".p", ".k");
                    return format!("{inner}={other}");
                }
                let left = self.operand(left, row, root, outer, element);
                let right = self.operand(right, row, root, outer, element);
                let op = match comparison {
                    QueryComparison::Eq => 0,
                    QueryComparison::Ne => 1,
                    QueryComparison::Lt => 2,
                    QueryComparison::Le => 3,
                    QueryComparison::Gt => 4,
                    QueryComparison::Ge => 5,
                };
                format!("query_compare({left},{right},{op})")
            }
            QueryFilter::In { value, values } => {
                let value = self.operand(value, row, root, outer, element);
                let keys = values
                    .iter()
                    .filter_map(match_key)
                    .map(|key| self.bind(SqlValue::Blob(key)))
                    .collect::<Vec<_>>();
                if keys.is_empty() {
                    return "0".into();
                }
                let compare = format!("query_match_key({value}) IN ({})", keys.join(","));
                format!("ifnull({compare},0)")
            }
            QueryFilter::Present { value } => {
                format!(
                    "({} IS NOT NULL)",
                    self.operand(value, row, root, outer, element)
                )
            }
            QueryFilter::Prefix { .. } if self.prefixes.contains(&filter) => format!(
                "{row}.t{}",
                self.prefixes
                    .iter()
                    .position(|candidate| *candidate == filter)
                    .unwrap()
            ),
            QueryFilter::Prefix { value, prefix } => {
                let value = self.operand(value, row, root, outer, element);
                let text = self.bind(prefix.clone());
                format!("query_prefix({value},{text})")
            }
            QueryFilter::TextCandidate { .. } => self.text_candidate(filter, row, false, false),
            QueryFilter::Contains { value, text } => {
                let value = self.operand(value, row, root, outer, element);
                let text = self.bind(text.clone());
                format!("query_contains({value},{text})")
            }
            QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
                let and = matches!(filter, QueryFilter::And { .. });
                if conditions.is_empty() {
                    return if and { "1".into() } else { "0".into() };
                }
                let conditions: Vec<_> = conditions
                    .iter()
                    .map(|f| self.filter(f, row, root, outer, element))
                    .collect();
                balanced(conditions, if and { " AND " } else { " OR " })
            }
            QueryFilter::Not { condition } => {
                format!(
                    "NOT ({})",
                    self.filter(condition, row, root, outer, element)
                )
            }
            QueryFilter::Exists { condition } => {
                if let Some((_, expression)) = self
                    .resolved_relations
                    .iter()
                    .find(|(candidate, _)| *candidate == condition.as_ref())
                {
                    let mut expression = expression.clone();
                    for (marker, path, tagged) in [
                        ("$outer_tagged.id$", "id", true),
                        ("$outer_tagged.input_id$", "data.input_id", true),
                        ("$outer_tagged.request_id$", "data.request_id", true),
                        ("$outer_text.request_id$", "data.request_id", false),
                    ] {
                        if expression.contains(marker) {
                            let col = self.column(row, path);
                            let extracted = format!(
                                "CASE WHEN json_type({col})='text' THEN json_extract({col},'$') END"
                            );
                            let value = if tagged {
                                format!("compact_encode_tagged({extracted})")
                            } else {
                                extracted
                            };
                            expression = expression.replace(marker, &value);
                        }
                    }
                    for (index, (path, _)) in self.fields.iter().enumerate() {
                        expression = expression
                            .replace(&format!("$outer.p{index}$"), &self.column(row, path));
                    }
                    return expression;
                }
                self.alias += 1;
                let inner = format!("related{}", self.alias);
                let filter = self.filter(condition, &inner, root, Some(row), None);
                format!("EXISTS (SELECT 1 FROM events {inner} WHERE {filter})")
            }
            QueryFilter::Any { field, condition } => {
                self.alias += 1;
                let alias = format!("element{}", self.alias);
                let array = self.column(row, field);
                let element = format!("({array} -> ('$[' || {alias}.key || ']'))");
                let condition = self.filter(condition, row, root, outer, Some(&element));
                format!(
                    "CASE WHEN json_type({array})='array' THEN EXISTS (SELECT 1 FROM json_each({array}) {alias} WHERE {condition}) ELSE 0 END"
                )
            }
        }
    }

    fn scope(&mut self, scope: &TimelineReadScope, seek: bool) -> String {
        let rows: Vec<_> = scope
            .segments
            .iter()
            .enumerate()
            .map(|(index, segment)| {
                let ordinal = self.bind(index as i64);
                let branch = self.bind(segment.branch_id.clone());
                let mut from = segment.from;
                let mut through = segment.through.min(segment.stored_through);
                if let Some((at, sequence, descending)) = self.position_after.filter(|_| seek) {
                    match (index as u64).cmp(&at) {
                        std::cmp::Ordering::Equal if descending => {
                            through = through.min(sequence.saturating_sub(1))
                        }
                        std::cmp::Ordering::Equal => from = from.max(sequence.saturating_add(1)),
                        std::cmp::Ordering::Less if !descending => through = 0,
                        std::cmp::Ordering::Greater if descending => through = 0,
                        _ => {}
                    }
                }
                let from = self.bind(from.min(i64::MAX as u64) as i64);
                let through = self.bind(through.min(i64::MAX as u64) as i64);
                format!("({ordinal},{branch},{from},{through})")
            })
            .collect();
        if rows.is_empty() {
            "SELECT 0,NULL,1,0 WHERE 0".into()
        } else {
            format!("VALUES {}", rows.join(","))
        }
    }

    fn element_operand(&mut self, value: &QueryOperand, element: &str) -> Option<String> {
        Some(match value {
            QueryOperand::Element { path } => {
                let path = self.bind(json_path(path));
                format!("({element} -> {path})")
            }
            QueryOperand::Value { value } => self.bind(value.to_string()),
            QueryOperand::Outer { path }
                if path == "id"
                    || (path.starts_with("data.") && !references(path) && !path.contains('[')) =>
            {
                let index = self.fields.iter().position(|(field, _)| field == path)?;
                format!("$outer.p{index}$")
            }
            _ => return None,
        })
    }

    fn element_filter(&mut self, filter: &QueryFilter, element: &str) -> Option<String> {
        Some(match filter {
            QueryFilter::Compare {
                left,
                comparison,
                right,
            } => {
                let left = self.element_operand(left, element)?;
                let right = self.element_operand(right, element)?;
                let op = match comparison {
                    QueryComparison::Eq => 0,
                    QueryComparison::Ne => 1,
                    QueryComparison::Lt => 2,
                    QueryComparison::Le => 3,
                    QueryComparison::Gt => 4,
                    QueryComparison::Ge => 5,
                };
                format!("query_compare({left},{right},{op})")
            }
            QueryFilter::Present { value } => {
                format!("({} IS NOT NULL)", self.element_operand(value, element)?)
            }
            QueryFilter::In { value, values } => {
                let value = self.element_operand(value, element)?;
                let tests = values
                    .iter()
                    .map(|candidate| {
                        format!(
                            "query_compare({value},{},0)",
                            self.bind(candidate.to_string())
                        )
                    })
                    .collect::<Vec<_>>();
                if tests.is_empty() {
                    "0".into()
                } else {
                    format!("({})", tests.join(" OR "))
                }
            }
            QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
                let and = matches!(filter, QueryFilter::And { .. });
                let tests = conditions
                    .iter()
                    .map(|condition| self.element_filter(condition, element))
                    .collect::<Option<Vec<_>>>()?;
                if tests.is_empty() {
                    if and { "1".into() } else { "0".into() }
                } else {
                    format!("({})", tests.join(if and { " AND " } else { " OR " }))
                }
            }
            QueryFilter::Not { condition } => {
                format!("NOT ({})", self.element_filter(condition, element)?)
            }
            _ => return None,
        })
    }

    fn physical_outer(&mut self, mut expression: String) -> String {
        for (marker, value) in [
            ("$outer_tagged.id$", "compact_tag_id(e.uuid_id,e.event_id)"),
            ("$outer_tagged.input_id$", "e.input_id"),
            ("$outer_tagged.request_id$", "e.request_id"),
            (
                "$outer_text.request_id$",
                "compact_decode_tagged(e.request_id)",
            ),
        ] {
            if expression.contains(marker) {
                expression = expression.replace(marker, value);
            }
        }
        let fields = self
            .fields
            .iter()
            .map(|(path, _)| *path)
            .collect::<Vec<_>>();
        for (index, field) in fields.into_iter().enumerate() {
            let marker = format!("$outer.p{index}$");
            if !expression.contains(&marker) {
                continue;
            }
            let value = if field == "id" {
                "json_quote(compact_decode_id(e.uuid_id,e.event_id))".to_owned()
            } else {
                let path = self.bind(format!("$.record.event{}", &json_path(field)[1..]));
                format!("(e.body -> {path})")
            };
            expression = expression.replace(&marker, &value);
        }
        expression
    }
    fn physical_relation(
        &mut self,
        condition: &QueryFilter,
        known: Option<&[Value]>,
    ) -> Option<String> {
        if !self.direct_relations {
            return None;
        }
        let QueryFilter::And { conditions } = condition else {
            return None;
        };
        if let Some((at, branches)) = conditions.iter().enumerate().find_map(|(at, filter)| {
            if let QueryFilter::Or { conditions } = filter {
                Some((at, conditions))
            } else {
                None
            }
        }) {
            let mut alternatives = Vec::new();
            for branch in branches {
                let mut branch_conditions = conditions.clone();
                branch_conditions.remove(at);
                match branch {
                    QueryFilter::And { conditions } => branch_conditions.extend(conditions.clone()),
                    condition => branch_conditions.push(condition.clone()),
                }
                alternatives.push(self.physical_relation(
                    &QueryFilter::And {
                        conditions: branch_conditions,
                    },
                    known,
                )?);
            }
            return Some(if alternatives.is_empty() {
                "0".into()
            } else {
                format!("({})", alternatives.join(" OR "))
            });
        }
        let kinds = kind_values(condition)?;
        let join = conditions.iter().find_map(|condition| match condition {
            QueryFilter::Compare {
                left: QueryOperand::Field { path: inner },
                comparison: QueryComparison::Eq,
                right: QueryOperand::Outer { path: outer },
            }
            | QueryFilter::Compare {
                left: QueryOperand::Outer { path: outer },
                comparison: QueryComparison::Eq,
                right: QueryOperand::Field { path: inner },
            } => Some((condition, inner.as_str(), outer.as_str())),
            _ => None,
        })?;
        let non_output = |kinds: &[Value]| {
            kinds.iter().all(|kind| {
                kind.as_str()
                    .is_some_and(|kind| !matches!(kind, "step/text" | "step/thinking"))
            })
        };
        let (join_predicate, index) = match (join.1, join.2) {
            ("id", "data.input_id") if non_output(kinds) => (
                "r.event_id IS NOT NULL AND r.uuid_id=+compact_untag_flag($outer_tagged.input_id$) AND r.event_id=+compact_untag_bytes($outer_tagged.input_id$)",
                " INDEXED BY timeline_events_by_id",
            ),
            ("data.input_id", "id") if known.is_some_and(non_output) => (
                "r.input_id IS NOT NULL AND r.input_id=+($outer_tagged.id$)",
                "",
            ),
            ("data.input_id", "data.input_id") if known.is_some_and(non_output) => (
                "r.input_id IS NOT NULL AND r.input_id=+($outer_tagged.input_id$)",
                " INDEXED BY timeline_events_inputs",
            ),
            ("data.source.request_id", "data.request_id") if non_output(kinds) => (
                "json_extract(r.body,'$.record.event.data.source.request_id')=+($outer_text.request_id$)",
                " INDEXED BY timeline_events_by_kind",
            ),
            ("data.request_id", "data.request_id") => (
                "r.request_id IS NOT NULL AND r.request_id=+($outer_tagged.request_id$)",
                " INDEXED BY timeline_events_requests",
            ),
            _ => return None,
        };
        let mut extra = Vec::new();
        for condition in conditions {
            if condition == join.0 {
                continue;
            }
            if let QueryFilter::Compare {
                left: QueryOperand::Field { path },
                comparison,
                right: QueryOperand::Value { value },
            } = condition
                && path == "position.sequence"
                && non_output(kinds)
            {
                let op = match comparison {
                    QueryComparison::Eq => "=",
                    QueryComparison::Lt => "<",
                    QueryComparison::Le => "<=",
                    QueryComparison::Gt => ">",
                    QueryComparison::Ge => ">=",
                    QueryComparison::Ne => return None,
                };
                let value = self.bind(i64::try_from(value.as_u64()?).ok()?);
                extra.push(format!("r.sequence{op}{value}"));
            } else {
                if matches!(condition, QueryFilter::Any { .. }) && !known.is_some_and(non_output) {
                    return None;
                }
                extra.push(
                    self.physical_filter_for(condition, false, Some(kinds))?
                        .replace("e.", "r.")
                        .replace("s.ord", "rs.ord"),
                );
            }
        }
        Some(format!(
            "EXISTS(SELECT 1 FROM scope rs CROSS JOIN timeline_events r{index} WHERE r.session_id=e.session_id AND r.branch_id=rs.branch AND rs.lo<=rs.hi AND r.sequence<=rs.hi AND r.last_sequence>=rs.lo AND {join_predicate} AND ({}))",
            extra.join(") AND (")
        ))
    }

    fn physical_filter(&mut self, filter: &QueryFilter, partial: bool) -> Option<String> {
        self.physical_filter_for(filter, partial, None)
    }

    fn physical_form_exists(&mut self, filter: &QueryFilter, partial: bool) -> bool {
        let bound = self.parameters.len();
        let form = self.physical_filter(filter, partial);
        self.parameters.truncate(bound);
        form.is_some()
    }

    fn physical_filter_for(
        &mut self,
        filter: &QueryFilter,
        partial: bool,
        known: Option<&[Value]>,
    ) -> Option<String> {
        let known = kind_values(filter).or(known);
        let is_kind = |expected: &str| {
            known.is_some_and(|kinds| {
                !kinds.is_empty() && kinds.iter().all(|kind| kind.as_str() == Some(expected))
            })
        };
        let tagged_column = |field: &str| match field {
            "data.request_id" => Some("e.request_id"),
            "data.turn_id" => Some("e.turn_id"),
            "data.input_id" => Some("e.input_id"),
            "data.submission_id" if is_kind("input/message") => Some("e.submission_id"),
            _ => None,
        };
        let column = |field: &str| {
            let fixed = match field {
                "kind" => Some(("e.kind", false, true)),
                "position.branch_id" => Some(("e.branch_id", false, true)),
                "position.sequence"
                    if known.is_some_and(|kinds| {
                        kinds.iter().all(|kind| {
                            kind.as_str()
                                .is_some_and(|kind| !matches!(kind, "step/text" | "step/thinking"))
                        })
                    }) =>
                {
                    Some(("e.sequence", false, true))
                }
                "parent_call_id" => Some((
                    "json_extract(e.body,'$.record.event.parent_call_id')",
                    false,
                    false,
                )),
                "context.render" => Some(("e.context_render", true, true)),
                "context.state" => Some(("e.context_state", true, true)),
                "data.scope.kind" if is_kind("context/scope") => {
                    Some(("e.scope_kind", false, true))
                }
                "data.scope.timeline" if is_kind("context/scope") => {
                    Some(("e.scope_timeline", false, true))
                }
                "data.scope.id" if is_kind("context/scope") => Some(("e.scope_id", false, true)),
                "data.status" if is_kind("context/scope") => Some(("e.scope_status", false, true)),
                "data.epoch" if is_kind("context-usage/recovered") => {
                    Some(("e.epoch", false, true))
                }
                "data.current.at.branch" if is_kind("context-usage/recovered") => {
                    Some(("e.source_branch", false, true))
                }
                "data.current.at.sequence" if is_kind("context-usage/recovered") => {
                    Some(("e.source_sequence", false, true))
                }
                "data.scope.kind" => Some((
                    "json_extract(e.body,'$.record.event.data.scope.kind')",
                    false,
                    false,
                )),
                "data.scope.timeline" => Some((
                    "json_extract(e.body,'$.record.event.data.scope.timeline')",
                    false,
                    false,
                )),
                "data.scope.id" => Some((
                    "json_extract(e.body,'$.record.event.data.scope.id')",
                    false,
                    false,
                )),
                "data.status" => Some((
                    "json_extract(e.body,'$.record.event.data.status')",
                    false,
                    false,
                )),
                "data.epoch" => Some((
                    "json_extract(e.body,'$.record.event.data.epoch')",
                    false,
                    false,
                )),
                "data.current.at.branch" => Some((
                    "json_extract(e.body,'$.record.event.data.current.at.branch')",
                    false,
                    false,
                )),
                "data.current.at.sequence" => Some((
                    "json_extract(e.body,'$.record.event.data.current.at.sequence')",
                    false,
                    false,
                )),
                _ => None,
            };
            fixed
                .map(|(column, boolean, hot)| (column.to_owned(), boolean, hot))
                .or_else(|| match field {
                    "data.call.id"
                    | "data.call.name"
                    | "data.call.input.action"
                    | "data.call.input.branch"
                    | "data.call.input.mode"
                    | "data.call.input.to" => Some((
                        format!("json_extract(e.body,'$.record.event.{field}')"),
                        false,
                        false,
                    )),
                    _ => None,
                })
        };
        let type_guard = |path: &str, numeric: bool| {
            let kind = format!("json_type(e.body,'$.record.event.{path}')");
            if numeric {
                format!("({kind} IS 'integer' OR {kind} IS 'real')")
            } else {
                format!("{kind} IS 'text'")
            }
        };
        match filter {
            QueryFilter::Any { field, condition }
                if field.starts_with("data.")
                    && !references(field)
                    && !field.contains('[')
                    && known.is_some_and(|kinds| {
                        kinds.iter().all(|kind| {
                            !matches!(kind.as_str(), Some("step/text" | "step/thinking"))
                        })
                    }) =>
            {
                self.alias += 1;
                let alias = format!("physical_element{}", self.alias);
                let path = self.bind(format!("$.record.event{}", &json_path(field)[1..]));
                let array = format!("(e.body -> {path})");
                let element = format!("({array} -> ('$[' || {alias}.key || ']'))");
                let condition = self.element_filter(condition, &element)?;
                Some(format!(
                    "CASE WHEN json_type({array})='array' THEN EXISTS(SELECT 1 FROM json_each({array}) {alias} WHERE {condition}) ELSE 0 END"
                ))
            }
            QueryFilter::Exists { condition } => self
                .resolved_relations
                .iter()
                .find(|(candidate, _)| *candidate == condition.as_ref())
                .map(|(_, expression)| expression.clone())
                .or_else(|| self.physical_relation(condition, known))
                .map(|expression| self.physical_outer(expression)),
            QueryFilter::TextCandidate { field, .. } => self
                .text_candidates
                .iter()
                .any(|(candidate, _)| *candidate == filter)
                .then_some(())
                .or_else(|| {
                    self.inline_text
                        .iter()
                        .any(|(candidate, _)| *candidate == filter)
                        .then_some(())
                })
                .map(|()| {
                    self.text_candidate(
                        filter,
                        "e",
                        true,
                        known.is_some_and(|kinds| {
                            kinds.iter().all(|kind| {
                                kind.as_str()
                                    .is_some_and(|kind| super::text::indexed(kind, field))
                            })
                        }),
                    )
                }),
            QueryFilter::Prefix {
                value: QueryOperand::Field { path },
                prefix,
            } if path.starts_with("data.")
                && !path.contains("[]")
                && !references(path)
                && known.is_some_and(|kinds| {
                    kinds.iter().all(|kind| {
                        kind.as_str()
                            .is_some_and(|kind| !matches!(kind, "step/text" | "step/thinking"))
                    })
                }) =>
            {
                let path = self.bind(format!("$.record.event{}", &json_path(path)[1..]));
                let prefix = self.bind(prefix.clone());
                Some(format!("query_prefix(e.body -> {path},{prefix})"))
            }
            QueryFilter::Compare {
                left,
                comparison,
                right,
            } => {
                let (path, value, reversed) = match (left, right) {
                    (QueryOperand::Field { path }, QueryOperand::Value { value }) => {
                        (path, value, false)
                    }
                    (QueryOperand::Value { value }, QueryOperand::Field { path }) => {
                        (path, value, true)
                    }
                    _ => return None,
                };
                if path == "id" && partial && *comparison == QueryComparison::Eq {
                    let Value::String(value) = value else {
                        return Some("0".into());
                    };
                    let (uuid_id, bytes) = encode_event_id(value);
                    let flag = self.bind(uuid_id);
                    let blob = self.bind(SqlValue::Blob(bytes));
                    return Some(format!(
                        "((e.event_id IS NOT NULL AND e.uuid_id={flag} AND e.event_id={blob}) OR e.kind IN ('step/text','step/thinking'))"
                    ));
                }
                if *comparison == QueryComparison::Eq {
                    if path == "kind" && value.as_str() == Some("input/message") {
                        return Some("e.kind='input/message'".into());
                    }
                    if path == "data.scope"
                        && is_kind("stop/interrupt")
                        && value.as_str() == Some("branch")
                    {
                        return Some("e.branch_interrupt=1".into());
                    }
                }
                if let Some(col) = tagged_column(path) {
                    if !matches!(comparison, QueryComparison::Eq | QueryComparison::Ne) {
                        return None;
                    }
                    let Value::String(text) = value else {
                        return None;
                    };
                    let op = if *comparison == QueryComparison::Eq {
                        "="
                    } else {
                        "!="
                    };
                    let encoded = self.bind(SqlValue::Blob(encode_tagged_id(text)));
                    return Some(format!("({col} IS NOT NULL AND {col}{op}{encoded})"));
                }
                let (column, boolean, hot) = column(path)?;
                if matches!(
                    path.as_str(),
                    "position.sequence" | "data.current.at.sequence" | "data.current.at.branch"
                ) && !value.is_number()
                {
                    return None;
                }
                let value = match (boolean, value) {
                    (true, Value::Bool(value)) => SqlValue::Integer(i64::from(*value)),
                    (false, Value::String(value)) => SqlValue::Text(value.clone()),
                    (false, Value::Number(value))
                        if matches!(
                            path.as_str(),
                            "position.sequence"
                                | "data.current.at.sequence"
                                | "data.current.at.branch"
                        ) =>
                    {
                        SqlValue::Integer(value.as_i64()?)
                    }
                    _ => return None,
                };
                let op = match (comparison, reversed) {
                    (QueryComparison::Eq, _) => "=",
                    (QueryComparison::Ne, _) => "!=",
                    (QueryComparison::Lt, false) | (QueryComparison::Gt, true) => "<",
                    (QueryComparison::Le, false) | (QueryComparison::Ge, true) => "<=",
                    (QueryComparison::Gt, false) | (QueryComparison::Lt, true) => ">",
                    (QueryComparison::Ge, false) | (QueryComparison::Le, true) => ">=",
                };
                let comparison = format!("{column}{op}{}", self.bind(value.clone()));
                if hot {
                    if path.starts_with("data.") {
                        Some(format!("({column} IS NOT NULL AND {comparison})"))
                    } else {
                        Some(comparison)
                    }
                } else {
                    let guard = (path.starts_with("data.") || path == "parent_call_id")
                        .then(|| type_guard(path, matches!(value, SqlValue::Integer(_))));
                    Some(match guard {
                        Some(guard) => format!("({guard} AND {comparison})"),
                        None => comparison,
                    })
                }
            }
            QueryFilter::Present {
                value: QueryOperand::Field { path },
            } if path == "data.user" => Some("e.has_user=1".into()),
            QueryFilter::Present {
                value: QueryOperand::Field { path },
            } if path == "parent_call_id" => {
                Some("json_type(e.body,'$.record.event.parent_call_id') IS NOT NULL".into())
            }
            QueryFilter::Present {
                value: QueryOperand::Field { path },
            } if matches!(
                path.as_str(),
                "kind" | "position.branch_id" | "context.render" | "context.state"
            ) =>
            {
                Some("1".into())
            }
            QueryFilter::In {
                value: QueryOperand::Field { path },
                values,
            } => {
                if path == "kind" && values.len() == 1 && values[0] == "input/message" {
                    return Some("e.kind='input/message'".into());
                }
                if path == "data.scope"
                    && is_kind("stop/interrupt")
                    && values.len() == 1
                    && values[0] == "branch"
                {
                    return Some("e.branch_interrupt=1".into());
                }
                if path == "id" && partial {
                    if values.len() > PHYSICAL_MEMBERS {
                        return None;
                    }
                    let mut uuid_blobs = Vec::new();
                    let mut raw_blobs = Vec::new();
                    for value in values {
                        if let Some(text) = value.as_str() {
                            let (flag, bytes) = encode_event_id(text);
                            let bound = self.bind(SqlValue::Blob(bytes));
                            if flag == 1 {
                                uuid_blobs.push(bound);
                            } else {
                                raw_blobs.push(bound);
                            }
                        }
                    }
                    let mut branches = Vec::new();
                    if !uuid_blobs.is_empty() {
                        branches.push(format!(
                            "(e.uuid_id=1 AND e.event_id IN ({}))",
                            uuid_blobs.join(",")
                        ));
                    }
                    if !raw_blobs.is_empty() {
                        branches.push(format!(
                            "(e.uuid_id=0 AND e.event_id IN ({}))",
                            raw_blobs.join(",")
                        ));
                    }
                    return Some(if branches.is_empty() {
                        "0".into()
                    } else {
                        format!(
                            "((e.event_id IS NOT NULL AND ({})) OR e.kind IN ('step/text','step/thinking'))",
                            branches.join(" OR ")
                        )
                    });
                }
                if let Some(col) = tagged_column(path) {
                    if values.len() > PHYSICAL_MEMBERS
                        || values.iter().any(|value| !value.is_string())
                    {
                        return None;
                    }
                    let bound = values
                        .iter()
                        .filter_map(|value| {
                            value
                                .as_str()
                                .map(|text| self.bind(SqlValue::Blob(encode_tagged_id(text))))
                        })
                        .collect::<Vec<_>>();
                    return Some(if bound.is_empty() {
                        "0".into()
                    } else if bound.len() == 1 {
                        format!("({col} IS NOT NULL AND {col}={})", bound[0])
                    } else {
                        format!("({col} IS NOT NULL AND {col} IN ({}))", bound.join(","))
                    });
                }
                if matches!(
                    path.as_str(),
                    "data.scope.kind"
                        | "data.scope.timeline"
                        | "data.scope.id"
                        | "data.status"
                        | "data.epoch"
                ) && values.iter().any(|value| !value.is_string())
                {
                    return None;
                }
                if matches!(
                    path.as_str(),
                    "position.sequence" | "data.current.at.sequence" | "data.current.at.branch"
                ) && values.iter().any(|value| value.as_i64().is_none())
                {
                    return None;
                }
                let (column, boolean, hot) = column(path)?;
                if values.len() > PHYSICAL_MEMBERS {
                    return None;
                }
                let single = boolean && values.len() == 1;
                let values = values
                    .iter()
                    .filter_map(|value| match (boolean, value) {
                        (true, Value::Bool(value)) if single => Some(i64::from(*value).to_string()),
                        (true, Value::Bool(value)) => Some(self.bind(i64::from(*value))),
                        (false, Value::String(value)) => Some(self.bind(value.clone())),
                        (false, Value::Number(value))
                            if matches!(
                                path.as_str(),
                                "position.sequence"
                                    | "data.current.at.sequence"
                                    | "data.current.at.branch"
                            ) =>
                        {
                            Some(self.bind(value.as_i64()?))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                Some(if values.is_empty() {
                    "0".into()
                } else {
                    let comparison = if single {
                        format!("{column}={}", values[0])
                    } else {
                        format!("{column} IN ({})", values.join(","))
                    };
                    if hot {
                        if path.starts_with("data.") {
                            format!("({column} IS NOT NULL AND {comparison})")
                        } else {
                            comparison
                        }
                    } else if path.starts_with("data.") || path == "parent_call_id" {
                        let numeric = matches!(
                            path.as_str(),
                            "data.current.at.sequence" | "data.current.at.branch"
                        );
                        format!("({} AND {comparison})", type_guard(path, numeric))
                    } else {
                        comparison
                    }
                })
            }
            QueryFilter::And { conditions } => {
                let mut clauses = Vec::new();
                for condition in conditions {
                    match self.physical_filter_for(condition, partial, known) {
                        Some(clause) => clauses.push(clause),
                        None if partial => (),
                        None => return None,
                    }
                }
                Some(if clauses.is_empty() {
                    "1".into()
                } else {
                    balanced(clauses, " AND ")
                })
            }
            QueryFilter::Or { conditions } => {
                let clauses = conditions
                    .iter()
                    .map(|condition| self.physical_filter_for(condition, partial, known))
                    .collect::<Option<Vec<_>>>()?;
                Some(if clauses.is_empty() {
                    "0".into()
                } else {
                    balanced(clauses, " OR ")
                })
            }
            QueryFilter::Not { condition } => self
                .physical_filter_for(condition, false, known)
                .map(|clause| format!("NOT ({clause})")),
            _ => None,
        }
    }

    fn physical(&mut self, scope: &TimelineReadScope, predicate: &str) -> String {
        let segments = self.scope(scope, !self.relation_scope);
        let (window, source) = if self.relation_scope && self.candidate_limit.is_some() {
            let rows = self.scope(scope, true);
            (format!(", window(ord,branch,lo,hi) AS ({rows})"), "window")
        } else {
            (String::new(), "scope")
        };
        let session = self.bind(scope.key.session_id.clone());
        let lower = if self.physical_ids.is_some() {
            "1".to_owned()
        } else {
            format!(
                "coalesce((SELECT max(p.sequence) FROM timeline_events p WHERE p.session_id={session} AND p.branch_id=s.branch AND p.sequence<=s.lo),s.lo)"
            )
        };
        let bound = if let Some(table) = self.physical_candidates.clone()
            && let Some((limit, descending)) = self.candidate_limit
            && self.physical_kinds.is_some_and(|kinds| {
                kinds
                    .iter()
                    .all(|kind| !matches!(kind.as_str(), Some("step/text" | "step/thinking")))
            }) {
            let direction = if descending { "DESC" } else { "ASC" };
            let predicate = predicate
                .split('\'')
                .enumerate()
                .map(|(index, fragment)| {
                    if index % 2 == 0 {
                        fragment.replace("e.", "candidate.")
                    } else {
                        fragment.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("'");
            let limit = self.bind(limit.min(i64::MAX as u64) as i64);
            format!(
                "AND e.sequence IN (SELECT bounded.seq FROM {table} bounded
                 CROSS JOIN timeline_events candidate ON candidate.session_id={session}
                 AND candidate.branch_id=s.branch AND candidate.sequence=+bounded.seq
                 WHERE bounded.ord=s.ord AND bounded.seq BETWEEN s.lo AND s.hi
                 AND ({predicate}) ORDER BY bounded.seq {direction} LIMIT {limit})"
            )
        } else if self.physical_candidates.is_none()
            && self.physical_ids.is_none()
            && let Some((limit, descending)) = self.candidate_limit
        {
            let direction = if descending { "DESC" } else { "ASC" };
            let predicate = predicate
                .split('\'')
                .enumerate()
                .map(|(index, fragment)| {
                    if index % 2 == 0 {
                        fragment.replace("e.", "candidate.")
                    } else {
                        fragment.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("'");
            let ordering = match self.candidate_field_order {
                Some(descending) => {
                    let direction = if descending { "DESC" } else { "ASC" };
                    format!("candidate.source_sequence {direction},candidate.sequence {direction}")
                }
                None => format!("candidate.sequence {direction}"),
            };
            let limit = self.bind(limit.min(i64::MAX as u64) as i64);
            let kinds = self.physical_kinds.map(|kinds| {
                kinds
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<std::collections::BTreeSet<_>>()
            });
            if let Some(kinds) = kinds.filter(|kinds| (1..=32).contains(&kinds.len())) {
                let index = self.candidate_index;
                let index_guard = match index {
                    "timeline_input_submissions" => " AND candidate.submission_id IS NOT NULL",
                    "timeline_events_requests" => " AND candidate.request_id IS NOT NULL",
                    "timeline_events_inputs" => " AND candidate.input_id IS NOT NULL",
                    "timeline_events_turns" => " AND candidate.turn_id IS NOT NULL",
                    "timeline_events_users" => " AND candidate.has_user=1",
                    "timeline_events_branch_interrupts" => " AND candidate.branch_interrupt=1",
                    _ => "",
                };
                let candidates = kinds
                    .into_iter()
                    .map(|kind| {
                        let kind = match (kind, index) {
                            ("input/message", "timeline_input_submissions") => {
                                "'input/message'".to_owned()
                            }
                            ("context/scope", "timeline_events_scopes") => {
                                "'context/scope'".to_owned()
                            }
                            ("context-usage/recovered", "timeline_events_source_positions") => {
                                "'context-usage/recovered'".to_owned()
                            }
                            _ => self.bind(kind.to_owned()),
                        };
                        format!(
                            "SELECT sequence FROM (SELECT candidate.sequence
                      FROM timeline_events candidate INDEXED BY {index}
                      WHERE candidate.session_id={session} AND candidate.branch_id=s.branch
                      AND candidate.kind={kind}{index_guard} AND candidate.sequence BETWEEN {lower} AND s.hi
                      AND candidate.last_sequence>=s.lo AND ({predicate})
                      ORDER BY {ordering} LIMIT {limit})"
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" UNION ALL ");
                format!(
                    "AND e.sequence IN (SELECT sequence FROM ({candidates}) ORDER BY sequence {direction} LIMIT {limit})"
                )
            } else {
                format!(
                    "AND e.sequence IN (SELECT candidate.sequence FROM timeline_events candidate
              WHERE candidate.session_id={session} AND candidate.branch_id=s.branch
              AND candidate.sequence BETWEEN {lower} AND s.hi AND candidate.last_sequence>=s.lo
              AND ({predicate}) ORDER BY {ordering} LIMIT {limit})"
                )
            }
        } else {
            String::new()
        };
        let identities = self
            .physical_ids
            .as_ref()
            .map(|ids| serde_json::to_string(ids).expect("event identities are strings"));
        let identities = identities.map(|ids| self.bind(ids));
        let candidates = self
            .physical_candidates
            .as_ref()
            .map_or(String::new(), |table| {
                format!(" CROSS JOIN (SELECT DISTINCT ord,seq FROM {table}) hit ON hit.ord=s.ord")
            });
        let location = if let Some(identities) = identities {
            format!(
                " AND e.sequence IN (
              SELECT origin.sequence FROM json_each({identities}) j
              CROSS JOIN timeline_events origin INDEXED BY timeline_events_by_id
                ON origin.session_id={session} AND origin.event_id IS NOT NULL
                AND origin.uuid_id=compact_uuid_flag(j.value) AND origin.event_id=compact_uuid_bytes(j.value)
              WHERE origin.branch_id=s.branch AND origin.sequence BETWEEN s.lo AND s.hi
              UNION SELECT locator.physical_sequence FROM json_each({identities}) j
              CROSS JOIN timeline_output_ids locator INDEXED BY sqlite_autoindex_timeline_output_ids_1
                ON locator.session_id={session}
                AND locator.uuid_id=compact_uuid_flag(j.value) AND locator.event_id=compact_uuid_bytes(j.value)
              WHERE locator.branch_id=s.branch AND locator.logical_sequence BETWEEN s.lo AND s.hi)"
            )
        } else if self.physical_candidates.is_some() {
            " AND e.sequence=hit.seq".to_owned()
        } else {
            String::new()
        };
        format!(
            "WITH scope(ord,branch,lo,hi) AS ({segments}){window}, physical AS NOT MATERIALIZED (
          SELECT s.ord,s.branch,s.lo,s.hi,e.sequence,e.last_sequence,e.kind,e.uuid_id,e.event_id,CASE WHEN e.has_user=1 THEN 'true' END AS user_presence,e.body,e.context_render,e.context_state
          FROM {source} s{candidates} CROSS JOIN timeline_events e ON e.session_id={session} AND e.branch_id=s.branch{location}
          WHERE ({predicate}) AND s.lo<=s.hi AND e.sequence<=s.hi AND e.last_sequence>=s.lo
          AND e.sequence>={lower} {bound}
        )"
        )
    }

    fn base(&mut self, scope: &TimelineReadScope, predicate: &str) -> String {
        let physical = self.physical(scope, predicate);
        if !self.expand_outputs {
            return format!(
                "{physical}, base AS NOT MATERIALIZED (
                SELECT ord,branch,sequence AS seq,kind,coalesce(compact_decode_id(uuid_id,event_id),json_extract(body,'$.record.event.id')) AS event_id,user_presence,context_render,context_state,
                body AS wire,0 AS output,NULL AS turn_id,NULL AS request_id FROM physical)"
            );
        }
        let (outputs, value) = if let Some(ids) = &self.physical_ids {
            let ids = self.bind(serde_json::to_string(ids).expect("event identities are strings"));
            let session = self.bind(scope.key.session_id.clone());
            (
                format!(
                    "json_each({ids}) j CROSS JOIN timeline_output_ids locator INDEXED BY sqlite_autoindex_timeline_output_ids_1 ON locator.session_id={session} AND locator.uuid_id=compact_uuid_flag(j.value) AND locator.event_id=compact_uuid_bytes(j.value) CROSS JOIN physical p ON p.branch=locator.branch_id AND p.sequence=locator.physical_sequence
              WHERE locator.logical_sequence BETWEEN p.lo AND p.hi AND"
                ),
                "json_extract(p.body,'$.records['||(locator.logical_sequence-p.sequence)||']')",
            )
        } else if scope
            .segments
            .iter()
            .all(|segment| segment.from == segment.through)
        {
            (
                "physical p WHERE".to_owned(),
                "json_extract(p.body,'$.records['||(p.lo-p.sequence)||']')",
            )
        } else {
            (
                "physical p,json_each(CASE WHEN p.kind IN ('step/text','step/thinking') THEN p.body END,'$.records') r WHERE".to_owned(),
                "r.value",
            )
        };
        format!(
            "{physical}, base AS NOT MATERIALIZED (
          SELECT ord,branch,sequence AS seq,kind,coalesce(compact_decode_id(uuid_id,event_id),json_extract(body,'$.record.event.id')) AS event_id,user_presence,context_render,context_state,
            body AS wire,0 AS output,NULL AS turn_id,NULL AS request_id FROM physical
            WHERE CASE WHEN kind IN ('step/text','step/thinking') THEN json_extract(body,'$.encoding')='event' ELSE 1 END
          UNION ALL
          SELECT p.ord,p.branch,json_extract({value},'$.event.sequence'),p.kind,json_extract({value},'$.event.id'),NULL,p.context_render,p.context_state,
            {value},1,json_extract(p.body,'$.turn_id'),json_extract(p.body,'$.request_id')
          FROM {outputs} p.kind IN ('step/text','step/thinking') AND json_extract(p.body,'$.encoding')='output'
            AND json_extract({value},'$.event.sequence') BETWEEN p.lo AND p.hi
        )"
        )
    }

    fn inline(&mut self, field: &str, row: &str, presence: bool) -> String {
        if field.starts_with("element.") {
            return self.column(row, field);
        }
        match field {
            "position.sequence" => format!("CAST({row}.seq AS TEXT)"),
            "position.branch_id" => format!("json_quote({row}.branch)"),
            "position" => format!("json_object('branch_id',{row}.branch,'sequence',{row}.seq)"),
            "kind" => format!("json_quote({row}.kind)"),
            "id" => format!("json_quote({row}.event_id)"),
            "context.render" => {
                format!("CASE WHEN {row}.context_render THEN 'true' ELSE 'false' END")
            }
            "context.state" => {
                format!("CASE WHEN {row}.context_state THEN 'true' ELSE 'false' END")
            }
            "data.user" if presence => format!("{row}.user_presence"),
            _ => {
                let path = self.bind(format!("$.record.event{}", &json_path(field)[1..]));
                let output = match field {
                    "data.turn_id" => format!("json_quote({row}.turn_id)"),
                    "data.request_id" => format!("json_quote({row}.request_id)"),
                    _ => {
                        let output_path = self.bind(format!("$.event{}", &json_path(field)[1..]));
                        if presence {
                            format!("json_type({row}.wire,{output_path})")
                        } else if field == "data" {
                            format!(
                                "json_set({row}.wire -> {output_path},'$.turn_id',{row}.turn_id,'$.request_id',{row}.request_id)"
                            )
                        } else {
                            format!("{row}.wire -> {output_path}")
                        }
                    }
                };
                let input = if presence {
                    format!("json_type({row}.wire,{path})")
                } else {
                    format!("{row}.wire -> {path}")
                };
                let value = format!("CASE WHEN {row}.output THEN {output} ELSE {input} END");
                if presence && field == "data.changes" {
                    return format!(
                        "CASE WHEN json_type({row}.wire,'$.record.changes')='object' THEN 'true' ELSE {value} END"
                    );
                }
                if presence && field == "data.response_output" {
                    return format!(
                        "CASE WHEN json_type({row}.wire,'$.record.response_output')='text' THEN 'true' ELSE {value} END"
                    );
                }
                if presence && field == "data.request.capabilitySnapshot" {
                    return format!(
                        "CASE WHEN json_type({row}.wire,'$.record.refs.capability_snapshot')='text' THEN 'true' ELSE {value} END"
                    );
                }
                if presence && matches!(field, "data.request.tools" | "data.request.system") {
                    let reference = if field.ends_with("tools") {
                        "tools"
                    } else {
                        "system"
                    };
                    return format!("CASE WHEN json_type({row}.wire,'$.record.refs')='object' THEN
                      CASE WHEN json_extract({row}.wire,'$.record.refs.{reference}') IS NOT NULL THEN 'true' END
                      ELSE {value} END");
                }
                format!("({value})")
            }
        }
    }
}

fn json_path(path: &str) -> String {
    let mut result = "$".to_owned();
    for field in path.split('.').filter(|field| !field.is_empty()) {
        let (name, index) = field.split_at(field.find('[').unwrap_or(field.len()));
        result.push_str(".\"");
        result.push_str(name);
        result.push('"');
        result.push_str(index);
    }
    result
}

fn required_filter<'a>(filter: &'a QueryFilter, fields: &mut BTreeMap<&'a str, Requirement>) {
    fn operand_fields<'a>(
        operand: &'a QueryOperand,
        value: bool,
        fields: &mut BTreeMap<&'a str, Requirement>,
    ) {
        if let QueryOperand::Concat { parts } = operand {
            for part in parts {
                operand_fields(part, value, fields);
            }
        }
        if let QueryOperand::Field { path }
        | QueryOperand::Outer { path }
        | QueryOperand::Root { path } = operand
        {
            fields.entry(path).or_default().value |= value;
        }
    }
    let mut operand = |value, required| operand_fields(value, required, fields);
    match filter {
        QueryFilter::TextCandidate { field, .. } => {
            fields.entry("kind").or_default().value = true;
            if field == "data.delta" {
                fields.entry("data.request_id").or_default().value = true;
            }
        }
        QueryFilter::Compare {
            left,
            comparison,
            right,
        } => {
            operand(left, true);
            operand(right, true);
            if *comparison == QueryComparison::Eq
                && let (QueryOperand::Field { path: inner }, QueryOperand::Outer { path: outer })
                | (QueryOperand::Outer { path: outer }, QueryOperand::Field { path: inner }) =
                    (left, right)
            {
                fields.entry(inner).or_default().join = true;
                fields.entry(outer).or_default().join = true;
            }
        }
        QueryFilter::Present { value } => operand(value, false),
        QueryFilter::Prefix {
            value: QueryOperand::Field { path },
            ..
        } if !references(path) => {}
        QueryFilter::In { value, .. }
        | QueryFilter::Prefix { value, .. }
        | QueryFilter::Contains { value, .. } => operand(value, true),
        QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
            for condition in conditions {
                required_filter(condition, fields);
            }
        }
        QueryFilter::Not { condition } | QueryFilter::Exists { condition } => {
            required_filter(condition, fields)
        }
        QueryFilter::Any { field, condition } => {
            fields.entry(field).or_default().value = true;
            required_filter(condition, fields);
        }
    }
}

fn references(field: &str) -> bool {
    request_content_field(field)
        || [
            "data.changes",
            "data.response_output",
            "data.request.capabilitySnapshot",
        ]
        .iter()
        .any(|prefix| {
            field.strip_prefix(prefix).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with('.') || rest.starts_with('[')
            })
        })
}

pub(super) fn request_content_field(field: &str) -> bool {
    matches!(field, "data" | "data.request")
        || ["messages", "tools", "system"].iter().any(|name| {
            field
                .strip_prefix(&format!("data.request.{name}"))
                .is_some_and(|rest| {
                    rest.is_empty() || rest.starts_with('.') || rest.starts_with('[')
                })
        })
}

fn inline_presence(field: &str) -> bool {
    matches!(
        field,
        "data"
            | "data.changes"
            | "data.response_output"
            | "data.request"
            | "data.request.messages"
            | "data.request.tools"
            | "data.request.system"
            | "data.request.capabilitySnapshot"
    )
}

fn value_text(value: QueryValue) -> Result<SqlValue> {
    match value {
        QueryValue::Missing => Ok(SqlValue::Null),
        QueryValue::Value { value } => Ok(SqlValue::Text(value.to_string())),
        QueryValue::Elements { .. } => {
            Err(error("array projections cannot enter scalar query columns"))
        }
    }
}

struct Temporary<'a> {
    connection: &'a mut Connection,
    names: Vec<String>,
}

impl Temporary<'_> {
    fn table(&mut self, columns: &str) -> Result<String> {
        let name = format!("query_{}", uuid::Uuid::new_v4().simple());
        self.connection
            .execute_batch(&format!("CREATE TEMP TABLE {name} ({columns})"))
            .map_err(error)?;
        self.names.push(name.clone());
        Ok(name)
    }
}

impl Drop for Temporary<'_> {
    fn drop(&mut self) {
        if !self.names.is_empty() {
            let _ = self.connection.progress_handler(0, None::<fn() -> bool>);
        }
        for name in &self.names {
            if let Err(error) = self
                .connection
                .execute_batch(&format!("DROP TABLE temp.{name}"))
            {
                tracing::error!(%error, "failed to release query temporary table");
            }
        }
    }
}

pub(super) fn cancelled(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(AgentError::Cancelled("timeline query".into()))
    } else {
        Ok(())
    }
}

fn project_wire(
    connection: &Connection,
    session: &str,
    reader: &mut Reader,
    wire: &WireEvent,
    field: &str,
    cancel: &CancellationToken,
) -> Result<QueryValue> {
    loop {
        cancelled(cancel)?;
        if let Some(value) = reader.property(connection, session, wire, field)? {
            return Ok(value);
        }
        reader.begin_hold();
    }
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum QueryEncoding {
    Event,
    #[default]
    Output,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryBody<'a> {
    #[serde(default)]
    encoding: QueryEncoding,
    #[serde(borrow)]
    record: Option<&'a serde_json::value::RawValue>,
    #[serde(default, borrow)]
    records: Vec<&'a serde_json::value::RawValue>,
    turn_id: Option<String>,
    request_id: Option<String>,
    #[serde(rename = "started_at")]
    _started_at: Option<u64>,
}

impl QueryBody<'_> {
    fn selected(&self, offset: usize) -> Result<WireEvent> {
        let record = match self.encoding {
            QueryEncoding::Event if offset == 0 => self.record,
            QueryEncoding::Event => None,
            QueryEncoding::Output => self.records.get(offset).copied(),
        }
        .ok_or_else(|| error("selected event is missing from its stored interval"))?;
        let mut wire: WireEvent<Value, serde::de::IgnoredAny> =
            serde_json::from_str(record.get()).map_err(error)?;
        if let QueryEncoding::Output = self.encoding {
            let (Some(turn), Some(request)) = (&self.turn_id, &self.request_id) else {
                return Err(error("output row is missing its turn or request id"));
            };
            let data = wire
                .event
                .get_mut("data")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| error("output data is missing"))?;
            data.insert("turn_id".into(), turn.as_str().into());
            data.insert("request_id".into(), request.as_str().into());
        }
        Ok(wire.into_wire())
    }
}

fn selected_wires(
    connection: &Connection,
    scope: &TimelineReadScope,
    positions: &[(usize, u64)],
    #[cfg(feature = "testing")] statistics: &Statistics,
) -> Result<Vec<WireEvent>> {
    if positions.is_empty() {
        return Ok(Vec::new());
    }
    let wanted = serde_json::to_string(
        &positions
            .iter()
            .map(|&(ordinal, sequence)| (scope.segments[ordinal].branch_id.as_str(), sequence))
            .collect::<Vec<_>>(),
    )
    .expect("selected positions are JSON values");
    let sql = "WITH wanted(slot,branch,seq) AS (
           SELECT key,json_extract(value,'$[0]'),json_extract(value,'$[1]') FROM json_each(?2)
         ), covering AS MATERIALIZED (
           SELECT slot,(SELECT p.rowid FROM timeline_events p
               WHERE p.session_id=?1 AND p.branch_id=w.branch AND p.sequence<=w.seq
                 AND p.last_sequence>=w.seq ORDER BY p.sequence DESC LIMIT 1) AS physical_id
           FROM wanted w
         ), selected AS (
           SELECT physical_id,json_group_array(slot) AS slots FROM covering GROUP BY physical_id
         )
         SELECT e.sequence,s.slots,e.body FROM selected s CROSS JOIN timeline_events e
           WHERE e.rowid=s.physical_id";
    let mut statement = connection.prepare_cached(sql).map_err(error)?;
    let mut wires: Vec<Option<WireEvent>> = (0..positions.len()).map(|_| None).collect();
    #[cfg(feature = "testing")]
    let mut row_count = 0;
    {
        let mut rows = statement
            .query(params![&scope.key.session_id, &wanted])
            .map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            let first = read_sequence(row, 0).map_err(error)?;
            let slots: Vec<usize> =
                serde_json::from_slice(row.get_ref(1).map_err(error)?.as_bytes().map_err(error)?)
                    .map_err(error)?;
            let body: QueryBody<'_> =
                serde_json::from_slice(row.get_ref(2).map_err(error)?.as_bytes().map_err(error)?)
                    .map_err(error)?;
            for slot in slots {
                let offset = usize::try_from(positions[slot].1 - first).map_err(error)?;
                wires[slot] = Some(body.selected(offset)?);
            }
            #[cfg(feature = "testing")]
            {
                row_count += 1;
            }
        }
    }
    #[cfg(feature = "testing")]
    {
        let parameters = [
            SqlValue::Text(scope.key.session_id.clone()),
            SqlValue::Text(wanted.clone()),
        ];
        record_statement_with_rows(
            statistics,
            connection,
            &statement,
            sql,
            &parameters,
            row_count,
            "selected_events",
        )?;
    }
    wires
        .into_iter()
        .map(|wire| wire.ok_or_else(|| error("selected event is missing from its stored interval")))
        .collect()
}

fn safe_filter(filter: &QueryFilter) -> Option<QueryFilter> {
    fn safe(operand: &QueryOperand) -> bool {
        match operand {
            QueryOperand::Field { path } => !references(path),
            QueryOperand::Outer { .. } | QueryOperand::Root { .. } => false,
            QueryOperand::Concat { parts } => parts.iter().all(safe),
            _ => true,
        }
    }
    match filter {
        QueryFilter::TextCandidate { .. } => Some(filter.clone()),
        QueryFilter::Compare { left, right, .. } if safe(left) && safe(right) => {
            Some(filter.clone())
        }
        QueryFilter::In { value, .. }
        | QueryFilter::Present { value }
        | QueryFilter::Prefix { value, .. }
        | QueryFilter::Contains { value, .. }
            if safe(value) =>
        {
            Some(filter.clone())
        }
        QueryFilter::And { conditions } => Some(QueryFilter::And {
            conditions: conditions.iter().filter_map(safe_filter).collect(),
        }),
        QueryFilter::Or { conditions } => conditions
            .iter()
            .map(safe_filter)
            .collect::<Option<Vec<_>>>()
            .map(|conditions| QueryFilter::Or { conditions }),
        QueryFilter::Not { condition } => safe_exact(condition).then(|| filter.clone()),
        QueryFilter::Any { field, condition } if !references(field) && safe_exact(condition) => {
            Some(filter.clone())
        }
        _ => None,
    }
}

fn safe_exact(filter: &QueryFilter) -> bool {
    match filter {
        QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
            conditions.iter().all(safe_exact)
        }
        QueryFilter::Not { condition } => safe_exact(condition),
        _ => safe_filter(filter).is_some(),
    }
}

fn related_filters<'a>(
    filter: &'a QueryFilter,
    result: &mut Vec<&'a QueryFilter>,
    resolved: &[(&QueryFilter, String)],
) {
    match filter {
        QueryFilter::Exists { condition } => {
            if resolved
                .iter()
                .any(|(known, _)| *known == condition.as_ref())
            {
                return;
            }
            result.push(condition);
            related_filters(condition, result, resolved);
        }
        QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
            for condition in conditions {
                related_filters(condition, result, resolved);
            }
        }
        QueryFilter::Not { condition } => related_filters(condition, result, resolved),
        _ => (),
    }
}

fn sources<'a>(
    scope: &TimelineReadScope,
    query: &'a QuerySpec,
    compiler: &mut Compiler<'a>,
    temporary: &mut Temporary<'_>,
    reader: &mut Reader,
    cancel: &CancellationToken,
    #[cfg(feature = "testing")] statistics: &Statistics,
) -> Result<Option<String>> {
    fn collect<'a>(filter: &'a QueryFilter, filters: &mut Vec<&'a QueryFilter>) {
        match filter {
            QueryFilter::TextCandidate { .. } => {
                if !filters.contains(&filter) {
                    filters.push(filter);
                }
            }
            QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
                for condition in conditions {
                    collect(condition, filters);
                }
            }
            QueryFilter::Exists { condition }
            | QueryFilter::Not { condition }
            | QueryFilter::Any { condition, .. } => collect(condition, filters),
            _ => {}
        }
    }
    fn inline_filters<'a>(
        filter: &'a QueryFilter,
        known: Option<&[Value]>,
        related: bool,
        result: &mut Vec<&'a QueryFilter>,
    ) {
        let known = kind_values(filter).or(known);
        match filter {
            QueryFilter::TextCandidate {
                field,
                partition_by,
                ..
            } if related
                && ((field == "data"
                    && partition_by.is_empty()
                    && known.is_some_and(|kinds| {
                        kinds.iter().all(|kind| {
                            kind.as_str().is_some_and(|kind| {
                                super::text::indexed(kind, "data")
                                    && !matches!(kind, "step/text" | "step/thinking")
                            })
                        })
                    }))
                    || (field == "data.delta" && partition_by == &["kind", "data.request_id"])) =>
            {
                result.push(filter)
            }
            QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
                for filter in conditions {
                    inline_filters(filter, known, related, result);
                }
            }
            QueryFilter::Exists { condition } => inline_filters(condition, None, true, result),
            _ => (),
        }
    }
    let mut inline = Vec::new();
    if compiler.direct_relations
        && compiler.relation_scope
        && let Some(filter) = &query.filter
    {
        inline_filters(filter, None, false, &mut inline);
    }
    let mut text = Vec::new();
    if let Some(filter) = &query.filter {
        collect(filter, &mut text);
    }
    for filter in text {
        let QueryFilter::TextCandidate {
            field,
            partition_by,
            terms,
        } = filter
        else {
            unreachable!()
        };
        if inline.contains(&filter)
            && (partition_by.is_empty() || scope.segments.len() == 1)
            && let Some(grams) = super::text::trigrams(terms)
        {
            let plan = super::text::candidate_plan(
                &*temporary.connection,
                scope,
                field,
                partition_by,
                terms,
                true,
            )?;
            if plan != super::text::CandidatePlan::Inline {
                let table = temporary
                    .table("ord INTEGER,seq INTEGER,last_seq INTEGER,PRIMARY KEY(ord,seq)")?;
                let supported = if plan == super::text::CandidatePlan::Range {
                    super::text::candidates_in_range(
                        &*temporary.connection,
                        scope,
                        field,
                        partition_by,
                        terms,
                        &table,
                        #[cfg(feature = "testing")]
                        statistics,
                    )?
                } else {
                    super::text::populate_candidates(
                        &*temporary.connection,
                        scope,
                        field,
                        partition_by,
                        terms,
                        &table,
                        #[cfg(feature = "testing")]
                        statistics,
                    )?
                };
                if supported {
                    compiler.text_candidates.push((filter, Some(table)));
                    continue;
                }
            }
            let session = compiler.bind(scope.key.session_id.clone());
            let expr = if partition_by.is_empty() {
                let predicates = grams
                    .into_iter()
                    .map(|grams| {
                        let grams = compiler.bind(grams);
                        format!(
                            "EXISTS(SELECT 1 FROM timeline_text_fts WHERE rowid=m.id AND timeline_text_fts MATCH {grams})"
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" AND ");
                format!(
                    "($last_sequence>COALESCE((SELECT w.indexed_through FROM timeline_text_watermarks w WHERE w.session_id={session} AND w.branch_id=$branch),0) OR EXISTS(SELECT 1 FROM timeline_text m WHERE m.session_id={session} AND m.branch_id=$branch AND m.property={} AND ((m.first_sequence=$sequence AND m.last_sequence=$sequence) OR ($request_id IS NOT NULL AND m.partition_key=$request_id AND m.first_sequence<=$sequence AND m.last_sequence>=$sequence)) AND {predicates}))",
                    super::text::PROPERTY_DATA
                )
            } else {
                let segment = &scope.segments[0];
                let w_eff = super::text::watermark(
                    &*temporary.connection,
                    &scope.key.session_id,
                    &segment.branch_id,
                )?;
                let tail_reqs = super::text::tail_request_ids(
                    &*temporary.connection,
                    &scope.key.session_id,
                    segment,
                    w_eff,
                )?;
                let w_param = compiler.bind(super::timeline::sql_sequence(w_eff)?);
                let tail_req_clause = if tail_reqs.is_empty() {
                    String::new()
                } else {
                    let bound = tail_reqs
                        .into_iter()
                        .map(|req| compiler.bind(SqlValue::Blob(req)))
                        .collect::<Vec<_>>()
                        .join(",");
                    format!(" OR ($request_id IS NOT NULL AND $request_id IN ({bound}))")
                };
                let predicates = grams
                    .into_iter()
                    .map(|grams| {
                        let grams = compiler.bind(grams);
                        format!(
                            "EXISTS(SELECT 1 FROM timeline_text hit WHERE hit.session_id={session} AND hit.branch_id=$branch AND hit.property={} AND hit.partition_key=$request_id AND EXISTS(SELECT 1 FROM timeline_text_fts WHERE rowid=hit.id AND timeline_text_fts MATCH {grams}))",
                            super::text::PROPERTY_DELTA
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" AND ");
                format!(
                    "($last_sequence>{w_param}{tail_req_clause} OR ($request_id IS NOT NULL AND ({predicates})))"
                )
            };
            compiler.inline_text.push((filter, expr));
            continue;
        }
        let table =
            temporary.table("ord INTEGER,seq INTEGER,last_seq INTEGER,PRIMARY KEY(ord,seq)")?;
        let plan = super::text::candidate_plan(
            &*temporary.connection,
            scope,
            field,
            partition_by,
            terms,
            false,
        )?;
        let supported = if plan == super::text::CandidatePlan::Range {
            let supported = super::text::candidates_in_range(
                &*temporary.connection,
                scope,
                field,
                partition_by,
                terms,
                &table,
                #[cfg(feature = "testing")]
                statistics,
            )?;
            if supported {
                true
            } else {
                super::text::populate_candidates(
                    &*temporary.connection,
                    scope,
                    field,
                    partition_by,
                    terms,
                    &table,
                    #[cfg(feature = "testing")]
                    statistics,
                )?
            }
        } else {
            super::text::populate_candidates(
                &*temporary.connection,
                scope,
                field,
                partition_by,
                terms,
                &table,
                #[cfg(feature = "testing")]
                statistics,
            )?
        };
        compiler
            .text_candidates
            .push((filter, supported.then_some(table)));
    }
    if let Some(limit) = compiler
        .candidate_limit
        .map(|(limit, _)| limit)
        .or_else(|| query.pick.map(|_| 1))
        && let Some(members) = super::members::candidates(
            &*temporary.connection,
            scope,
            query,
            usize::try_from(limit).unwrap_or(usize::MAX),
            compiler.position_after,
            cancel,
            #[cfg(feature = "testing")]
            statistics,
        )?
    {
        if members.positions.is_empty()
            && scope.segments.iter().all(|segment| segment.tail.is_empty())
        {
            return Ok(None);
        }
        let table =
            temporary.table("ord INTEGER,seq INTEGER,last_seq INTEGER,PRIMARY KEY(ord,seq)")?;
        let connection = &*temporary.connection;
        let mut insert = connection
            .prepare(&format!("INSERT INTO {table} VALUES(0,?1,?1)"))
            .map_err(error)?;
        for sequence in members.positions {
            insert
                .execute([i64::try_from(sequence).map_err(error)?])
                .map_err(error)?;
        }
        compiler.physical_candidates = Some(table);
        for terminal in members.terminals {
            compiler.resolved_relations.push((terminal, "0".into()));
        }
    }
    if compiler.direct_relations {
        fn resolve<'a>(
            filter: &'a QueryFilter,
            known: Option<&[Value]>,
            compiler: &mut Compiler<'a>,
            session: &str,
        ) {
            let known = kind_values(filter).or(known);
            match filter {
                QueryFilter::Exists { condition } => {
                    if let Some(expression) = compiler.physical_relation(condition, known) {
                        let session = compiler.bind(session.to_owned());
                        compiler
                            .resolved_relations
                            .push((condition, expression.replace("e.session_id", &session)));
                    }
                }
                QueryFilter::And { conditions } | QueryFilter::Or { conditions } => {
                    for condition in conditions {
                        resolve(condition, known, compiler, session);
                    }
                }
                QueryFilter::Not { condition } => resolve(condition, known, compiler, session),
                _ => {}
            }
        }
        if let Some(filter) = &query.filter {
            resolve(filter, None, compiler, &scope.key.session_id);
        }
    }
    let mut relations = Vec::new();
    if let Some(filter) = &query.filter {
        related_filters(filter, &mut relations, &compiler.resolved_relations);
    }
    let unresolved = relations.iter().any(|relation| {
        !compiler
            .resolved_relations
            .iter()
            .any(|(known, _)| known == relation)
    });
    if unresolved
        || query
            .filter
            .as_ref()
            .is_some_and(|filter| !compiler.physical_form_exists(filter, false))
    {
        compiler.candidate_limit = None;
    }
    let mut roles = Vec::new();
    if let Some(filter) = &query.filter {
        roles.push(filter);
        related_filters(filter, &mut roles, &compiler.resolved_relations);
        roles.retain(|role| {
            *role == filter
                || !compiler
                    .resolved_relations
                    .iter()
                    .any(|(condition, _)| condition == role)
        });
    }
    let physical = if roles.is_empty() {
        "1".into()
    } else {
        roles
            .iter()
            .enumerate()
            .map(|(index, filter)| {
                let predicate = compiler.physical_filter(filter, true).unwrap_or("1".into());
                let position = compiler.position_after;
                if index == 0
                    && compiler.relation_scope
                    && let Some((ordinal, sequence, descending)) = position
                {
                    let ordinal = compiler.bind(ordinal as i64);
                    let sequence = compiler.bind(sequence as i64);
                    let (op, field) = if descending { ("<", "e.sequence") } else { (">", "e.last_sequence") };
                    format!("({predicate}) AND (s.ord{op}{ordinal} OR (s.ord={ordinal} AND {field}{op}{sequence}))")
                } else { predicate }
            })
            .collect::<Vec<_>>()
            .join(" OR ")
    };
    let physical = match roles
        .iter()
        .map(|role| equality_values(role, "kind"))
        .collect::<Option<Vec<_>>>()
    {
        Some(roles) if roles.len() > 1 => {
            let mut kinds = roles
                .into_iter()
                .flatten()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            kinds.sort();
            kinds.dedup();
            if kinds.is_empty() {
                "0".into()
            } else {
                let kinds = kinds
                    .into_iter()
                    .map(|kind| compiler.bind(kind))
                    .collect::<Vec<_>>()
                    .join(",");
                format!("e.kind IN ({kinds}) AND ({physical})")
            }
        }
        _ => physical,
    };
    if compiler.physical_candidates.is_none()
        && let [filter] = roles.as_slice()
        && let Some(kinds) = kind_values(filter)
    {
        fn necessary<'a>(
            filter: &'a QueryFilter,
            kinds: &[Value],
            compiler: &Compiler<'a>,
        ) -> Option<String> {
            match filter {
                QueryFilter::TextCandidate { field, .. }
                    if kinds.iter().all(|kind| {
                        kind.as_str()
                            .is_some_and(|kind| super::text::indexed(kind, field))
                    }) =>
                {
                    compiler
                        .text_candidates
                        .iter()
                        .find(|(candidate, _)| *candidate == filter)
                        .and_then(|(_, table)| table.clone())
                }
                QueryFilter::And { conditions } => conditions
                    .iter()
                    .find_map(|condition| necessary(condition, kinds, compiler)),
                QueryFilter::Or { conditions } if !conditions.is_empty() => conditions
                    .iter()
                    .map(|condition| {
                        necessary(condition, kinds, compiler)
                            .map(|table| format!("SELECT ord,seq,last_seq FROM {table}"))
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(|sources| format!("({})", sources.join(" UNION "))),
                _ => None,
            }
        }
        compiler.physical_candidates = necessary(filter, kinds, compiler);
    }
    if compiler.physical_candidates.is_none()
        && let [filter] = roles.as_slice()
    {
        compiler.physical_ids = equality_values(filter, "id").map(|values| {
            let mut ids: Vec<_> = values
                .into_iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect();
            ids.sort();
            ids.dedup();
            ids
        });
    }
    let materialized = if roles.len() > 1 {
        "MATERIALIZED"
    } else {
        "NOT MATERIALIZED"
    };
    compiler.expand_outputs = roles.is_empty()
        || roles.iter().any(|role| {
            equality_values(role, "kind").is_none_or(|kinds| {
                kinds
                    .iter()
                    .any(|kind| matches!(kind.as_str(), Some("step/text" | "step/thinking")))
            })
        });
    let base = compiler.base(scope, &physical);
    let fields: Vec<_> = compiler
        .fields
        .iter()
        .map(|(path, requirement)| (*path, requirement.value))
        .collect();
    let projected: Vec<_> = fields
        .iter()
        .enumerate()
        .map(|(i, (field, value))| format!("{} AS p{i}", compiler.inline(field, "b", !value)))
        .collect();
    let columns = if projected.is_empty() {
        String::new()
    } else {
        format!(",{}", projected.join(","))
    };
    let prefixes = compiler.prefixes.clone();
    let tests = prefixes
        .iter()
        .enumerate()
        .map(|(index, filter)| {
            let QueryFilter::Prefix {
                value: QueryOperand::Field { path },
                prefix,
            } = filter
            else {
                unreachable!()
            };
            let value = compiler.inline(path, "b", false);
            let prefix = compiler.bind(prefix.clone());
            format!(",query_prefix({value},{prefix}) AS t{index}")
        })
        .collect::<String>();
    let inline = format!(
        "{base}, inline AS NOT MATERIALIZED (SELECT b.ord,b.branch,b.seq{columns}{tests} FROM base b)"
    );
    let referenced: Vec<_> = fields
        .iter()
        .enumerate()
        .filter(|(_, (path, value))| references(path) && (*value || !inline_presence(path)))
        .map(|(i, (path, _))| (i, *path))
        .collect();
    let content = if referenced.is_empty() {
        None
    } else {
        let columns = referenced
            .iter()
            .map(|(i, _)| format!("p{i} TEXT"))
            .collect::<Vec<_>>()
            .join(",");
        let table = temporary.table(&format!(
            "ord INTEGER,seq INTEGER,{columns},PRIMARY KEY(ord,seq)"
        ))?;
        let connection = &*temporary.connection;
        let candidates = if roles.is_empty() {
            "1".into()
        } else {
            roles
                .into_iter()
                .map(|filter| {
                    safe_filter(filter).map_or("1".into(), |filter| {
                        compiler.filter(&filter, "i", "i", None, None)
                    })
                })
                .collect::<Vec<_>>()
                .join(" OR ")
        };
        let sql = format!("{inline} SELECT b.ord,b.seq,json_remove(json_extract(b.wire,'$.record'),'$.trace') FROM base b JOIN inline i USING(ord,seq)
          WHERE (b.kind IN ('context/prepare','model/call') OR json_type(b.wire,'$.record.changes')='object' OR json_type(b.wire,'$.record.response_output')='text') AND ({candidates})");
        let mut statement = connection.prepare(&sql).map_err(error)?;
        let mut rows = statement
            .query(params_from_iter(&compiler.parameters))
            .map_err(error)?;
        let placeholders = std::iter::repeat_n("?", referenced.len() + 2)
            .collect::<Vec<_>>()
            .join(",");
        let mut insert = connection
            .prepare(&format!("INSERT INTO {table} VALUES({placeholders})"))
            .map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            cancelled(cancel)?;
            let wire: WireEvent =
                serde_json::from_str(&row.get::<_, String>(2).map_err(error)?).map_err(error)?;
            let mut values = vec![
                row.get::<_, SqlValue>(0).map_err(error)?,
                row.get::<_, SqlValue>(1).map_err(error)?,
            ];
            for (_, field) in &referenced {
                values.push(value_text(project_wire(
                    connection,
                    &scope.key.session_id,
                    reader,
                    &wire,
                    field,
                    cancel,
                )?)?);
            }
            insert.execute(params_from_iter(values)).map_err(error)?;
        }
        drop(rows);
        #[cfg(feature = "testing")]
        record_statement(
            statistics,
            connection,
            &statement,
            &sql,
            &compiler.parameters,
            "body_candidates",
        )?;
        Some(table)
    };
    let tail = if scope.segments.iter().all(|segment| segment.tail.is_empty()) {
        None
    } else {
        let columns = (0..fields.len())
            .map(|i| format!(",p{i} TEXT"))
            .chain((0..prefixes.len()).map(|i| format!(",t{i} INTEGER")))
            .collect::<String>();
        let table = temporary.table(&format!(
            "ord INTEGER,branch TEXT,seq INTEGER{columns},PRIMARY KEY(ord,seq)"
        ))?;
        let connection = &*temporary.connection;
        let placeholders = std::iter::repeat_n("?", fields.len() + prefixes.len() + 3)
            .collect::<Vec<_>>()
            .join(",");
        let mut insert = connection
            .prepare(&format!("INSERT INTO {table} VALUES({placeholders})"))
            .map_err(error)?;
        for (ordinal, segment) in scope.segments.iter().enumerate() {
            for event in &segment.tail {
                cancelled(cancel)?;
                if let Some(table) = compiler.physical_candidates.as_ref().filter(|_| {
                    compiler
                        .resolved_relations
                        .iter()
                        .any(|(_, expression)| expression == "0")
                }) && !connection
                    .prepare_cached(&format!("SELECT 1 FROM {table} WHERE ord=?1 AND seq=?2"))
                    .map_err(error)?
                    .exists(params![ordinal as i64, event.sequence as i64])
                    .map_err(error)?
                {
                    continue;
                }
                let mut values = vec![
                    SqlValue::Integer(ordinal as i64),
                    segment.branch_id.clone().into(),
                    SqlValue::Integer(event.sequence as i64),
                ];
                for (field, value) in &fields {
                    values.push(if *value {
                        value_text(event_property(event, &segment.branch_id, field)?)?
                    } else if event_property_present(event, field)? {
                        "true".to_owned().into()
                    } else {
                        SqlValue::Null
                    });
                }
                for filter in &prefixes {
                    let QueryFilter::Prefix {
                        value: QueryOperand::Field { path },
                        prefix,
                    } = filter
                    else {
                        unreachable!()
                    };
                    let matched = matches!(event_property(event,&segment.branch_id,path)?,QueryValue::Value { value:Value::String(value) } if value.starts_with(prefix));
                    values.push(SqlValue::Integer(i64::from(matched)));
                }
                insert.execute(params_from_iter(values)).map_err(error)?;
            }
        }
        Some(table)
    };
    let columns = fields
        .iter()
        .enumerate()
        .map(|(i, _)| {
            if referenced.iter().any(|(j, _)| *j == i) {
                format!(",CASE WHEN c.ord IS NOT NULL THEN c.p{i} ELSE i.p{i} END AS p{i}")
            } else {
                format!(",i.p{i}")
            }
        })
        .collect::<String>();
    let tests = (0..prefixes.len())
        .map(|index| format!(",i.t{index}"))
        .collect::<String>();
    let columns = columns + &tests;
    let join = content.map_or(String::new(), |table| {
        format!("LEFT JOIN {table} c USING(ord,seq)")
    });
    let tail = tail.map_or(String::new(), |table| {
        format!(" UNION ALL SELECT * FROM {table}")
    });
    let keys = compiler
        .fields
        .iter()
        .enumerate()
        .filter(|(_, (_, requirement))| requirement.join)
        .map(|(i, _)| format!(",query_match_key(p{i}) AS k{i}"))
        .collect::<String>();
    Ok(Some(format!("{inline}, properties AS NOT MATERIALIZED (SELECT i.ord,i.branch,i.seq{columns} FROM inline i {join}{tail}),
      events AS {materialized} (SELECT properties.*{keys} FROM properties)")))
}

struct Sort {
    raw: String,
    descending: bool,
    integer: bool,
}

impl Sort {
    fn sql(&self) -> String {
        if self.integer {
            self.raw.clone()
        } else {
            format!("query_scalar_key({})", self.raw)
        }
    }
}

fn sorting(query: &QuerySpec, compiler: &Compiler<'_>) -> Vec<Sort> {
    let mut keys = Vec::new();
    for order in &query.order_by {
        let descending = order.direction == TimelineQueryDirection::Descending;
        match &order.key {
            QueryOrderKey::Position => {
                keys.push(Sort {
                    raw: "r.ord".into(),
                    descending,
                    integer: true,
                });
                keys.push(Sort {
                    raw: "r.seq".into(),
                    descending,
                    integer: true,
                });
            }
            QueryOrderKey::Field { path } => keys.push(Sort {
                raw: compiler.column("r", path),
                descending,
                integer: false,
            }),
            QueryOrderKey::Count => keys.push(Sort {
                raw: "r.total".into(),
                descending,
                integer: true,
            }),
        }
    }
    if matches!(query.select, QuerySelect::Count) {
        keys.extend(query.group_by.iter().map(|path| Sort {
            raw: compiler.column("r", path),
            descending: false,
            integer: false,
        }));
    } else {
        keys.push(Sort {
            raw: "r.ord".into(),
            descending: false,
            integer: true,
        });
        keys.push(Sort {
            raw: "r.seq".into(),
            descending: false,
            integer: true,
        });
    }
    keys
}

fn after(
    compiler: &mut Compiler<'_>,
    keys: &[Sort],
    cursor: Option<&QueryCursor>,
    binding: &str,
) -> Result<String> {
    let Some(cursor) = cursor else {
        return Ok("1".into());
    };
    if cursor.binding != binding || cursor.keys.len() != keys.len() {
        return Err(AgentError::InvalidInput(
            "query cursor belongs to another query or scope".into(),
        ));
    }
    let mut equals = Vec::new();
    let mut choices = Vec::new();
    for (key, value) in keys.iter().zip(&cursor.keys) {
        let encoded = value.scalar_key()?;
        let value = if key.integer {
            let QueryValue::Value { value } = value else {
                return Err(AgentError::InvalidInput(
                    "invalid position in query cursor".into(),
                ));
            };
            let integer = value
                .as_u64()
                .and_then(|value| i64::try_from(value).ok())
                .ok_or_else(|| {
                    AgentError::InvalidInput("invalid position in query cursor".into())
                })?;
            compiler.bind(integer)
        } else {
            compiler.bind(SqlValue::Blob(encoded))
        };
        let field = key.sql();
        let relation = if key.descending { "<" } else { ">" };
        let prefix = if equals.is_empty() {
            String::new()
        } else {
            format!("{} AND ", equals.join(" AND "))
        };
        choices.push(format!("({prefix}{field}{relation}{value})"));
        equals.push(format!("{field}={value}"));
    }
    Ok(choices.join(" OR "))
}

fn selected_properties(
    connection: &Connection,
    scope: &TimelineReadScope,
    positions: &[(usize, u64)],
    fields: &[&str],
    expand_outputs: bool,
    #[cfg(feature = "testing")] statistics: &Statistics,
) -> Result<Vec<Vec<QueryValue>>> {
    if fields.iter().all(|field| {
        matches!(
            *field,
            "position" | "position.sequence" | "position.branch_id"
        )
    }) {
        return Ok(positions
            .iter()
            .map(|&(ordinal, sequence)| {
                let branch = &scope.segments[ordinal].branch_id;
                fields
                    .iter()
                    .map(|field| QueryValue::Value {
                        value: match *field {
                            "position.sequence" => serde_json::json!(sequence),
                            "position.branch_id" => serde_json::json!(branch),
                            "position" => {
                                serde_json::json!({"branch_id": branch, "sequence": sequence})
                            }
                            _ => unreachable!("selected position field"),
                        },
                    })
                    .collect()
            })
            .collect());
    }
    let mut compiler = Compiler {
        fields: Vec::new(),
        parameters: Vec::new(),
        alias: 0,
        position_after: None,
        relation_scope: false,
        candidate_limit: None,
        inline_text: Vec::new(),
        text_candidates: Vec::new(),
        prefixes: Vec::new(),
        direct_relations: false,
        expand_outputs,
        physical_candidates: None,
        physical_ids: None,
        physical_kinds: None,
        candidate_index: "timeline_events_by_kind",
        candidate_field_order: None,
        resolved_relations: Vec::new(),
    };
    let point = TimelineReadScope {
        key: scope.key.clone(),
        through: scope.through,
        segments: positions
            .iter()
            .map(
                |&(ordinal, sequence)| dim_agent_runtime::TimelineReadSegment {
                    branch_id: scope.segments[ordinal].branch_id.clone(),
                    from: sequence,
                    through: sequence,
                    stored_through: sequence,
                    tail: Vec::new(),
                },
            )
            .collect(),
    };
    let base = compiler.base(&point, "1");
    let columns=fields.iter().map(|field| {
        if let Some((array,remaining))=field.split_once("[]") {
            let array=compiler.inline(array,"b",false);
            let remaining=compiler.bind(json_path(remaining.trim_start_matches('.')));
            format!("CASE WHEN json_type({array})='array' THEN
              (SELECT json_group_array(json_object('present',json(value IS NOT NULL),'value',json(value)))
               FROM (SELECT (({array} -> ('$[' || e.key || ']')) -> {remaining}) AS value FROM json_each({array}) e)) END")
        } else { compiler.inline(field,"b",false) }
    }).collect::<Vec<_>>().join(",");
    let sql = format!("{base} SELECT {columns} FROM base b ORDER BY b.ord");
    let mut statement = connection.prepare(&sql).map_err(error)?;
    let encoded = statement
        .query_map(params_from_iter(&compiler.parameters), |row| {
            (0..fields.len())
                .map(|i| row.get::<_, Option<String>>(i))
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(error)?;
    #[cfg(feature = "testing")]
    record_statement_with_rows(
        statistics,
        connection,
        &statement,
        &sql,
        &compiler.parameters,
        encoded.len(),
        "selected_properties",
    )?;
    if encoded.len() != positions.len() {
        return Err(error("selected property positions are missing"));
    }
    encoded
        .into_iter()
        .map(|encoded| {
            fields
                .iter()
                .zip(encoded)
                .map(|(field, encoded)| {
                    if !field.contains("[]") {
                        return property(encoded).map_err(error);
                    }
                    let Some(encoded) = encoded else {
                        return Ok(QueryValue::Missing);
                    };
                    #[derive(serde::Deserialize)]
                    struct Element {
                        present: u8,
                        value: Value,
                    }
                    let elements: Vec<Element> = serde_json::from_str(&encoded).map_err(error)?;
                    Ok(QueryValue::Elements {
                        values: elements
                            .into_iter()
                            .map(|element| {
                                if element.present != 0 {
                                    QueryValue::Value {
                                        value: element.value,
                                    }
                                } else {
                                    QueryValue::Missing
                                }
                            })
                            .collect(),
                    })
                })
                .collect()
        })
        .collect()
}

fn kind_positions(
    connection: &Connection,
    scope: &TimelineReadScope,
    query: &QuerySpec,
    page: Option<&QueryPage>,
    cancel: &CancellationToken,
    #[cfg(feature = "testing")] statistics: &Statistics,
) -> Result<Option<QueryResult>> {
    let [segment] = scope.segments.as_slice() else {
        return Ok(None);
    };
    let QuerySelect::Fields { fields } = &query.select else {
        return Ok(None);
    };
    let Some(page) = page else { return Ok(None) };
    if !segment.tail.is_empty()
        || !query.group_by.is_empty()
        || query.pick.is_some()
        || !fields.iter().all(|field| {
            matches!(
                field.as_str(),
                "position" | "position.sequence" | "position.branch_id"
            )
        })
        || !matches!(query.order_by.as_slice(), [] | [_])
        || query
            .order_by
            .first()
            .is_some_and(|order| order.key != QueryOrderKey::Position)
    {
        return Ok(None);
    }
    let Some(filter @ (QueryFilter::In { .. } | QueryFilter::Compare { .. })) = &query.filter
    else {
        return Ok(None);
    };
    let Some(values) = kind_values(filter) else {
        return Ok(None);
    };
    let Some(kinds) = values
        .iter()
        .map(Value::as_str)
        .collect::<Option<std::collections::BTreeSet<_>>>()
    else {
        return Ok(None);
    };
    if kinds.len() > 32 {
        return Ok(None);
    }
    let binding = scope.query_binding(query)?;
    let mut compiler = Compiler::new(query);
    let keys = sorting(query, &compiler);
    after(&mut compiler, &keys, page.after.as_ref(), &binding)?;
    let descending = keys[0].descending;
    let mut low = segment.from;
    let mut high = segment.through.min(segment.stored_through);
    if let Some(cursor) = &page.after {
        let [
            QueryValue::Value { value: ordinal },
            QueryValue::Value { value: sequence },
            ..,
        ] = cursor.keys.as_slice()
        else {
            unreachable!("validated position cursor")
        };
        if ordinal.as_u64() != Some(0)
            || cursor
                .keys
                .as_chunks::<2>()
                .0
                .iter()
                .any(|pair| pair != &cursor.keys[..2])
        {
            return Ok(None);
        }
        let sequence = sequence.as_u64().expect("validated position cursor");
        if descending {
            high = high.min(sequence.saturating_sub(1));
        } else {
            low = low.max(sequence.saturating_add(1));
        }
    }
    let limit = page.limit.get().saturating_add(1).min(i64::MAX as u64);
    let mut positions = std::collections::BTreeSet::new();
    if low <= high {
        for kind in kinds {
            cancelled(cancel)?;
            let packed = matches!(kind, "step/text" | "step/thinking");
            let lower = if packed {
                "coalesce((SELECT sequence FROM timeline_events WHERE session_id=?1 AND branch_id=?2 AND sequence<=?4 ORDER BY sequence DESC LIMIT 1),?4)"
            } else {
                "?4"
            };
            let last = if packed { "last_sequence" } else { "sequence" };
            let direction = if descending { "DESC" } else { "ASC" };
            let sql = format!(
                "SELECT sequence,{last} FROM timeline_events INDEXED BY timeline_events_by_kind WHERE session_id=?1 AND branch_id=?2 AND kind=?3 AND sequence BETWEEN {lower} AND ?5 ORDER BY sequence {direction} LIMIT ?6"
            );
            let parameters = vec![
                scope.key.session_id.clone().into(),
                segment.branch_id.clone().into(),
                SqlValue::Text(kind.into()),
                (low as i64).into(),
                (high as i64).into(),
                (limit as i64).into(),
            ];
            let mut statement = connection.prepare_cached(&sql).map_err(error)?;
            #[cfg(feature = "testing")]
            for status in [
                rusqlite::StatementStatus::VmStep,
                rusqlite::StatementStatus::FullscanStep,
                rusqlite::StatementStatus::Sort,
                rusqlite::StatementStatus::AutoIndex,
            ] {
                statement.reset_status(status);
            }
            let mut rows = statement
                .query(params_from_iter(&parameters))
                .map_err(error)?;
            let mut remaining = limit;
            while remaining > 0 {
                let Some(row) = rows.next().map_err(error)? else {
                    break;
                };
                let start = (row.get::<_, i64>(0).map_err(error)? as u64).max(low);
                let end = (row.get::<_, i64>(1).map_err(error)? as u64).min(high);
                if start > end {
                    continue;
                }
                let count = remaining.min(end - start + 1);
                if descending {
                    positions.extend(end - count + 1..=end);
                } else {
                    positions.extend(start..start + count);
                }
                remaining -= count;
            }
            drop(rows);
            #[cfg(feature = "testing")]
            record_statement(
                statistics,
                connection,
                &statement,
                &sql,
                &parameters,
                "kind_positions",
            )?;
        }
    }
    let mut positions: Vec<_> = positions.into_iter().collect();
    if descending {
        positions.reverse();
    }
    let more = positions.len() as u64 > page.limit.get();
    positions.truncate(usize::try_from(page.limit.get()).unwrap_or(usize::MAX));
    let next = if more {
        positions.last().map(|sequence| QueryCursor {
            binding,
            keys: keys
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|_| {
                    [
                        QueryValue::Value { value: 0.into() },
                        QueryValue::Value {
                            value: (*sequence).into(),
                        },
                    ]
                })
                .collect(),
        })
    } else {
        None
    };
    let positions: Vec<_> = positions
        .into_iter()
        .map(|sequence| (0, sequence))
        .collect();
    let fields: Vec<_> = fields.iter().map(String::as_str).collect();
    let rows = selected_properties(
        connection,
        scope,
        &positions,
        &fields,
        false,
        #[cfg(feature = "testing")]
        statistics,
    )?
    .into_iter()
    .map(|values| QueryRow {
        group: Vec::new(),
        values,
    })
    .collect();
    Ok(Some(QueryResult {
        result: QueryOutput::Rows { rows },
        next,
    }))
}

fn position_events(
    connection: &Connection,
    scope: &TimelineReadScope,
    query: &QuerySpec,
    page: Option<&QueryPage>,
    reader: &mut Reader,
    cancel: &CancellationToken,
    #[cfg(feature = "testing")] statistics: &Statistics,
) -> Result<Option<QueryResult>> {
    let [segment] = scope.segments.as_slice() else {
        return Ok(None);
    };
    let Some(QueryFilter::In {
        value: QueryOperand::Field { path },
        values,
    }) = &query.filter
    else {
        return Ok(None);
    };
    if path != "position.sequence"
        || !matches!(query.select, QuerySelect::Events)
        || !query.group_by.is_empty()
        || query.pick.is_some()
        || !query.order_by.is_empty()
        || !segment.tail.is_empty()
        || values.len() > 128
        || page.is_none_or(|page| page.after.is_some() || page.limit.get() < values.len() as u64)
    {
        return Ok(None);
    }
    let Some(mut positions) = values.iter().map(Value::as_u64).collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    positions.sort_unstable();
    positions.dedup();
    let positions: Vec<_> = positions
        .into_iter()
        .filter(|sequence| {
            *sequence >= segment.from && *sequence <= segment.through.min(segment.stored_through)
        })
        .map(|sequence| (0, sequence))
        .collect();
    let mut events = Vec::with_capacity(positions.len());
    if !positions.is_empty() {
        for mut wire in selected_wires(
            connection,
            scope,
            &positions,
            #[cfg(feature = "testing")]
            statistics,
        )? {
            let event = loop {
                cancelled(cancel)?;
                match reader.decode(connection, &scope.key.session_id, wire)? {
                    Ok(record) => break record.event,
                    Err(pending) => {
                        wire = pending;
                        reader.begin_hold();
                    }
                }
            };
            events.push(QueryEvent {
                group: Vec::new(),
                position: TimelinePosition {
                    branch_id: segment.branch_id.clone(),
                    sequence: event.sequence,
                },
                event,
            });
        }
    }
    Ok(Some(QueryResult {
        result: QueryOutput::Events { events },
        next: None,
    }))
}

pub(super) fn execute(
    connection: &mut Connection,
    scope: &TimelineReadScope,
    query: &QuerySpec,
    page: Option<&QueryPage>,
    reader: &mut Reader,
    cancel: &CancellationToken,
    #[cfg(feature = "testing")] statistics: &Statistics,
) -> Result<QueryResult> {
    cancelled(cancel)?;
    query.validate(page)?;
    scope.validate_tails()?;
    for segment in &scope.segments {
        let stored: i64 = connection
            .query_row(
                "SELECT sequence FROM timeline_branches WHERE session_id=?1 AND branch_id=?2",
                params![scope.key.session_id, segment.branch_id],
                |row| row.get(0),
            )
            .map_err(error)?;
        if segment.stored_through.min(segment.through) > stored as u64 {
            return Err(error("property read exceeds stored history"));
        }
    }
    if let Some(result) = kind_positions(
        connection,
        scope,
        query,
        page,
        cancel,
        #[cfg(feature = "testing")]
        statistics,
    )? {
        return Ok(result);
    }
    if let Some(result) = position_events(
        connection,
        scope,
        query,
        page,
        reader,
        cancel,
        #[cfg(feature = "testing")]
        statistics,
    )? {
        return Ok(result);
    }
    let binding = scope.query_binding(query)?;
    let mut compiler = Compiler::new(query);
    let mut related = Vec::new();
    if let Some(filter) = &query.filter {
        related_filters(filter, &mut related, &compiler.resolved_relations);
    }
    compiler.direct_relations = scope.segments.iter().all(|segment| {
        segment.tail.iter().all(|event| {
            related.iter().all(|filter| {
                kind_values(filter).is_some_and(|kinds| {
                    !kinds
                        .iter()
                        .any(|kind| kind.as_str() == Some(event.kind.key()))
                })
            })
        })
    });
    compiler.relation_scope = !related.is_empty();
    let keys = sorting(query, &compiler);
    let after = after(
        &mut compiler,
        &keys,
        page.and_then(|page| page.after.as_ref()),
        &binding,
    )?;
    if query.group_by.is_empty()
        && query.pick.is_none()
        && (query.order_by.is_empty()
            || matches!(
                query.order_by.first().map(|order| &order.key),
                Some(QueryOrderKey::Position)
            ))
        && let Some(cursor) = page.and_then(|page| page.after.as_ref())
    {
        let [
            QueryValue::Value { value: ordinal },
            QueryValue::Value { value: sequence },
            ..,
        ] = cursor.keys.as_slice()
        else {
            unreachable!("validated position cursor")
        };
        compiler.position_after = Some((
            ordinal.as_u64().unwrap(),
            sequence.as_u64().unwrap(),
            keys[0].descending,
        ));
    }
    if query.group_by.is_empty()
        && matches!(
            query.select,
            QuerySelect::Fields { .. } | QuerySelect::Events
        )
        && query
            .order_by
            .iter()
            .all(|order| matches!(order.key, QueryOrderKey::Position))
        && (!related.is_empty()
            || query
                .filter
                .as_ref()
                .is_none_or(|filter| compiler.physical_form_exists(filter, false)))
    {
        let descending = match query.pick {
            Some(QueryPick::Last) => true,
            Some(QueryPick::First) => false,
            None => keys[0].descending,
        };
        compiler.candidate_limit = Some((
            if query.pick.is_some() {
                1
            } else {
                page.expect("row queries have a page")
                    .limit
                    .get()
                    .saturating_add(1)
            },
            descending,
        ));
    }
    if query.group_by.is_empty()
        && query.pick.is_none()
        && matches!(
            query.select,
            QuerySelect::Fields { .. } | QuerySelect::Events
        )
        && page.is_some_and(|page| page.after.is_none())
        && let [first, last] = query.order_by.as_slice()
        && matches!(&first.key, QueryOrderKey::Field { path } if path == "data.current.at.sequence")
        && last.key == QueryOrderKey::Position
        && first.direction == last.direction
        && let Some(filter) = &query.filter
        && kind_values(filter)
            .is_some_and(|kinds| kinds == [serde_json::json!("context-usage/recovered")])
        && equality_values(filter, "data.epoch")
            .is_some_and(|values| values.len() == 1 && values[0].is_string())
        && equality_values(filter, "data.current.at.branch")
            .is_some_and(|values| values.len() == 1 && values[0].as_u64().is_some())
        && compiler.physical_form_exists(filter, false)
    {
        let descending = first.direction == TimelineQueryDirection::Descending;
        compiler.candidate_limit = Some((
            page.expect("a scalar-key page")
                .limit
                .get()
                .saturating_add(1),
            descending,
        ));
        compiler.candidate_field_order = Some(descending);
    }
    if query.group_by.is_empty()
        && matches!(query.select, QuerySelect::Count | QuerySelect::Exists)
        && scope.segments.iter().all(|segment| segment.tail.is_empty())
    {
        let predicate = query.filter.as_ref().map_or(Some("1".into()), |filter| {
            compiler.physical_filter(filter, false)
        });
        if let Some(predicate) = predicate {
            let physical = compiler.physical(scope, &predicate);
            let count = matches!(query.select, QuerySelect::Count);
            let expression = if count {
                "(SELECT coalesce(sum(min(last_sequence,hi)-max(sequence,lo)+1),0) FROM physical)"
            } else {
                "EXISTS(SELECT 1 FROM physical)"
            };
            let sql = format!("{physical} SELECT {expression}");
            let mut statement = connection.prepare(&sql).map_err(error)?;
            let value: i64 = statement
                .query_row(params_from_iter(&compiler.parameters), |row| row.get(0))
                .map_err(error)?;
            #[cfg(feature = "testing")]
            record_statement(
                statistics,
                connection,
                &statement,
                &sql,
                &compiler.parameters,
                "scalar",
            )?;
            return Ok(QueryResult {
                result: if count {
                    QueryOutput::Count {
                        count: value as u64,
                    }
                } else {
                    QueryOutput::Exists { exists: value != 0 }
                },
                next: None,
            });
        }
        compiler.parameters.clear();
    }
    let mut temporary = Temporary {
        connection,
        names: Vec::new(),
    };
    let Some(source) = sources(
        scope,
        query,
        &mut compiler,
        &mut temporary,
        reader,
        cancel,
        #[cfg(feature = "testing")]
        statistics,
    )?
    else {
        return Ok(QueryResult {
            result: match query.select {
                QuerySelect::Events => QueryOutput::Events { events: Vec::new() },
                _ => QueryOutput::Rows { rows: Vec::new() },
            },
            next: None,
        });
    };
    let connection = &*temporary.connection;
    let filter = match &query.filter {
        Some(filter) => {
            let parameters = compiler.parameters.len();
            let complete = related.is_empty()
                && scope.segments.iter().all(|segment| segment.tail.is_empty())
                && kind_values(filter).is_some_and(|kinds| {
                    kinds
                        .iter()
                        .all(|kind| !matches!(kind.as_str(), Some("step/text" | "step/thinking")))
                })
                && compiler.physical_filter(filter, false).is_some();
            compiler.parameters.truncate(parameters);
            if complete {
                "1".to_owned()
            } else {
                compiler.filter(filter, "a", "a", None, None)
            }
        }
        None => "1".to_owned(),
    };
    let filtered = format!("{source}, filtered AS (SELECT a.* FROM events a WHERE {filter})");
    if query.group_by.is_empty()
        && matches!(
            query.select,
            QuerySelect::Count | QuerySelect::Exists | QuerySelect::Characters { .. }
        )
    {
        let expression = match &query.select {
            QuerySelect::Characters { field } => format!(
                "(SELECT coalesce(sum(query_characters({})),0) FROM filtered f)",
                compiler.column("f", field)
            ),
            QuerySelect::Count => "(SELECT count(*) FROM filtered)".into(),
            _ => "EXISTS(SELECT 1 FROM filtered)".into(),
        };
        let sql = format!("{filtered} SELECT {expression}");
        let mut statement = connection.prepare(&sql).map_err(error)?;
        let value: i64 = statement
            .query_row(params_from_iter(&compiler.parameters), |row| row.get(0))
            .map_err(error)?;
        #[cfg(feature = "testing")]
        record_statement(
            statistics,
            connection,
            &statement,
            &sql,
            &compiler.parameters,
            "scalar",
        )?;
        return Ok(QueryResult {
            result: if matches!(
                query.select,
                QuerySelect::Count | QuerySelect::Characters { .. }
            ) {
                QueryOutput::Count {
                    count: value as u64,
                }
            } else {
                QueryOutput::Exists { exists: value != 0 }
            },
            next: None,
        });
    }
    let grouped = !query.group_by.is_empty() || query.pick.is_some();
    let results = if query.group_by.is_empty() && query.pick.is_some() {
        let direction = if query.pick == Some(QueryPick::Last) {
            "DESC"
        } else {
            "ASC"
        };
        format!(
            "{filtered}, results AS (SELECT *,1 AS total FROM filtered ORDER BY ord {direction},seq {direction} LIMIT 1)"
        )
    } else if grouped {
        let group = query
            .group_by
            .iter()
            .map(|path| format!("query_scalar_key({})", compiler.column("f", path)))
            .collect::<Vec<_>>()
            .join(",");
        let partition = if group.is_empty() {
            String::new()
        } else {
            format!("PARTITION BY {group}")
        };
        let direction = if query.pick == Some(QueryPick::Last) {
            "DESC"
        } else {
            "ASC"
        };
        let group_values = query
            .group_by
            .iter()
            .enumerate()
            .map(|(i, path)| {
                format!(
                    ",first_value({}) OVER({partition} ORDER BY f.ord,f.seq) AS g{i}",
                    compiler.column("f", path)
                )
            })
            .collect::<String>();
        format!("{filtered}, ranked AS (SELECT f.*{group_values},count(*) OVER({partition}) AS total,
          row_number() OVER({partition} ORDER BY f.ord {direction},f.seq {direction}) AS rank FROM filtered f),
          results AS (SELECT * FROM ranked WHERE rank=1)")
    } else {
        format!("{filtered}, results AS (SELECT *,1 AS total FROM filtered)")
    };
    let page = page.expect("row queries have a page");
    let order = keys
        .iter()
        .map(|key| {
            format!(
                "{} {}",
                key.sql(),
                if key.descending { "DESC" } else { "ASC" }
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let group = query
        .group_by
        .iter()
        .enumerate()
        .map(|(i, _)| format!(",r.g{i}"))
        .collect::<String>();
    let key_columns = keys
        .iter()
        .map(|key| {
            format!(
                ",{}",
                if key.integer {
                    format!("CAST({} AS TEXT)", key.raw)
                } else {
                    key.raw.clone()
                }
            )
        })
        .collect::<String>();
    let limit = compiler.bind(page.limit.get().saturating_add(1).min(i64::MAX as u64) as i64);
    let sql = format!(
        "{results} SELECT r.ord,r.seq,r.total{group}{key_columns} FROM results r WHERE ({after}) ORDER BY {order} LIMIT {limit}"
    );
    let mut statement = connection.prepare(&sql).map_err(error)?;
    let mut selected = statement
        .query(params_from_iter(&compiler.parameters))
        .map_err(error)?;
    let mut rows = Vec::new();
    let mut events = Vec::new();
    let mut last = None;
    let mut more = false;
    let mut count = 0;
    let mut positions = Vec::new();
    while let Some(row) = selected.next().map_err(error)? {
        cancelled(cancel)?;
        if count == page.limit.get() {
            more = true;
            break;
        }
        count += 1;
        let ordinal = row.get::<_, i64>(0).map_err(error)? as usize;
        let sequence = row.get::<_, i64>(1).map_err(error)? as u64;
        let total = row.get::<_, i64>(2).map_err(error)? as u64;
        let group = (0..query.group_by.len())
            .map(|i| property(row.get(3 + i)?))
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        let cursor_keys = (0..keys.len())
            .map(|i| property(row.get(3 + query.group_by.len() + i)?))
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?;
        last = Some(QueryCursor {
            binding: binding.clone(),
            keys: cursor_keys,
        });
        positions.push((ordinal, sequence, total, group));
    }
    drop(selected);
    #[cfg(feature = "testing")]
    record_statement(
        statistics,
        connection,
        &statement,
        &sql,
        &compiler.parameters,
        "selection",
    )?;
    let inline_fields: Vec<_> = if let QuerySelect::Fields { fields } = &query.select {
        fields
            .iter()
            .filter(|field| !references(field))
            .map(String::as_str)
            .collect()
    } else {
        Vec::new()
    };
    let mut properties = Vec::new();
    if !inline_fields.is_empty() {
        let stored: Vec<_> = positions
            .iter()
            .filter(|&&(ordinal, sequence, _, _)| {
                sequence <= scope.segments[ordinal].stored_through
            })
            .map(|&(ordinal, sequence, _, _)| (ordinal, sequence))
            .collect();
        for batch in stored.chunks(128) {
            cancelled(cancel)?;
            let values = selected_properties(
                connection,
                scope,
                batch,
                &inline_fields,
                compiler.expand_outputs,
                #[cfg(feature = "testing")]
                statistics,
            )?;
            properties.extend(values);
        }
    }
    let mut properties = properties.into_iter();
    let needs_wires = match &query.select {
        QuerySelect::Events => true,
        QuerySelect::Fields { fields } => fields.iter().any(|field| references(field)),
        _ => false,
    };
    let stored_events = if needs_wires {
        positions
            .iter()
            .filter(|&&(ordinal, sequence, _, _)| {
                sequence <= scope.segments[ordinal].stored_through
            })
            .map(|&(ordinal, sequence, _, _)| (ordinal, sequence))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut batches = stored_events.chunks(128);
    let mut wires = Vec::new().into_iter();
    for (ordinal, sequence, total, group) in positions {
        cancelled(cancel)?;
        let segment = &scope.segments[ordinal];
        let tail = if sequence > segment.stored_through {
            Some(
                segment
                    .tail
                    .iter()
                    .find(|event| event.sequence == sequence)
                    .ok_or_else(|| error("selected tail event is missing"))?,
            )
        } else {
            None
        };
        match &query.select {
            QuerySelect::Count => rows.push(QueryRow {
                group,
                values: vec![QueryValue::Value {
                    value: total.into(),
                }],
            }),
            QuerySelect::Fields { fields } => {
                let mut values = Vec::with_capacity(fields.len());
                let mut wire = None;
                let inline = if tail.is_some() || inline_fields.is_empty() {
                    Vec::new()
                } else {
                    properties
                        .next()
                        .expect("stored property rows preserve selection order")
                };
                let mut inline = inline.into_iter();
                for field in fields {
                    values.push(if let Some(event) = tail {
                        event_property(event, &segment.branch_id, field)?
                    } else if references(field) {
                        if wire.is_none() {
                            if wires.len() == 0 {
                                wires = selected_wires(
                                    connection,
                                    scope,
                                    batches.next().expect("stored event batch"),
                                    #[cfg(feature = "testing")]
                                    statistics,
                                )?
                                .into_iter();
                            }
                            wire = Some(
                                wires
                                    .next()
                                    .expect("selected wires preserve stored position order"),
                            );
                        }
                        project_wire(
                            connection,
                            &scope.key.session_id,
                            reader,
                            wire.as_ref().expect("loaded wire"),
                            field,
                            cancel,
                        )?
                    } else {
                        inline
                            .next()
                            .expect("selected inline fields preserve their order")
                    });
                }
                rows.push(QueryRow { group, values });
            }
            QuerySelect::Events => {
                let event = if let Some(event) = tail {
                    (*event).clone()
                } else {
                    if wires.len() == 0 {
                        wires = selected_wires(
                            connection,
                            scope,
                            batches.next().expect("stored event batch"),
                            #[cfg(feature = "testing")]
                            statistics,
                        )?
                        .into_iter();
                    }
                    let mut wire = wires
                        .next()
                        .expect("selected wires preserve stored position order");
                    loop {
                        cancelled(cancel)?;
                        match reader.decode(connection, &scope.key.session_id, wire)? {
                            Ok(record) => break record.event,
                            Err(pending) => {
                                wire = pending;
                                reader.begin_hold();
                            }
                        }
                    }
                };
                events.push(QueryEvent {
                    group,
                    position: TimelinePosition {
                        branch_id: segment.branch_id.clone(),
                        sequence,
                    },
                    event,
                });
            }
            QuerySelect::Exists | QuerySelect::Characters { .. } => {
                unreachable!("scalar queries return before row selection")
            }
        }
    }
    Ok(QueryResult {
        result: if matches!(query.select, QuerySelect::Events) {
            QueryOutput::Events { events }
        } else {
            QueryOutput::Rows { rows }
        },
        next: if more { last } else { None },
    })
}
