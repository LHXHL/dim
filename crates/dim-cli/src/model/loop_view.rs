#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Request {
    Show,
    Start {
        prompt: String,
        every_seconds: Option<u64>,
    },
    Stop(Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Interval(pub u64);

impl Interval {
    pub fn parse(token: &str) -> Option<Self> {
        let (digits, scale) = [("s", 1), ("m", 60), ("h", 3_600), ("d", 86_400)]
            .into_iter()
            .find_map(|(unit, scale)| token.strip_suffix(unit).map(|digits| (digits, scale)))?;
        let value: u64 = digits.parse().ok()?;
        let seconds = value.checked_mul(scale)?;
        (seconds > 0).then_some(Self(seconds))
    }
}

pub(crate) fn request(words: &str) -> Option<Request> {
    let words = words.trim();
    if words.is_empty() {
        return Some(Request::Show);
    }
    if words == "stop" {
        return Some(Request::Stop(None));
    }
    if let Some(rest) = words
        .strip_prefix("stop")
        .filter(|rest| rest.starts_with(char::is_whitespace))
    {
        let rest = rest.trim();
        if rest.is_empty() {
            return Some(Request::Stop(None));
        }
        if !rest.contains(char::is_whitespace) {
            return Some(Request::Stop(Some(rest.to_owned())));
        }
        return None;
    }
    if let Some((first, rest)) = words.split_once(char::is_whitespace) {
        let rest = rest.trim();
        if let Some(interval) = Interval::parse(first)
            && !rest.is_empty()
        {
            return Some(Request::Start {
                prompt: rest.to_owned(),
                every_seconds: Some(interval.0),
            });
        }
    }
    Some(Request::Start {
        prompt: words.to_owned(),
        every_seconds: None,
    })
}

pub(crate) fn cadence_text(every_seconds: Option<u64>) -> String {
    match every_seconds {
        None => "self-paced".into(),
        Some(seconds) if seconds % 86_400 == 0 => {
            format!("every {} day(s)", seconds / 86_400)
        }
        Some(seconds) if seconds % 3_600 == 0 => {
            format!("every {} hour(s)", seconds / 3_600)
        }
        Some(seconds) => format!("every {} minute(s)", seconds / 60),
    }
}

pub(crate) const USAGE: &str = "Usage: /loop [PROMPT | INTERVAL PROMPT | stop [ID]]";

pub(crate) const NOT_AVAILABLE: &str = "Loops are not available on this daemon.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Loop {
    pub loop_id: String,
    pub state: String,
    pub round: u64,
    pub next_at: Option<String>,
    pub prompt: String,
}

impl Loop {
    pub fn is_live(&self) -> bool {
        matches!(self.state.as_str(), "running" | "waiting")
    }

    pub fn from_wire(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            loop_id: value.get("loopId")?.as_str()?.to_owned(),
            state: value.get("state")?.as_str()?.to_owned(),
            round: value.get("round")?.as_u64()?,
            next_at: value
                .get("nextAt")
                .and_then(|next| next.as_str())
                .map(str::to_owned),
            prompt: value
                .get("prompt")
                .and_then(|prompt| prompt.as_str())
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect(),
        })
    }
}

pub(crate) fn report(branch: &str, loops: &[Loop]) -> Vec<String> {
    let mut lines = vec![USAGE.to_owned()];
    if loops.is_empty() {
        lines.push(format!("No loop on {branch}."));
        return lines;
    }
    lines.push(format!("Loops on {branch} ({}):", loops.len()));
    for record in loops {
        let next = record
            .next_at
            .as_deref()
            .map(|at| format!(" next {at}"))
            .unwrap_or_default();
        let prompt = record.prompt.replace('\n', " ");
        let prompt = if prompt.is_empty() {
            String::new()
        } else {
            format!(" {prompt}")
        };
        lines.push(format!(
            "{} {} round {}{}{}",
            record.loop_id, record.state, record.round, next, prompt
        ));
    }
    lines
}

pub(crate) fn start_request(
    session_id: &str,
    branch_id: &str,
    prompt: &str,
    every_seconds: Option<u64>,
) -> serde_json::Value {
    let mut request = serde_json::json!({
        "sessionId": session_id,
        "branchId": branch_id,
        "prompt": prompt,
    });
    if let Some(seconds) = every_seconds {
        request["everySeconds"] = serde_json::json!(seconds);
    }
    request
}

pub(crate) async fn list(
    client: &mut crate::client::Client,
    session_id: &str,
    branch_id: &str,
) -> crate::Result<Vec<Loop>> {
    let reply = client
        .rpc("session.loop.list", list_request(session_id, branch_id))
        .await?;
    Ok(read_loops(&reply).collect())
}

pub(crate) fn list_request(session_id: &str, branch_id: &str) -> serde_json::Value {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Params<'a> {
        session_id: &'a str,
        branch_id: &'a str,
    }
    serde_json::json!(Params {
        session_id,
        branch_id
    })
}

pub(crate) fn read_loops(reply: &serde_json::Value) -> impl Iterator<Item = Loop> {
    reply["loops"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Loop::from_wire)
}

pub(crate) async fn only_live(
    client: &mut crate::client::Client,
    session_id: &str,
    branch_id: &str,
) -> crate::Result<Option<String>> {
    let live: Vec<Loop> = list(client, session_id, branch_id)
        .await?
        .into_iter()
        .filter(Loop::is_live)
        .collect();
    Ok((live.len() == 1).then(|| live[0].loop_id.clone()))
}

pub(crate) async fn available(client: &mut crate::client::Client, session_id: &str) -> bool {
    if !client.offers("session.methods") {
        return true;
    }
    match client
        .typed::<dim_client::wire::MethodTable>(
            "session.methods",
            serde_json::json!({"sessionId": session_id}),
        )
        .await
    {
        Ok(table) => table
            .methods
            .iter()
            .any(|decl| decl.name == "session.loop.start"),
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_four_forms_read_as_the_design_states() {
        assert_eq!(request(""), Some(Request::Show));
        assert_eq!(request("   "), Some(Request::Show));

        assert_eq!(
            request("check the deploy"),
            Some(Request::Start {
                prompt: "check the deploy".into(),
                every_seconds: None,
            })
        );

        assert_eq!(
            request("5m check the deploy"),
            Some(Request::Start {
                prompt: "check the deploy".into(),
                every_seconds: Some(300),
            })
        );
        assert_eq!(
            request("30s watch"),
            Some(Request::Start {
                prompt: "watch".into(),
                every_seconds: Some(30)
            })
        );
        assert_eq!(
            request("2h triage"),
            Some(Request::Start {
                prompt: "triage".into(),
                every_seconds: Some(7_200)
            })
        );
        assert_eq!(
            request("1d report"),
            Some(Request::Start {
                prompt: "report".into(),
                every_seconds: Some(86_400)
            })
        );

        assert_eq!(request("stop"), Some(Request::Stop(None)));
        assert_eq!(request("stop 7f2"), Some(Request::Stop(Some("7f2".into()))));
        assert_eq!(request("stop two words"), None);
    }

    #[test]
    fn a_token_that_is_not_an_interval_is_prompt_text() {
        for words in ["check 5m later", "5x watch", "0m nothing", "5m", "stops"] {
            assert_eq!(
                request(words),
                Some(Request::Start {
                    prompt: words.into(),
                    every_seconds: None,
                }),
                "{words} stays a prompt with no interval"
            );
        }
    }

    #[test]
    fn a_multibyte_first_token_is_prompt_text() {
        for words in ["检查 部署", "🙂 check", "5分 check"] {
            assert_eq!(
                request(words),
                Some(Request::Start {
                    prompt: words.into(),
                    every_seconds: None,
                }),
                "{words} stays a prompt with no interval"
            );
        }
        assert_eq!(
            request("5m 检查"),
            Some(Request::Start {
                prompt: "检查".into(),
                every_seconds: Some(300),
            })
        );
    }

    #[test]
    fn intervals_parse_in_the_four_units() {
        assert_eq!(Interval::parse("30s"), Some(Interval(30)));
        assert_eq!(Interval::parse("5m"), Some(Interval(300)));
        assert_eq!(Interval::parse("2h"), Some(Interval(7_200)));
        assert_eq!(Interval::parse("1d"), Some(Interval(86_400)));
        assert_eq!(Interval::parse("0s"), None);
        assert_eq!(Interval::parse("5x"), None);
        assert_eq!(Interval::parse("m"), None);
        assert_eq!(Interval::parse(""), None);
    }

    #[test]
    fn the_report_lists_the_branch_loops() {
        assert_eq!(
            report("main", &[]),
            vec![USAGE.to_owned(), "No loop on main.".to_owned()]
        );
        let record = Loop {
            loop_id: "7f2".into(),
            state: "waiting".into(),
            round: 3,
            next_at: None,
            prompt: "check the deploy".into(),
        };
        let lines = report("main", &[record]);
        assert_eq!(lines[0], USAGE);
        assert!(lines[1].starts_with("Loops on main (1):"));
        assert!(lines[2].contains("7f2 waiting round 3"));
    }

    #[test]
    fn the_list_line_shows_the_prompt_on_one_line() {
        let records = [
            json!({"loopId":"7f2","state":"running","round":12,
                "nextAt":"2026-11-13T09:41:00.000Z","prompt":"check\nthe deploy"}),
            json!({"loopId":"8ab","state":"waiting","round":3,"prompt":"z".repeat(150)}),
            json!({"loopId":"9cd","state":"stopped","round":1}),
            json!({"loopId":"aef","state":"waiting","round":2,
                "nextAt":"2026-11-13T10:00:00.000Z","prompt":""}),
        ]
        .iter()
        .map(|record| Loop::from_wire(record).unwrap())
        .collect::<Vec<_>>();
        let lines = report("main", &records);
        assert_eq!(
            lines[2],
            "7f2 running round 12 next 2026-11-13T09:41:00.000Z check the deploy"
        );
        let long = format!("8ab waiting round 3 {}", "z".repeat(120));
        assert_eq!(lines[3], long);
        assert_eq!(lines[4], "9cd stopped round 1");
        assert_eq!(
            lines[5],
            "aef waiting round 2 next 2026-11-13T10:00:00.000Z"
        );
    }

    #[test]
    fn a_start_request_carries_the_interval_only_when_one_is_named() {
        let fixed = super::start_request("s1", "main", "check the deploy", Some(300));
        assert_eq!(
            fixed,
            serde_json::json!({
                "sessionId": "s1",
                "branchId": "main",
                "prompt": "check the deploy",
                "everySeconds": 300,
            })
        );

        let self_paced = super::start_request("s1", "main", "check the deploy", None);
        assert_eq!(
            self_paced,
            serde_json::json!({
                "sessionId": "s1",
                "branchId": "main",
                "prompt": "check the deploy",
            })
        );
        assert!(
            self_paced.get("everySeconds").is_none(),
            "a self-paced start names no interval at all"
        );
    }

    #[test]
    fn the_parsed_interval_reaches_the_request() {
        let Some(super::Request::Start {
            prompt,
            every_seconds,
        }) = super::request("5m check the deploy")
        else {
            panic!("the interval form parses");
        };
        assert_eq!(
            super::start_request("s1", "main", &prompt, every_seconds)["everySeconds"],
            serde_json::json!(300)
        );
    }
}
