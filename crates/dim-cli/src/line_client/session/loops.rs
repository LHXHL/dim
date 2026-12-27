use crate::{
    Result,
    client::Client,
    line_client::display::Display,
    line_client::session::{Interrupts, settle},
    model::loop_view,
};

const NOTICE: &str = "Waiting for the loop command before accepting more input.";

pub(super) async fn command(
    client: &mut Client,
    session_id: &str,
    branch_id: &str,
    text: &str,
    display: &mut Display,
    interrupts: &mut Interrupts,
) -> Result<()> {
    let words = text.trim_start().strip_prefix("/loop").unwrap_or(text);
    let Some(request) = loop_view::request(words) else {
        display.record(loop_view::USAGE)?;
        return Ok(());
    };
    let operation = async {
        if !loop_view::available(client, session_id).await {
            return Ok::<Reply, crate::Error>(Reply::Unavailable);
        }
        match request {
            loop_view::Request::Show => {
                let loops = loop_view::list(client, session_id, branch_id).await?;
                Ok(Reply::Listed(loops))
            }
            loop_view::Request::Start {
                prompt,
                every_seconds,
            } => {
                let created = client
                    .rpc(
                        "session.loop.start",
                        loop_view::start_request(session_id, branch_id, &prompt, every_seconds),
                    )
                    .await?;
                Ok(Reply::Started(
                    created["loop"]["loopId"].as_str().map(str::to_owned),
                    loop_view::cadence_text(every_seconds),
                ))
            }
            loop_view::Request::Stop(loop_id) => {
                let loop_id = match loop_id {
                    Some(id) => id,
                    None => match loop_view::only_live(client, session_id, branch_id).await? {
                        Some(id) => id,
                        None => return Ok(Reply::NoSingleLoop),
                    },
                };
                client
                    .rpc(
                        "session.loop.stop",
                        serde_json::json!({"sessionId": session_id, "loopId": loop_id}),
                    )
                    .await?;
                Ok(Reply::Stopped(loop_id))
            }
        }
    };
    match settle(interrupts, NOTICE, operation).await? {
        Reply::Unavailable => display.record(loop_view::NOT_AVAILABLE)?,
        Reply::Listed(loops) => {
            for line in loop_view::report(branch_id, &loops) {
                display.record(&line)?;
            }
        }
        Reply::Started(Some(id), cadence) => {
            display.record(&format!("Loop {id} started on {branch_id} ({cadence})."))?
        }
        Reply::Started(None, cadence) => {
            display.record(&format!("Loop started on {branch_id} ({cadence})."))?
        }
        Reply::Stopped(id) => display.record(&format!("Loop {id} stopped."))?,
        Reply::NoSingleLoop => display.record(&format!(
            "No single live loop on {branch_id}; name one with /loop stop ID."
        ))?,
    }
    Ok(())
}

enum Reply {
    Unavailable,
    Listed(Vec<loop_view::Loop>),
    Started(Option<String>, String),
    Stopped(String),
    NoSingleLoop,
}
