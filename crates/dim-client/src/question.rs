use crate::RpcError;
use dim_agent_types::{ToolCallBatchView, ToolCallView, ToolResultData};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{HashSet, VecDeque};

pub const TOOL: &str = "ask_user";
pub const RESPOND: &str = "session.question.respond";
const MAX_QUESTIONS: usize = 4;
const OPTIONS: std::ops::RangeInclusive<usize> = 2..=6;
const MAX_HEADER_CHARS: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub id: String,
    pub header: Option<String>,
    pub question: String,
    pub options: Vec<Choice>,
    pub multi_select: bool,
    pub allow_custom: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub label: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub branch_id: String,
    pub request_id: String,
    pub call_id: String,
    pub questions: Vec<Question>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub question_id: String,
    pub selected: Vec<String>,
    pub custom: Option<String>,
}

pub fn parse(input: &Map<String, Value>) -> Option<Vec<Question>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        questions: Vec<Raw>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Raw {
        id: Option<String>,
        header: Option<String>,
        question: String,
        options: Vec<Choice>,
        #[serde(default)]
        multi_select: bool,
        #[serde(default = "allowed")]
        allow_custom: bool,
    }
    fn allowed() -> bool {
        true
    }
    let input: Input = serde_json::from_value(Value::Object(input.clone())).ok()?;
    if !(1..=MAX_QUESTIONS).contains(&input.questions.len()) {
        return None;
    }
    let mut ids = HashSet::new();
    input
        .questions
        .into_iter()
        .enumerate()
        .map(|(index, raw)| {
            let id = raw.id.unwrap_or_else(|| (index + 1).to_string());
            let mut labels = HashSet::new();
            let valid = !id.is_empty()
                && ids.insert(id.clone())
                && raw
                    .header
                    .as_ref()
                    .is_none_or(|header| header.chars().count() <= MAX_HEADER_CHARS)
                && !raw.question.trim().is_empty()
                && OPTIONS.contains(&raw.options.len())
                && raw.options.iter().all(|option| {
                    !option.label.trim().is_empty() && labels.insert(option.label.as_str())
                });
            valid.then_some(Question {
                id,
                header: raw.header,
                question: raw.question,
                options: raw.options,
                multi_select: raw.multi_select,
                allow_custom: raw.allow_custom,
            })
        })
        .collect()
}

pub fn respond(session_id: &str, call: &Call, answers: Option<&[Answer]>) -> Value {
    let mut params = json!({"sessionId":session_id,"branchId":call.branch_id,
        "requestId":call.request_id,"callId":call.call_id});
    match answers {
        Some(answers) => {
            params["answers"] = answers
                .iter()
                .map(|answer| {
                    let mut value =
                        json!({"questionId":answer.question_id,"selected":answer.selected});
                    if let Some(custom) = &answer.custom {
                        value["custom"] = json!(custom);
                    }
                    value
                })
                .collect();
        }
        None => params["declined"] = json!(true),
    }
    params
}

#[derive(Debug, PartialEq)]
pub enum Reply {
    Accepted,
    NotPending,
    Rejected(String),
    Failed(String),
}

pub fn reply(result: &std::result::Result<Value, RpcError>) -> Reply {
    match result {
        Ok(_) => Reply::Accepted,
        Err(error) => match error
            .data
            .as_ref()
            .and_then(|data| data.get("appError"))
            .and_then(Value::as_str)
        {
            Some("question_not_pending") => Reply::NotPending,
            Some("invalid_params") => Reply::Rejected(error.message.clone()),
            _ => Reply::Failed(error.to_string()),
        },
    }
}

#[derive(Debug, PartialEq)]
pub struct Settled {
    pub call: Call,
    pub answered: bool,
}

#[derive(Default)]
pub struct Pending {
    calls: VecDeque<Call>,
    seen: HashSet<(String, String)>,
    settled: HashSet<(String, String)>,
}

impl Pending {
    pub fn clear_branch(&mut self, branch_id: &str) {
        self.calls.retain(|call| call.branch_id != branch_id);
        self.seen.retain(|(branch, _)| branch != branch_id);
        self.settled.retain(|(branch, _)| branch != branch_id);
    }

    pub fn calls(&self) -> impl Iterator<Item = &Call> {
        self.calls.iter()
    }

    pub fn event(&mut self, branch_id: &str, event: &Value) -> Vec<Settled> {
        if event["type"] != "step" {
            return Vec::new();
        }
        match event["name"].as_str() {
            Some("tool-call") => {
                if let Some(id) = event["id"].as_str()
                    && let Ok(data) =
                        serde_json::from_value::<ToolCallBatchView>(event["data"].clone())
                {
                    self.asked(branch_id, id, &data.request_id, &data.calls);
                }
                Vec::new()
            }
            Some("tool-result") => serde_json::from_value(event["data"].clone())
                .map(|data| self.answered(branch_id, &data))
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    pub fn asked(
        &mut self,
        branch_id: &str,
        event_id: &str,
        request_id: &str,
        calls: &[ToolCallView],
    ) {
        let key = (branch_id.to_owned(), event_id.to_owned());
        if self.settled.contains(&key) || !self.seen.insert(key) {
            return;
        }
        for call in calls.iter().filter(|call| call.name == TOOL) {
            if let Some(questions) = parse(&call.input) {
                self.calls.push_back(Call {
                    branch_id: branch_id.to_owned(),
                    request_id: request_id.into(),
                    call_id: call.id.clone(),
                    questions,
                });
            }
        }
    }

    pub fn answered(&mut self, branch_id: &str, data: &ToolResultData) -> Vec<Settled> {
        let Some(event_id) = &data.call_event_id else {
            return Vec::new();
        };
        self.settled
            .insert((branch_id.to_owned(), event_id.clone()));
        let mut settled = Vec::new();
        for result in &data.results {
            let position = self.calls.iter().position(|call| {
                call.branch_id == branch_id
                    && call.request_id == data.request_id
                    && call.call_id == result.call_id
            });
            if let Some(call) = position.and_then(|index| self.calls.remove(index)) {
                settled.push(Settled {
                    call,
                    answered: result.result.is_error != Some(true),
                });
            }
        }
        settled
    }

    pub fn remove(&mut self, call: &Call) {
        if let Some(index) = self.calls.iter().position(|pending| pending == call) {
            self.calls.remove(index);
        }
    }
}
