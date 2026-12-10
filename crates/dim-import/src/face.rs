use crate::{ImportError, ImportedSession, Refusal, SessionPlan, facts, preview};
use serde::Serialize;
use std::sync::Arc;

pub const NAME: &str = "sessionImport";

#[derive(Debug, Clone, Copy, Default)]
pub struct SessionImport;

#[rutis::service]
impl SessionImport {
    pub async fn preview(&self, request: ImportedSession) -> Result<SessionPlan, FaceError> {
        Ok(preview(&request)?)
    }

    pub async fn apply(&self, request: ImportedSession) -> Result<(), FaceError> {
        facts(&request)?;
        Err(publish_unavailable())
    }
}

#[derive(Debug, Serialize)]
pub struct FaceError {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refusals: Vec<Refusal>,
}

impl std::fmt::Display for FaceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl From<ImportError> for FaceError {
    fn from(error: ImportError) -> Self {
        match error {
            ImportError::Refused { refusals } => Self {
                code: "refused_records",
                message: "import refused one or more records".into(),
                refusals,
            },
            other => Self {
                code: "invalid_transcript",
                message: format!("{other:?}"),
                refusals: Vec::new(),
            },
        }
    }
}

fn publish_unavailable() -> FaceError {
    FaceError {
        code: "publish_unavailable",
        refusals: Vec::new(),
        message: "publishing an imported Session waits for SessionStore (#2455)".into(),
    }
}

impl rutis::Plugin for SessionImport {
    type Deps = ();

    fn name(&self) -> &str {
        "SessionImport"
    }

    async fn apply(&self, ctx: &rutis::Ctx, (): Self::Deps) -> rutis::Result {
        ctx.provide_as::<Self>(Arc::new(Self))?;
        Ok(())
    }
}
