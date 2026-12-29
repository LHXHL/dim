use dim_agent_types::TimelinePosition;
use serde::{Deserialize, Serialize};
use std::marker::PhantomData;

mod evaluate;
mod properties;
pub use evaluate::{
    evaluate_timeline_query, evaluate_timeline_query_with_filter, text_candidate_terms,
};
pub use properties::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimelineQueryScope {
    Branch,
    Chain,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimelineQueryDirection {
    #[default]
    Ascending,
    Descending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowQuery;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScalarQuery;

#[derive(Debug, Clone, PartialEq)]
pub struct TypedQuery<K> {
    spec: QuerySpec,
    page: Option<QueryPage>,
    kind: PhantomData<K>,
}

impl TypedQuery<RowQuery> {
    pub fn rows(spec: QuerySpec, page: QueryPage) -> Self {
        Self {
            spec,
            page: Some(page),
            kind: PhantomData,
        }
    }

    pub fn events(filter: Option<QueryFilter>, page: QueryPage) -> Self {
        Self::rows(
            QuerySpec {
                filter,
                select: QuerySelect::Events,
                group_by: Vec::new(),
                pick: None,
                order_by: Vec::new(),
            },
            page,
        )
    }

    pub fn required_page(&self) -> &QueryPage {
        self.page.as_ref().expect("row query holds a page")
    }
}

impl TypedQuery<ScalarQuery> {
    pub fn scalar(spec: QuerySpec) -> Self {
        Self {
            spec,
            page: None,
            kind: PhantomData,
        }
    }

    pub fn count(filter: Option<QueryFilter>) -> Self {
        Self::scalar(QuerySpec {
            filter,
            select: QuerySelect::Count,
            group_by: Vec::new(),
            pick: None,
            order_by: Vec::new(),
        })
    }

    pub fn exists(filter: Option<QueryFilter>) -> Self {
        Self::scalar(QuerySpec {
            filter,
            select: QuerySelect::Exists,
            group_by: Vec::new(),
            pick: None,
            order_by: Vec::new(),
        })
    }

    pub fn characters(field: impl Into<String>, filter: Option<QueryFilter>) -> Self {
        Self::scalar(QuerySpec {
            filter,
            select: QuerySelect::Characters {
                field: field.into(),
            },
            group_by: Vec::new(),
            pick: None,
            order_by: Vec::new(),
        })
    }
}

impl<K> TypedQuery<K> {
    pub fn spec(&self) -> &QuerySpec {
        &self.spec
    }

    pub fn page(&self) -> Option<&QueryPage> {
        self.page.as_ref()
    }

    pub fn into_parts(self) -> (QuerySpec, Option<QueryPage>) {
        (self.spec, self.page)
    }

    pub fn into_timeline_query(
        self,
        scope: TimelineQueryScope,
        from: Option<TimelinePosition>,
        through: Option<u64>,
    ) -> TimelineQuery {
        TimelineQuery {
            scope,
            from,
            through,
            include_publishing: false,
            query: self.spec,
            page: self.page,
        }
    }
}
