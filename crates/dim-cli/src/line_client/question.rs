use crate::model::question::{Answer, Call, Pending, RESPOND, Reply, Settled};
use crate::{
    Result,
    client::{Client, RpcError},
    line_client::display::Display,
    line_client::input::Input,
    sanitize::safe,
};
use dim_agent_types::ROOT_BRANCH_ID;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use unicode_width::UnicodeWidthStr;

pub struct Questions {
    pending: Pending,
    handled: HashSet<(String, String, String)>,
    asking: Option<Asking>,
    branches: HashMap<String, Option<u64>>,
    reads: Vec<Read>,
    drained: HashSet<u64>,
}

struct Asking {
    call: Call,
    index: usize,
    answers: Vec<Answer>,
    other: Option<Vec<String>>,
    params: Option<Value>,
    sent: Option<u64>,
    resend: bool,
    settled: Option<bool>,
}

struct Read {
    branch_id: String,
    request: u64,
    through: Option<u64>,
    sequence: u64,
    live: Vec<Value>,
}

impl Default for Questions {
    fn default() -> Self {
        Self {
            pending: Pending::default(),
            handled: HashSet::new(),
            asking: None,
            branches: HashMap::from([(ROOT_BRANCH_ID.to_owned(), Some(0))]),
            reads: Vec::new(),
            drained: HashSet::new(),
        }
    }
}

fn key(call: &Call) -> (String, String, String) {
    (
        call.branch_id.clone(),
        call.request_id.clone(),
        call.call_id.clone(),
    )
}

impl Questions {
    pub async fn start(
        &mut self,
        client: &mut Client,
        session_id: &str,
        branch_id: &str,
    ) -> Result<()> {
        self.read(client, session_id, branch_id).await
    }

    pub async fn reconnect(
        &mut self,
        client: &mut Client,
        session_id: &str,
        branch_id: &str,
    ) -> Result<()> {
        let mut extra: Vec<String> = self
            .branches
            .keys()
            .filter(|id| id.as_str() != ROOT_BRANCH_ID && id.as_str() != branch_id)
            .cloned()
            .collect();
        extra.sort();
        *self = Self::default();
        for id in &extra {
            self.branches.insert(id.clone(), None);
        }
        self.read(client, session_id, branch_id).await?;
        for id in extra {
            self.read(client, session_id, &id).await?;
        }
        Ok(())
    }

    pub fn asking(&self) -> bool {
        self.asking.is_some()
    }

    pub fn idle(&self, waiting: bool) -> bool {
        self.asking.is_none()
            && self.reads.is_empty()
            && self.drained.is_empty()
            && !(waiting && self.unhandled().is_some())
    }

    pub fn owns(&self, id: u64) -> bool {
        self.drained.contains(&id)
            || self.reads.iter().any(|read| read.request == id)
            || self
                .asking
                .as_ref()
                .is_some_and(|asking| asking.sent == Some(id))
    }

    fn unhandled(&self) -> Option<&Call> {
        self.pending
            .calls()
            .filter(|call| {
                self.branches
                    .get(&call.branch_id)
                    .is_some_and(Option::is_some)
            })
            .find(|call| !self.handled.contains(&key(call)))
    }

    pub fn unanswerable(&mut self) -> Vec<String> {
        let mut branches = Vec::new();
        for call in self.pending.calls() {
            if self
                .branches
                .get(&call.branch_id)
                .is_none_or(Option::is_none)
            {
                continue;
            }
            if self.handled.insert(key(call)) && !branches.contains(&call.branch_id) {
                branches.push(call.branch_id.clone());
            }
        }
        branches
    }

    pub async fn stop(
        &mut self,
        client: &mut Client,
        session_id: &str,
        branch_id: &str,
        reason: &str,
    ) -> Result<()> {
        if branch_id != ROOT_BRANCH_ID {
            let id = client
                .send(
                    "session.stop",
                    json!({"sessionId":session_id,"branchId":branch_id,"reason":reason}),
                )
                .await?;
            self.drained.insert(id);
        }
        Ok(())
    }

    pub async fn interrupt(&mut self, client: &mut Client, session_id: &str) -> Result<bool> {
        let Some(asking) = self.asking.take() else {
            return Ok(false);
        };
        self.drained.extend(asking.sent);
        let stopped: Vec<_> = self
            .pending
            .calls()
            .filter(|call| call.branch_id == asking.call.branch_id)
            .map(key)
            .collect();
        self.handled.extend(stopped);
        self.stop(
            client,
            session_id,
            &asking.call.branch_id,
            "CLI interrupted",
        )
        .await?;
        Ok(true)
    }

    pub fn open(&mut self, display: &mut Display, input: &mut Input) -> Result<()> {
        if self.asking.is_some() {
            return Ok(());
        }
        let Some(call) = self.unhandled().cloned() else {
            return Ok(());
        };
        self.handled.insert(key(&call));
        let asking = Asking {
            call,
            index: 0,
            answers: Vec::new(),
            other: None,
            params: None,
            sent: None,
            resend: false,
            settled: None,
        };
        asking.show(display, input)?;
        self.asking = Some(asking);
        Ok(())
    }

    pub async fn line(
        &mut self,
        client: &mut Client,
        session_id: &str,
        text: &str,
        display: &mut Display,
        input: &mut Input,
    ) -> Result<()> {
        let Some(asking) = self.asking.as_mut() else {
            return Ok(());
        };
        if asking.sent.is_some() {
            return Ok(());
        }
        if asking.resend {
            asking.resend = false;
        } else {
            let params = match asking.answer(text.trim()) {
                Step::Again => return input.prompt(&asking.prompt()),
                Step::Next => return asking.show(display, input),
                Step::Decline => crate::model::question::respond(session_id, &asking.call, None),
                Step::Answered => {
                    crate::model::question::respond(session_id, &asking.call, Some(&asking.answers))
                }
            };
            asking.params = Some(params);
        }
        let params = asking.params.clone().expect("answers to send");
        asking.sent = Some(client.send(RESPOND, params).await?);
        Ok(())
    }

    pub async fn response(
        &mut self,
        client: &mut Client,
        session_id: &str,
        id: u64,
        result: std::result::Result<Value, RpcError>,
        display: &mut Display,
        input: &mut Option<Input>,
    ) -> Result<()> {
        if self.drained.remove(&id) {
            return Ok(());
        }
        if let Some(index) = self.reads.iter().position(|read| read.request == id) {
            let read = self.reads.remove(index);
            return self.page(client, session_id, read, result, display).await;
        }
        let asking = self.asking.as_mut().expect("question reply");
        asking.sent = None;
        match (crate::model::question::reply(&result), asking.settled) {
            (Reply::Accepted, _) => {
                display.record("[question answered]")?;
                self.asking = None;
            }
            (_, Some(answered)) => {
                display.record(closed(answered))?;
                self.asking = None;
            }
            (Reply::NotPending, None) => {
                if let Some(input) = input {
                    input.prompt("")?;
                }
                display.record("[question not ready; press Enter to send again]")?;
                asking.resend = true;
            }
            (Reply::Rejected(reason), None) => {
                display.record(&format!("[question rejected] {reason}"))?;
                asking.index = 0;
                asking.answers.clear();
                asking.other = None;
                if let Some(input) = input {
                    asking.show(display, input)?;
                }
            }
            (Reply::Failed(error), None) => {
                if let Some(input) = input {
                    input.prompt("")?;
                }
                display.record(&format!(
                    "[question error] {error}; press Enter to send again"
                ))?;
                asking.resend = true;
            }
        }
        Ok(())
    }

    pub async fn notice(
        &mut self,
        client: &mut Client,
        session_id: &str,
        method: &str,
        params: &Value,
        display: &mut Display,
    ) -> Result<()> {
        let Some(branch_id) = params["branchId"].as_str() else {
            return Ok(());
        };
        match method {
            "session.event" => {
                if self
                    .branches
                    .get(branch_id)
                    .and_then(|cut| *cut)
                    .is_some_and(|cut| {
                        params["event"]["sequence"]
                            .as_u64()
                            .is_some_and(|sequence| sequence <= cut)
                    })
                {
                    return Ok(());
                }
                if let Some(read) = self
                    .reads
                    .iter_mut()
                    .find(|read| read.branch_id == branch_id)
                {
                    read.live.push(params["event"].clone());
                    return Ok(());
                }
                let settled = self.pending.event(branch_id, &params["event"]);
                self.settle(settled, display)?;
            }
            "session.state" if !self.branches.contains_key(branch_id) => {
                self.read(client, session_id, branch_id).await?;
            }
            _ => {}
        }
        Ok(())
    }

    fn settle(&mut self, settled: Vec<Settled>, display: &mut Display) -> Result<()> {
        for Settled { call, answered } in settled {
            self.handled.remove(&key(&call));
            let Some(asking) = self.asking.as_mut().filter(|asking| asking.call == call) else {
                continue;
            };
            if asking.sent.is_some() {
                asking.settled = Some(answered);
                continue;
            }
            if !asking.resend {
                println!();
            }
            display.record(closed(answered))?;
            self.asking = None;
        }
        Ok(())
    }

    async fn read(&mut self, client: &mut Client, session_id: &str, branch_id: &str) -> Result<()> {
        self.branches.insert(branch_id.into(), None);
        self.pending.clear_branch(branch_id);
        let request = client
            .send(
                "session.question.pending",
                json!({"sessionId":session_id,"branchId":branch_id}),
            )
            .await?;
        self.reads.push(Read {
            branch_id: branch_id.to_owned(),
            request,
            through: None,
            sequence: 0,
            live: Vec::new(),
        });
        Ok(())
    }

    async fn page(
        &mut self,
        client: &mut Client,
        session_id: &str,
        mut read: Read,
        result: std::result::Result<Value, RpcError>,
        display: &mut Display,
    ) -> Result<()> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Page {
            branch_id: String,
            through: u64,
            batches: Vec<dim_agent_types::PendingQuestionBatch>,
            next: Option<Value>,
        }
        let value = match result {
            Ok(value) => value,
            Err(error)
                if error
                    .data
                    .as_ref()
                    .and_then(|data| data.get("appError"))
                    .and_then(Value::as_str)
                    .is_some_and(|code| matches!(code, "branch_missing" | "unknown_method")) =>
            {
                return Ok(());
            }
            Err(error) => {
                return display.record(&format!(
                    "[question] Cannot read the questions of branch {}: {error}",
                    read.branch_id
                ));
            }
        };
        let page: Page = serde_json::from_value(value)?;
        if page.branch_id != read.branch_id
            || page.through > dim_agent_types::JS_MAX_SAFE_INTEGER
            || read.through.is_some_and(|through| through != page.through)
            || page.batches.len() > 128
            || page.next.is_some() && page.batches.is_empty()
        {
            return Err("Invalid pending-question cutoff".into());
        }
        for batch in page.batches {
            if batch.sequence <= read.sequence || batch.sequence > page.through {
                return Err("Invalid pending-question position".into());
            }
            read.sequence = batch.sequence;
            let calls: Vec<dim_agent_types::ToolCallView> =
                batch.calls.iter().map(Into::into).collect();
            self.pending
                .asked(&read.branch_id, &batch.event_id, &batch.request_id, &calls);
        }
        if let Some(next) = page.next {
            read.through = Some(page.through);
            read.request = client.send("session.question.pending", json!({
                "sessionId":session_id,"branchId":read.branch_id,"through":page.through,"after":next,
            })).await?;
            self.reads.push(read);
        } else {
            self.branches
                .insert(read.branch_id.clone(), Some(page.through));
            read.live.sort_by_key(|event| event["sequence"].as_u64());
            for event in read.live {
                let sequence = event["sequence"]
                    .as_u64()
                    .ok_or("Invalid question event sequence")?;
                if sequence > page.through {
                    let settled = self.pending.event(&read.branch_id, &event);
                    self.settle(settled, display)?;
                }
            }
        }
        Ok(())
    }
}

fn closed(answered: bool) -> &'static str {
    if answered {
        "[question answered elsewhere]"
    } else {
        "[question cancelled]"
    }
}

enum Step {
    Again,
    Next,
    Decline,
    Answered,
}

impl Asking {
    fn question(&self) -> &crate::model::question::Question {
        &self.call.questions[self.index]
    }

    fn prompt(&self) -> String {
        if self.other.is_some() {
            return "Other: ".into();
        }
        let question = self.question();
        let other = if question.allow_custom {
            ", 0 for other"
        } else {
            ""
        };
        let decline = if self.index == 0 {
            ", empty to decline"
        } else {
            ""
        };
        if question.multi_select {
            format!("Choose numbers, comma separated{other}{decline}: ")
        } else {
            format!("Choose 1-{}{other}{decline}: ", question.options.len())
        }
    }

    fn show(&self, display: &mut Display, input: &mut Input) -> Result<()> {
        let question = self.question();
        if self.index == 0 || question.header.is_some() {
            let mut title = String::from("[question]");
            if let Some(header) = &question.header {
                title.push(' ');
                title.push_str(header);
            }
            if self.call.branch_id != ROOT_BRANCH_ID {
                title.push_str(&format!(" (branch {})", self.call.branch_id));
            }
            display.record(&title)?;
        }
        display.record(&format!("{}. {}", self.index + 1, question.question))?;
        let width = question
            .options
            .iter()
            .map(|option| safe(&option.label).width())
            .max()
            .unwrap_or(0);
        for (number, option) in question.options.iter().enumerate() {
            let mut line = format!("   {}. {}", number + 1, option.label);
            if let Some(description) = &option.description {
                let pad = width - safe(&option.label).width();
                line.push_str(&format!("{}  {description}", " ".repeat(pad)));
            }
            display.record(&line)?;
        }
        if question.allow_custom {
            display.record("   0. Other (type your answer)")?;
        }
        input.prompt(&self.prompt())
    }

    fn answer(&mut self, text: &str) -> Step {
        let question = self.question().clone();
        let (selected, custom) = if let Some(selected) = self.other.take() {
            if text.is_empty() {
                self.other = Some(selected);
                return Step::Again;
            }
            (selected, Some(text.to_owned()))
        } else {
            if text.is_empty() {
                return if self.index == 0 {
                    Step::Decline
                } else {
                    Step::Again
                };
            }
            let mut numbers = Vec::new();
            for token in text
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|token| !token.is_empty())
            {
                match token.parse::<usize>() {
                    Ok(number)
                        if number <= question.options.len()
                            && (number > 0 || question.allow_custom)
                            && !numbers.contains(&number) =>
                    {
                        numbers.push(number)
                    }
                    _ => return Step::Again,
                }
            }
            if numbers.is_empty() || numbers.len() > 1 && !question.multi_select {
                return Step::Again;
            }
            let selected: Vec<_> = numbers
                .iter()
                .filter(|number| **number > 0)
                .map(|number| question.options[number - 1].label.clone())
                .collect();
            if numbers.contains(&0) {
                self.other = Some(selected);
                return Step::Again;
            }
            (selected, None)
        };
        self.answers.push(Answer {
            question_id: question.id,
            selected,
            custom,
        });
        self.index += 1;
        if self.index < self.call.questions.len() {
            Step::Next
        } else {
            Step::Answered
        }
    }
}
