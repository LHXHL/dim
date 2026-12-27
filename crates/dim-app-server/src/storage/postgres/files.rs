use super::{PostgresStorage, db_error};
use crate::storage::files::{Commit, FileRecords, RemovableOutputs, parse_output_blob_ref};
use dim_agent_capabilities::host::BLOB_REF_PREFIX;
use dim_agent_runtime::Result;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

#[async_trait::async_trait]
impl FileRecords for Arc<PostgresStorage> {
    async fn reserve_file(&self, session: String, id: String, generation: String) -> Result<bool> {
        let inserted = self.client().await?.execute(
            "INSERT INTO session_files(file_id, writer) SELECT $2, $3 FROM agent_sessions WHERE session_id=$1 FOR KEY SHARE",
            &[&session, &id, &generation],
        ).await.map_err(db_error)?;
        Ok(inserted == 1)
    }

    async fn commit_file(&self, session: String, id: String, generation: String) -> Result<Commit> {
        let mut client = self.client().await?;
        let tx = client.transaction().await.map_err(db_error)?;
        if tx
            .query_opt(
                "SELECT 1 FROM agent_sessions WHERE session_id=$1 FOR KEY SHARE",
                &[&session],
            )
            .await
            .map_err(db_error)?
            .is_none()
        {
            return Ok(Commit::SessionGone);
        }
        if tx
            .execute(
                "UPDATE session_files SET writer=NULL WHERE file_id=$1 AND writer=$2",
                &[&id, &generation],
            )
            .await
            .map_err(db_error)?
            == 0
        {
            return Ok(Commit::Superseded);
        }
        tx.execute(
            "INSERT INTO session_file_owners(session_id, file_id) VALUES($1,$2)",
            &[&session, &id],
        )
        .await
        .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(Commit::Owned)
    }

    async fn abandon_file(&self, id: String, generation: String) -> Result<usize> {
        let count = self
            .client()
            .await?
            .execute(
                "UPDATE session_files SET writer=NULL WHERE file_id=$1 AND writer=$2",
                &[&id, &generation],
            )
            .await
            .map_err(db_error)?;
        Ok(usize::from(count == 1))
    }

    async fn register_output(&self, session: String, path: String) -> Result<bool> {
        let row = self.client().await?.query_one(
            "WITH owner AS (SELECT session_id FROM agent_sessions WHERE session_id=$1 FOR KEY SHARE),
             registered AS (INSERT INTO session_output_owners(session_id,path) SELECT session_id,$2 FROM owner ON CONFLICT DO NOTHING)
             SELECT EXISTS(SELECT 1 FROM owner)",
            &[&session, &path],
        ).await.map_err(db_error)?;
        Ok(row.get(0))
    }

    async fn owns_file(&self, session: String, id: String) -> Result<bool> {
        Ok(self
            .client()
            .await?
            .query_opt(
                "SELECT 1 FROM session_file_owners WHERE session_id=$1 AND file_id=$2",
                &[&session, &id],
            )
            .await
            .map_err(db_error)?
            .is_some())
    }

    async fn owns_output(&self, session: String, path: String) -> Result<bool> {
        Ok(self
            .client()
            .await?
            .query_opt(
                "SELECT 1 FROM session_output_owners WHERE session_id=$1 AND path=$2",
                &[&session, &path],
            )
            .await
            .map_err(db_error)?
            .is_some())
    }

    async fn owned_paths(&self, session: String) -> Result<(Vec<String>, Vec<String>)> {
        let row = self.client().await?.query_one(
            "SELECT ARRAY(SELECT file_id FROM session_file_owners WHERE session_id=$1 ORDER BY file_id),
                    ARRAY(SELECT path FROM session_output_owners WHERE session_id=$1 ORDER BY path)", &[&session],
        ).await.map_err(db_error)?;
        Ok((row.get(0), row.get(1)))
    }

    async fn removable_outputs(
        &self,
        session: String,
        own: Option<PathBuf>,
    ) -> Result<RemovableOutputs> {
        let client = self.client().await?;
        let mut local_candidates = BTreeSet::new();
        if let Some(own) = own {
            local_candidates.insert(own);
        }
        let mut blob_candidates = BTreeSet::new();
        for row in client
            .query(
                "SELECT path FROM session_output_owners WHERE session_id=$1",
                &[&session],
            )
            .await
            .map_err(db_error)?
        {
            let path: &str = row.get(0);
            if path.starts_with(BLOB_REF_PREFIX) {
                blob_candidates.insert(path.to_owned());
            } else if let Some(parent) = Path::new(path).parent() {
                local_candidates.insert(parent.to_path_buf());
            }
        }
        let local_paths: Vec<_> = local_candidates
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let local_directories = if local_paths.is_empty() {
            Vec::new()
        } else {
            client
                .query(
                    "SELECT candidate FROM unnest($2::text[]) AS candidate WHERE NOT EXISTS (
                        SELECT 1 FROM session_output_owners WHERE session_id<>$1 AND
                           (path=candidate OR starts_with(lower(path COLLATE \"C\"),lower(candidate COLLATE \"C\") || $3))
                     ) ORDER BY candidate",
                    &[&session, &local_paths, &std::path::MAIN_SEPARATOR_STR],
                )
                .await
                .map_err(db_error)?
                .iter()
                .map(|r| PathBuf::from(r.get::<_, &str>(0)))
                .collect()
        };
        let blob_refs: Vec<_> = blob_candidates.into_iter().collect();
        let blob_keys = if blob_refs.is_empty() {
            Vec::new()
        } else {
            client
                .query(
                    "SELECT candidate FROM unnest($2::text[]) AS candidate WHERE NOT EXISTS (
                        SELECT 1 FROM session_output_owners WHERE session_id<>$1 AND path=candidate
                     ) ORDER BY candidate",
                    &[&session, &blob_refs],
                )
                .await
                .map_err(db_error)?
                .iter()
                .filter_map(|r| {
                    let raw: &str = r.get(0);
                    parse_output_blob_ref(raw).map(str::to_owned)
                })
                .collect()
        };
        Ok(RemovableOutputs {
            local_directories,
            blob_keys,
        })
    }

    async fn claim_unowned(&self, generation: String) -> Result<Vec<String>> {
        let client = self.client().await?;
        client
            .execute(
                "UPDATE session_files SET writer=NULL WHERE node IS NULL AND writer<>$1",
                &[&generation],
            )
            .await
            .map_err(db_error)?;
        Ok(client.query("SELECT file_id FROM session_files f WHERE node IS NULL AND writer IS NULL AND NOT EXISTS (SELECT 1 FROM session_file_owners o WHERE o.file_id=f.file_id)", &[]).await.map_err(db_error)?.iter().map(|r| r.get(0)).collect())
    }

    async fn forget_unowned(&self, id: String) -> Result<()> {
        self.client().await?.execute("DELETE FROM session_files f WHERE file_id=$1 AND writer IS NULL AND NOT EXISTS (SELECT 1 FROM session_file_owners o WHERE o.file_id=f.file_id)", &[&id]).await.map_err(db_error)?;
        Ok(())
    }

    async fn recorded_files(&self, names: Vec<OsString>) -> Result<Vec<bool>> {
        let ids: Vec<_> = names.iter().map(|name| name.to_str()).collect();
        Ok(self.client().await?.query("SELECT EXISTS(SELECT 1 FROM session_files f WHERE f.file_id=n.id) FROM unnest($1::text[]) WITH ORDINALITY n(id,ordinal) ORDER BY n.ordinal", &[&ids]).await.map_err(db_error)?.iter().map(|r| r.get(0)).collect())
    }

    async fn recorded_outputs(&self, refs: Vec<String>) -> Result<Vec<bool>> {
        Ok(self.client().await?.query("SELECT EXISTS(SELECT 1 FROM session_output_owners o WHERE o.path=n.path) FROM unnest($1::text[]) WITH ORDINALITY n(path,ordinal) ORDER BY n.ordinal", &[&refs]).await.map_err(db_error)?.iter().map(|r| r.get(0)).collect())
    }
}
