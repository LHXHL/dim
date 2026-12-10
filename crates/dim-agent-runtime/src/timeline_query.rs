use serde::{Deserialize, Serialize};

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
