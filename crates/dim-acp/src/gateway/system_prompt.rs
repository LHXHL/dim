use super::*;

pub(super) fn supported(rpc: &Rpc) -> bool {
    rpc.supports("session.host_config.get")
        && rpc.supports("session.host_config.update")
        && (!rpc.supports("session.fork")
            || !rpc.supports("session.turn.get")
            || rpc.supports("session.fork.appendSystemPrompt"))
}

fn append(
    rpc: &Rpc,
    append: bool,
    blocks: impl Iterator<Item = Option<String>>,
) -> Result<String, Error> {
    if !supported(rpc) || !append {
        return Err(Error::new(-32602, "systemPrompt requires append support"));
    }
    blocks
        .collect::<Option<String>>()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| Error::new(-32602, "systemPrompt requires nonblank text content"))
}

pub(super) fn v1(rpc: &Rpc, prompt: Option<acp::SystemPrompt>) -> Result<Option<String>, Error> {
    let Some(p) = prompt else { return Ok(None) };
    append(
        rpc,
        p.mode == acp::SystemPromptMode::Append,
        p.content.into_iter().map(|block| match block {
            acp::ContentBlock::Text(t) => Some(t.text),
            _ => None,
        }),
    )
    .map(Some)
}

pub(super) fn v2(rpc: &Rpc, prompt: Option<v2::SystemPrompt>) -> Result<Option<String>, Error> {
    let Some(p) = prompt else { return Ok(None) };
    append(
        rpc,
        p.mode == v2::SystemPromptMode::Append,
        p.content.into_iter().map(|block| match block {
            v2::ContentBlock::Text(t) => Some(t.text),
            _ => None,
        }),
    )
    .map(Some)
}

pub(super) const CHILD: &str = "A member or child Session cannot accept systemPrompt";

pub(super) fn target(agent: Option<&str>, member: bool) -> Result<(), Error> {
    if member {
        return Err(Error::new(-32602, CHILD));
    }
    if agent.is_some_and(|id| id.starts_with("external:")) {
        return Err(Error::new(
            -32602,
            "An external agent cannot accept systemPrompt",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Current {
    version: u64,
    append_system_prompt: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Change<'a> {
    session_id: &'a str,
    expected_version: u64,
    append_system_prompt: String,
    #[serde(skip)]
    generation: u64,
}

impl<'a> Change<'a> {
    pub(super) async fn prepare(
        rpc: &Rpc,
        id: &'a str,
        attached: &Attached,
        text: Option<String>,
        generation: u64,
    ) -> Result<Option<Self>, Error> {
        let Some(text) = text else { return Ok(None) };
        target(
            attached.agent_id.as_deref(),
            attached.parent_session_id.is_some(),
        )?;
        Self::read(rpc, id, text, generation).await
    }

    async fn read(
        rpc: &Rpc,
        session_id: &'a str,
        text: String,
        generation: u64,
    ) -> Result<Option<Self>, Error> {
        let params = encode_native(SessionId { session_id })?;
        let value = rpc
            .call_at(generation, "session.host_config.get", params)
            .await?;
        let current: Current = decode_native(value)?;
        let stored = current.append_system_prompt.ok_or_else(|| {
            Error::new(
                -32602,
                "Cannot verify this Session's original system prompt",
            )
        })?;
        Ok((stored != text).then_some(Self {
            session_id,
            expected_version: current.version,
            append_system_prompt: text,
            generation,
        }))
    }

    async fn write(&self, rpc: &Rpc) -> Result<(), Error> {
        rpc.call_at(
            self.generation,
            "session.host_config.update",
            encode_native(self)?,
        )
        .await
        .map(drop)
    }

    pub(super) async fn apply(self, rpc: &Rpc, reads: Option<&LiveReads>) -> Result<(), Error> {
        let mut pending = Some(self);
        let mut retries = 3;
        while let Some(change) = pending {
            let id = change.session_id;
            if let Some(reads) = reads {
                let (ack, received) = tokio::sync::oneshot::channel();
                let work = Work::CheckPrompt(id.to_owned(), reads.token, ack);
                let message = Incoming::Work(reads.generation, Box::new(work));
                reads
                    .incoming
                    .send(message)
                    .await
                    .map_err(|_| rpc::unavailable())?;
                received.await.map_err(|_| rpc::unavailable())??;
            }
            let Err(error) = change.write(rpc).await else {
                break;
            };
            if retries == 0
                || !error
                    .data
                    .as_ref()
                    .is_some_and(|d| d["nativeAppError"] == "host_config_conflict")
            {
                return Err(error);
            }
            retries -= 1;
            pending = Self::read(rpc, id, change.append_system_prompt, change.generation).await?;
        }
        Ok(())
    }
}
