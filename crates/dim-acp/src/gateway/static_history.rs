use super::*;
use crate::outbox::Stream;
use dim_client::wire::History;
use tokio::sync::oneshot;

pub(super) const METHOD: &str = "session.history.static";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Request {
    pub session_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Read<'a> {
    session_id: &'a str,
    display: bool,
    #[serde(flatten)]
    cursor: Option<Cursor<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Cursor<'a> {
    branch_id: &'a str,
    after: u64,
    through: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct First {
    cwd: String,
    chain: Vec<Ancestor>,
    default_branch_id: String,
    #[serde(flatten)]
    page: Page,
}

impl First {
    pub(super) fn parts(mut self) -> Result<(Chain, u64, String, Page), Error> {
        let last = self.chain.pop().ok_or_else(Error::internal_error)?;
        if last.branch != self.default_branch_id {
            return Err(Error::internal_error());
        }
        let chain = Chain {
            branch: last.branch,
            ancestors: self.chain,
            reaches_root: true,
        };
        Ok((chain, last.cut, self.cwd, self.page))
    }
}

pub(super) async fn page(
    reader: ReplayReader<'_>,
    id: &str,
    branch: &str,
    after: u64,
    through: u64,
    first: Option<Page>,
) -> Result<(History, Option<u64>), Error> {
    let result = match first {
        Some(page) => page,
        None => {
            let cursor = Some(Cursor {
                branch_id: branch,
                after,
                through,
            });
            let args = Read {
                session_id: id,
                display: true,
                cursor,
            };
            reader.read(METHOD, encode_native(args)?).await?
        }
    };
    let page = result.history;
    let next = page.next(after, Some(through)).map_err(cursor_error)?;
    if result.branch_id != branch || next == Some(through) {
        return Err(invalid_cursor());
    }
    Ok((page, next))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page {
    branch_id: String,
    #[serde(flatten)]
    history: History,
}

pub(crate) struct Update {
    stream: Stream,
    params: Value,
    size: usize,
    ack: oneshot::Sender<Result<Option<Value>, Error>>,
}

impl Update {
    pub(super) fn publish(self, gateway: &Gateway) {
        let outbox = gateway.outbox.history();
        let result = if outbox.replay_fits(self.size) {
            self.stream
                .publish(|| outbox.notify(&gateway.cx, "session/update", self.params))
                .map(|()| None)
        } else {
            Ok(Some(self.params))
        };
        let _ = self.ack.send(result);
    }
}

impl Gateway {
    pub(super) fn interrupt_history(&mut self, id: &str) -> Result<(), Error> {
        if let Some(stream) = self.history_reads.remove(id) {
            stream.respond_with_error(&self.outbox, busy())?;
        }
        Ok(())
    }

    pub(super) fn reading_history(&self, id: &str) -> bool {
        self.history_reads.get(id).is_some_and(Stream::pending)
    }

    pub(super) fn read_static_history(
        &mut self,
        id: String,
        reply: Responder,
    ) -> Result<(), Error> {
        self.history_reads.retain(|_, stream| stream.pending());
        if self.sessions.contains_key(&id)
            || self.resumes.contains_key(&id)
            || self.closing.contains_key(&id)
            || self.history_reads.contains_key(&id)
        {
            return reply.respond_with_error(busy());
        }
        let mut rpc = self.rpc.clone();
        if let Err(error) = rpc.pin_connection() {
            return reply.respond_with_error(error);
        }
        if !rpc.supports(METHOD) {
            return reply.respond_with_error(Error::method_not_found());
        }
        let generation = rpc.generation();
        let missing = self.missing(id.clone());
        let stream = reply.stream();
        self.history_reads.insert(id.clone(), stream.clone());
        let publisher = self.static_replay(stream.clone(), generation);
        let turn_ids = self.declarations.fork_at_turn;
        let compaction = self.compaction_updates;
        let v2 = self.protocol == ProtocolVersion::V2;
        self.spawn_generation(generation, async move {
            let cancel = reply.cancellation();
            let read = async {
                let args = Read {
                    session_id: &id,
                    display: true,
                    cursor: None,
                };
                let reader = ReplayReader {
                    rpc: &rpc,
                    static_read: Some((generation, &stream)),
                };
                let first = reader.read(METHOD, encode_native(args)?).await?;
                if v2 {
                    publisher.replay_static(&rpc, &id, first, turn_ids).await?;
                } else {
                    publisher
                        .load_static(reader, &id, first, compaction, &stream)
                        .await?;
                }
                Ok(Value::Object(Default::default()))
            };
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => Err(Error::request_cancelled()),
                () = rpc.disconnected(generation) => Err(rpc::unavailable()),
                result = read => result,
            };
            let result = result.map_err(|e| {
                match e.data.as_ref().and_then(|d| d["nativeAppError"].as_str()) {
                    Some("session_closed" | "session_not_found") => missing,
                    _ => e,
                }
            });
            Work::Response { reply, result }
        });
        Ok(())
    }
}

impl resume::Publisher {
    async fn load_static(
        &self,
        attachments: ReplayReader<'_>,
        id: &str,
        first: First,
        compaction: bool,
        stream: &Stream,
    ) -> Result<(), Error> {
        let (chain, head, cwd, initial) = first.parts()?;
        let mut first = Some(initial);
        let mut projection = Projection::new(&chain.branch, cwd, compaction);
        let mut tools = ShownTools::default();
        for index in 0..=chain.current() {
            let branch = chain.branch(index);
            let through = chain.cut(index).unwrap_or(head);
            let offset = chain.offset(index);
            projection.enter_branch(branch);
            let ancestor = index != chain.current();
            let mut inherited = dim_client::window::InheritedEvents::default();
            let mut scanning = ancestor;
            let mut after = 0;
            loop {
                let (page, next) =
                    page(attachments, id, branch, after, through, first.take()).await?;
                let events = page
                    .events
                    .into_iter()
                    .map(decode_native)
                    .collect::<Result<Vec<Event>, _>>()?;
                if scanning {
                    for event in &events {
                        inherited.observe(event);
                    }
                    if let Some(cursor) = next {
                        after = cursor;
                        continue;
                    }
                    scanning = false;
                    if after != 0 {
                        after = 0;
                        continue;
                    }
                }
                for event in events {
                    if ancestor && !inherited.includes(&event) {
                        continue;
                    }
                    for update in projection.history_event(&event) {
                        let Some((update, record)) = history_tools::prepare_step(
                            &tools,
                            None,
                            ToolSource::of(&event, offset),
                            update,
                        ) else {
                            continue;
                        };
                        let update = attachments.attach_update(id, update).await?;
                        self.send_static(stream, crate::projection::notification(id, update))
                            .await?;
                        if let Some((key, card)) = record {
                            tools.insert(key, card);
                        }
                    }
                }
                let Some(cursor) = next else { break };
                after = cursor;
            }
        }
        Ok(())
    }

    async fn send_static(&self, stream: &Stream, params: Value) -> Result<(), Error> {
        let size = resume::update_size(&params)?;
        self.enqueue(size, params, |params, ack| {
            Work::HistoryUpdate(Update {
                stream: stream.clone(),
                params,
                size,
                ack,
            })
        })
        .await
    }
}
