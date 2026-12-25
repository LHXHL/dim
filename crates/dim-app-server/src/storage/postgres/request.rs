use super::{
    db_error,
    timeline::{decode, encode, integer},
};
use crate::storage::codec::{self, ContentRow, ListReferences, Node};
use dim_agent_runtime::{AgentError, Result, TimelineTrace};
use dim_agent_types::{EventDraft, EventKind, SystemPrompt, ToolDefinition};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio_postgres::{GenericClient, Transaction};

#[derive(Default)]
pub(super) struct Batch {
    rows: HashMap<String, ContentRow>,
    parents: HashMap<String, Option<String>>,
    roots: HashSet<String>,
}
pub(super) struct Payload {
    pub body: Vec<u8>,
    pub trace: Option<Vec<u8>>,
    pub refs: Option<String>,
}

fn drafts(trace: &mut TimelineTrace) -> impl Iterator<Item = &mut EventDraft> {
    std::iter::once(&mut trace.original)
        .chain(trace.steps.iter_mut().filter_map(|s| s.result.as_mut()))
}

impl Batch {
    fn list(&mut self, kind: &EventKind) -> Result<Option<ListReferences>> {
        let Some(request) = codec::request(kind) else {
            return Ok(None);
        };
        let mut content = Vec::new();
        let refs = codec::encode_list(request, 0, None, None, &mut content, &mut self.parents)?;
        self.roots.extend(roots(&refs).cloned());
        self.rows
            .extend(content.into_iter().map(|row| (row.hash.clone(), row)));
        Ok(Some(refs))
    }

    pub fn pack(&mut self, kind: &EventKind, trace: Option<&TimelineTrace>) -> Result<Payload> {
        let mut refs = vec![self.list(kind)?];
        let mut trace = trace.cloned();
        for draft in trace.iter_mut().flat_map(drafts) {
            if let Some(bare) = codec::bare(&draft.kind) {
                refs.push(self.list(&draft.kind)?);
                draft.kind = bare;
            }
        }
        Ok(Payload {
            body: encode(codec::bare(kind).as_ref().unwrap_or(kind))?,
            trace: trace.as_ref().map(encode).transpose()?,
            refs: refs
                .iter()
                .any(Option::is_some)
                .then(|| serde_json::to_string(&refs))
                .transpose()
                .map_err(|e| AgentError::Storage(e.to_string()))?,
        })
    }

    pub async fn write(self, tx: &Transaction<'_>, session: &str) -> Result<()> {
        let parent = |key: &str| self.parents.get(key).and_then(Option::as_deref);
        let mut frontier: Vec<&str> = self.roots.iter().map(String::as_str).collect();
        let mut missing = HashSet::new();
        let mut window = 2;
        while !frontier.is_empty() {
            let mut probes = HashSet::new();
            for &tail in &frontier {
                for key in std::iter::successors(Some(tail), |key| parent(key)).take(window) {
                    if missing.contains(key) {
                        break;
                    }
                    probes.insert(key);
                }
            }
            let keys: Vec<_> = probes.iter().copied().collect();
            let found = tx.query("SELECT hash FROM timeline_request_content WHERE session_id=$1 AND hash=ANY($2)", &[&session, &keys]).await.map_err(db_error)?;
            let found: HashSet<&str> = found.iter().map(|r| r.get(0)).collect();
            let mut next = Vec::new();
            for tail in frontier {
                for key in std::iter::successors(Some(tail), |key| parent(key)) {
                    if found.contains(key) || missing.contains(key) {
                        break;
                    }
                    if !probes.contains(key) {
                        next.push(key);
                        break;
                    }
                    missing.insert(key);
                }
            }
            frontier = next;
            window = (2 * window).min(256);
        }
        let mut missing: Vec<_> = missing.into_iter().collect();
        missing.sort_unstable();
        for keys in missing.chunks(128) {
            let rows = keys.iter().map(|k| &self.rows[*k]);
            let kinds: Vec<_> = rows.clone().map(|r| r.kind).collect();
            let bodies: Vec<_> = rows.map(|r| r.body.as_bytes()).collect();
            let parents: Vec<_> = keys.iter().map(|k| parent(k)).collect();
            tx.execute("INSERT INTO timeline_request_content(session_id,hash,kind,parent,body) SELECT $1,* FROM unnest($2::text[],$3::text[],$4::text[],$5::bytea[]) ON CONFLICT DO NOTHING", &[&session, &keys, &kinds, &parents, &bodies]).await.map_err(db_error)?;
        }
        Ok(())
    }
}

pub(super) type Refs = Vec<Option<ListReferences>>;
pub(super) fn roots(refs: &ListReferences) -> impl Iterator<Item = &String> {
    refs.list.iter().chain(&refs.tools).chain(&refs.system)
}
enum Content {
    Node(Node),
    Tools(Arc<Vec<ToolDefinition>>),
    System(Arc<SystemPrompt>),
}
pub(super) struct Contents(HashMap<String, Content>);
const ANCESTORS: &str = "UNION SELECT c.parent FROM reach r JOIN timeline_request_content c ON c.session_id=$1 AND c.hash=r.hash WHERE c.parent IS NOT NULL";
impl Contents {
    pub async fn load(
        client: &impl GenericClient,
        session: &str,
        roots: HashSet<&String>,
    ) -> Result<Self> {
        let mut contents = HashMap::new();
        if !roots.is_empty() {
            let roots: Vec<_> = roots.into_iter().collect();
            let sql = format!(
                "WITH RECURSIVE reach(hash) AS (SELECT unnest($2::text[]) COLLATE \"C\" {ANCESTORS}) SELECT c.hash,c.kind,c.body FROM reach r JOIN timeline_request_content c ON c.session_id=$1 AND c.hash=r.hash"
            );
            for row in client
                .query(&sql, &[&session, &roots])
                .await
                .map_err(db_error)?
            {
                let key: String = row.get(0);
                let kind: &str = row.get(1);
                let body: &[u8] = row.get(2);
                if codec::hash(
                    kind,
                    std::str::from_utf8(body).map_err(|_| invalid_content())?,
                ) != key
                {
                    return Err(invalid_content());
                }
                let value = match kind {
                    "node" => Content::Node(decode(body)?),
                    "tools" => Content::Tools(decode(body)?),
                    "system" => Content::System(decode(body)?),
                    _ => return Err(invalid_content()),
                };
                contents.insert(key, value);
            }
        }
        Ok(Self(contents))
    }

    pub fn restore(&self, kind: &mut EventKind, refs: Option<&ListReferences>) -> Result<()> {
        let request = codec::request_mut(kind);
        let (request, refs) = match (request, refs) {
            (None, None) => return Ok(()),
            (Some(request), Some(refs)) => (Arc::make_mut(request), refs),
            _ => return Err(invalid_content()),
        };
        request.messages.clear();
        let mut tail = refs.list.as_ref();
        for _ in 0..refs.length {
            let Some(Content::Node(node)) = tail.and_then(|key| self.0.get(key)) else {
                return Err(invalid_content());
            };
            request.messages.push(node.message.clone());
            tail = node.parent.as_ref();
        }
        if tail.is_some() {
            return Err(invalid_content());
        }
        request.messages.reverse();
        request.tools = refs
            .tools
            .as_ref()
            .map(|k| match self.0.get(k) {
                Some(Content::Tools(tools)) => Ok(tools.clone()),
                _ => Err(invalid_content()),
            })
            .transpose()?;
        request.system = refs
            .system
            .as_ref()
            .map(|k| match self.0.get(k) {
                Some(Content::System(system)) => Ok(system.clone()),
                _ => Err(invalid_content()),
            })
            .transpose()?;
        Ok(())
    }

    pub fn trace(&self, trace: Option<&mut TimelineTrace>, refs: &Refs) -> Result<()> {
        let mut lists = refs.iter().skip(1);
        for draft in trace.into_iter().flat_map(drafts) {
            if codec::request(&draft.kind).is_some() {
                self.restore(&mut draft.kind, lists.next().and_then(Option::as_ref))?;
            }
        }
        if lists.next().is_some() {
            return Err(invalid_content());
        }
        Ok(())
    }
}
fn invalid_content() -> AgentError {
    AgentError::Storage("invalid stored request content or reference".into())
}

pub(super) async fn copy(tx: &Transaction<'_>, source: &str, dest: &str, cut: i64) -> Result<()> {
    let sql = format!("WITH RECURSIVE reach(hash) AS (
        SELECT h COLLATE \"C\" FROM timeline_events e CROSS JOIN LATERAL jsonb_array_elements(e.request_refs) l
        CROSS JOIN LATERAL (VALUES (l->>'list'),(l->>'tools'),(l->>'system')) refs(h)
        WHERE e.session_id=$1 AND e.branch_id='main' AND e.sequence<=$3 AND h IS NOT NULL
        {ANCESTORS}) INSERT INTO timeline_request_content SELECT $2,c.hash,c.kind,c.parent,c.body FROM reach r JOIN timeline_request_content c ON c.session_id=$1 AND c.hash=r.hash");
    tx.execute(&sql, &[&source, &dest, &cut])
        .await
        .map_err(db_error)?;
    Ok(())
}

pub(super) async fn copy_chain(
    tx: &Transaction<'_>,
    source: &str,
    dest: &str,
    segments: &[(String, u64)],
) -> Result<()> {
    let branches: Vec<String> = segments.iter().map(|(branch, _)| branch.clone()).collect();
    let throughs: Vec<i64> = segments
        .iter()
        .map(|(_, through)| integer(*through))
        .collect::<Result<_>>()?;
    let sql = format!("WITH RECURSIVE reach(hash) AS (
        SELECT h COLLATE \"C\" FROM timeline_events e CROSS JOIN LATERAL jsonb_array_elements(e.request_refs) l
        CROSS JOIN LATERAL (VALUES (l->>'list'),(l->>'tools'),(l->>'system')) refs(h)
        WHERE e.session_id=$1 AND h IS NOT NULL
        AND EXISTS (SELECT 1 FROM unnest($3::text[],$4::bigint[]) AS segment(branch_id,through)
                    WHERE e.branch_id=segment.branch_id AND e.sequence<=segment.through)
        {ANCESTORS}) INSERT INTO timeline_request_content SELECT $2,c.hash,c.kind,c.parent,c.body FROM reach r JOIN timeline_request_content c ON c.session_id=$1 AND c.hash=r.hash");
    tx.execute(&sql, &[&source, &dest, &branches, &throughs])
        .await
        .map_err(db_error)?;
    Ok(())
}

pub(super) async fn upgrade(tx: &Transaction<'_>) -> Result<()> {
    tx.batch_execute(include_str!("request.sql"))
        .await
        .map_err(db_error)?;
    tx.batch_execute("DECLARE request_upgrade NO SCROLL CURSOR FOR SELECT e.session_id,e.branch_id,e.sequence,e.trace,p.body FROM timeline_events e JOIN timeline_payloads p USING(session_id,branch_id,sequence) WHERE e.kind IN ('context/prepare','model/call') OR e.trace IS NOT NULL ORDER BY e.session_id,e.branch_id,e.sequence").await.map_err(db_error)?;
    loop {
        let rows = tx
            .query("FETCH FORWARD 16 FROM request_upgrade", &[])
            .await
            .map_err(db_error)?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let session: &str = row.get(0);
            let branch: &str = row.get(1);
            let sequence: i64 = row.get(2);
            let kind = decode(row.get(4))?;
            let trace = row.get::<_, Option<&[u8]>>(3).map(decode).transpose()?;
            let mut batch = Batch::default();
            let packed = batch.pack(&kind, trace.as_ref())?;
            if packed.refs.is_some() {
                batch.write(tx, session).await?;
                tx.execute("UPDATE timeline_events SET request_refs=$4::text::jsonb,trace=$5 WHERE session_id=$1 AND branch_id=$2 AND sequence=$3", &[&session,&branch,&sequence,&packed.refs,&packed.trace]).await.map_err(db_error)?;
                tx.execute("UPDATE timeline_payloads SET body=$4 WHERE session_id=$1 AND branch_id=$2 AND sequence=$3", &[&session,&branch,&sequence,&packed.body]).await.map_err(db_error)?;
            }
        }
    }
    tx.batch_execute("CLOSE request_upgrade; UPDATE dim_store_format SET version=3 WHERE singleton")
        .await
        .map_err(db_error)
}
