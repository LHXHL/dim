use crate::host::{HostError, HostFuture};
use dim_agent_types::ModelId;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const SOURCE: &str = "approval-review";

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalReviewConfig {
    #[serde(default)]
    pub model: Option<ModelId>,
    #[serde(default)]
    pub decision_model: Option<ModelId>,
}

pub trait ApprovalReviewSettingsRead: Send + Sync + 'static {
    fn read(&self, cancel: CancellationToken) -> HostFuture<'_, ApprovalReviewConfig>;
}

pub struct ApprovalReviewSettings(Arc<dyn ApprovalReviewSettingsRead>);

impl ApprovalReviewSettings {
    pub fn new(read: Arc<dyn ApprovalReviewSettingsRead>) -> Self {
        Self(read)
    }

    pub fn fixed(config: ApprovalReviewConfig) -> Self {
        struct Fixed(ApprovalReviewConfig);
        impl ApprovalReviewSettingsRead for Fixed {
            fn read(&self, cancel: CancellationToken) -> HostFuture<'_, ApprovalReviewConfig> {
                let config = self.0.clone();
                Box::pin(async move {
                    if cancel.is_cancelled() {
                        return Err(HostError::Cancelled(
                            "approval review settings read cancelled".into(),
                        ));
                    }
                    Ok(config)
                })
            }
        }
        Self::new(Arc::new(Fixed(config)))
    }

    pub async fn read(&self, cancel: CancellationToken) -> Result<ApprovalReviewConfig, HostError> {
        self.0.read(cancel).await
    }
}

impl Default for ApprovalReviewSettings {
    fn default() -> Self {
        Self::fixed(ApprovalReviewConfig::default())
    }
}
