//! Timeline reads of the `store` service. Its other operations are the
//! `#[rutis::service(name = "store")]` blocks of `SessionStore` in
//! `timeline.rs`, `catalog.rs` and `metadata.rs`: Rust callers and other
//! languages call the same methods.

use super::SessionStore;
use dim_agent_runtime::SessionConfig;

#[rutis::service(name = "store")]
impl SessionStore {
    pub async fn session_config(
        &self,
        session_id: &str,
    ) -> dim_agent_runtime::Result<Option<SessionConfig>> {
        use dim_agent_runtime::TimelineStore;
        self.timeline_store().session_config(session_id).await
    }
    pub async fn query(
        &self,
        scope: &dim_agent_runtime::TimelineReadScope,
        query: &dim_agent_runtime::QuerySpec,
        page: Option<dim_agent_runtime::QueryPage>,
    ) -> dim_agent_runtime::Result<dim_agent_runtime::QueryResult> {
        use dim_agent_runtime::TimelineStore;
        self.timeline_store()
            .query(scope, query, page.as_ref())
            .await
    }
}
