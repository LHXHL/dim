use crate::{InputMode, UserInput};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingInput {
    pub input_id: String,
    #[serde(with = "crate::safe_integer")]
    pub sequence: u64,
    pub mode: InputMode,
    pub user: Option<UserInput>,
    pub applied: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::optional_non_null"
    )]
    pub has_raw_blocks: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SubmitWarning {
    pub check: String,
    pub message: String,
}
