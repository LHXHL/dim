use crate::host::{CancelledFn, HostError, HostFuture, read_until_cancelled};
use dim_agent_runtime::PublicService;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptText {
    pub text: Option<String>,
}

#[derive(Debug, serde::Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PromptSettingsError {
    #[error("{message}")]
    Failed { message: String },
    #[error("{message}")]
    Cancelled { message: String },
}

impl From<HostError> for PromptSettingsError {
    fn from(error: HostError) -> Self {
        match error {
            HostError::Cancelled(message) => Self::Cancelled { message },
            HostError::Failed { message, .. } => Self::Failed { message },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptTexts {
    pub base: Option<String>,
    pub skills: Option<String>,
}

pub trait PromptSettingsRead: Send + Sync + 'static {
    fn texts(&self, cancel: CancellationToken) -> HostFuture<'_, PromptTexts> {
        Box::pin(async move {
            Ok(PromptTexts {
                base: self.base(cancel.clone()).await?,
                skills: self.skills(cancel).await?,
            })
        })
    }
    fn base(&self, _cancel: CancellationToken) -> HostFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn summary(&self, _cancel: CancellationToken) -> HostFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn skills(&self, _cancel: CancellationToken) -> HostFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }
}

pub struct PromptSettings(Arc<dyn PromptSettingsRead>);

impl PromptSettings {
    pub fn new(read: Arc<dyn PromptSettingsRead>) -> Self {
        Self(read)
    }

    pub fn fixed(base: Option<String>, summary: Option<String>, skills: Option<String>) -> Self {
        struct Fixed {
            base: Option<String>,
            summary: Option<String>,
            skills: Option<String>,
        }
        impl PromptSettingsRead for Fixed {
            fn texts(&self, _: CancellationToken) -> HostFuture<'_, PromptTexts> {
                let texts = PromptTexts {
                    base: self.base.clone(),
                    skills: self.skills.clone(),
                };
                Box::pin(async move { Ok(texts) })
            }
            fn base(&self, _: CancellationToken) -> HostFuture<'_, Option<String>> {
                let text = self.base.clone();
                Box::pin(async move { Ok(text) })
            }
            fn summary(&self, _: CancellationToken) -> HostFuture<'_, Option<String>> {
                let text = self.summary.clone();
                Box::pin(async move { Ok(text) })
            }
            fn skills(&self, _: CancellationToken) -> HostFuture<'_, Option<String>> {
                let text = self.skills.clone();
                Box::pin(async move { Ok(text) })
            }
        }
        Self(Arc::new(Fixed {
            base,
            summary,
            skills,
        }))
    }
}

impl PublicService for PromptSettings {}

pub(crate) async fn read_texts(
    settings: &PromptSettings,
    cancelled: CancelledFn,
) -> std::result::Result<PromptTexts, PromptSettingsError> {
    read_until_cancelled(
        cancelled,
        || HostError::Cancelled("prompt settings read cancelled".into()),
        |cancel| settings.0.texts(cancel),
    )
    .await
    .map_err(PromptSettingsError::from)
}

#[rutis::service(name = "promptSettings")]
impl PromptSettings {
    pub async fn base(
        &self,
        cancelled: CancelledFn,
    ) -> std::result::Result<PromptText, PromptSettingsError> {
        let text = read_until_cancelled(
            cancelled,
            || HostError::Cancelled("prompt settings read cancelled".into()),
            |cancel| self.0.base(cancel),
        )
        .await
        .map_err(PromptSettingsError::from)?;
        Ok(PromptText { text })
    }

    pub async fn summary(
        &self,
        cancelled: CancelledFn,
    ) -> std::result::Result<PromptText, PromptSettingsError> {
        let text = read_until_cancelled(
            cancelled,
            || HostError::Cancelled("prompt settings read cancelled".into()),
            |cancel| self.0.summary(cancel),
        )
        .await
        .map_err(PromptSettingsError::from)?;
        Ok(PromptText { text })
    }

    pub async fn skills(
        &self,
        cancelled: CancelledFn,
    ) -> std::result::Result<PromptText, PromptSettingsError> {
        let text = read_until_cancelled(
            cancelled,
            || HostError::Cancelled("prompt settings read cancelled".into()),
            |cancel| self.0.skills(cancel),
        )
        .await
        .map_err(PromptSettingsError::from)?;
        Ok(PromptText { text })
    }
}
