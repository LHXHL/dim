//! The `dim.workflow/v1` and `dim.workflow/v2` definition boundary.
//!
//! A user Settings entry is a JSON object; a project or package file is YAML.
//! Both are decoded into the same [`Definition`] here, before defaults or
//! execution. No later layer re-parses, re-validates or fills fields.

use dim_agent_types::ModelId;
use saphyr::Scalar;
use saphyr_parser::{Event, Parser, ScalarStyle};
use serde::Serialize;
use serde::de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, Serializer};
use serde_json::{Map, Number, Value};
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt;

/// One project or package definition file at the `workflowFiles` boundary.
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// One decoded definition's compact JSON (A.18).
pub const MAX_DEFINITION_BYTES: usize = 1024 * 1024;
/// YAML/JSON nesting admitted at the definition boundary.
pub const MAX_NESTING: usize = 64;
/// Values a definition may contain after alias expansion.
pub const MAX_NODES: usize = 100_000;
/// One script source.
pub const MAX_SCRIPT_BYTES: usize = 256 * 1024;
/// A stage prompt after rendering (A.6).
pub const MAX_PROMPT_BYTES: usize = 32 * 1024;
/// One accepted parameter value.
pub const MAX_PARAMETER_BYTES: usize = 32 * 1024;
/// All accepted parameter values of one run.
pub const MAX_PARAMETERS_BYTES: usize = 256 * 1024;
/// A v2 parameter value's nesting.
pub const MAX_PARAMETER_DEPTH: usize = 32;

const V1: &str = "dim.workflow/v1";
const V2: &str = "dim.workflow/v2";
const MAX_STEPS: usize = 32;
const MAX_PARALLEL: usize = 8;
const MIN_PARALLEL: usize = 2;
const MAX_NAME: usize = 64;
const MAX_ID: usize = 32;
const MAX_DIAGNOSTIC_BYTES: usize = 4 * 1024 - 64;

/// The definition format version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schema {
    V1,
    V2,
}

impl Schema {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V1 => V1,
            Self::V2 => V2,
        }
    }

    fn parse(text: &str) -> Result<Self, DefinitionError> {
        match text {
            V1 => Ok(Self::V1),
            V2 => Ok(Self::V2),
            _ => Err(DefinitionError::invalid_definition(format!(
                "unsupported schema {text:?}; expected {V1} or {V2}"
            ))),
        }
    }
}

/// The definition's optional narrowing of the Session policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    ReadOnly,
    WorkspaceWrite,
    FullAccess,
}

impl Policy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::FullAccess => "full_access",
        }
    }

    fn parse(text: &str) -> Result<Self, DefinitionError> {
        match text {
            "read_only" => Ok(Self::ReadOnly),
            "workspace_write" => Ok(Self::WorkspaceWrite),
            "full_access" => Ok(Self::FullAccess),
            _ => Err(DefinitionError::invalid_definition(format!(
                "unsupported policy {text:?}"
            ))),
        }
    }
}

/// The only script language admitted by v2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScriptLanguage {
    JavaScript,
}

/// A stage destination. Member fields belong to the provider contract (#2382);
/// this boundary keeps the tagged value and does not interpret it.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Local,
    Member(Map<String, Value>),
}

impl Target {
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    pub fn member(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::Local => None,
            Self::Member(fields) => Some(fields),
        }
    }
}

/// One declared parameter. `default` is an explicit value, not a schema default;
/// v1 admits strings and v2 admits bounded JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Parameter {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
}

/// One stage of a declarative definition.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stage {
    pub id: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelId>,
    #[serde(skip_serializing_if = "Target::is_local")]
    pub target: Target,
}

impl Stage {
    pub fn is_local(&self) -> bool {
        self.target.is_local()
    }
}

/// One declarative step: one stage or a parallel group.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Step {
    Stage { stage: Stage },
    Parallel { parallel: Vec<Stage> },
}

impl Step {
    pub fn stages(&self) -> &[Stage] {
        match self {
            Self::Stage { stage } => std::slice::from_ref(stage),
            Self::Parallel { parallel } => parallel,
        }
    }
}

/// The execution model. `Steps` is the A.1 model; `Script` is v2's dynamic
/// program.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Execution {
    Steps {
        steps: Vec<Step>,
    },
    Script {
        language: ScriptLanguage,
        source: String,
    },
}

/// One admitted definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    pub schema: Schema,
    pub name: String,
    pub description: String,
    pub policy: Option<Policy>,
    pub parameters: Vec<Parameter>,
    pub execution: Execution,
}

impl Definition {
    /// Decodes one user-source JSON object. The file bound and the compact
    /// definition bound both apply here; the caller does not pre-size the text.
    pub fn decode_json(bytes: &[u8]) -> Result<Self, DefinitionError> {
        let value = parse_json_bytes(bytes)?;
        Self::decode_value(value)
    }

    /// Structural decode for listing: semantic issues are left for
    /// [`Definition::issues`]. Bounds and field shapes are still enforced.
    pub fn decode_json_unchecked(bytes: &[u8]) -> Result<Self, DefinitionError> {
        let value = parse_json_bytes(bytes)?;
        Self::decode_value_unchecked(value)
    }

    /// Decodes one project or package YAML file.
    pub fn decode_yaml(bytes: &[u8]) -> Result<Self, DefinitionError> {
        let value = parse_yaml_bytes(bytes)?;
        Self::decode_value(value)
    }

    /// Structural decode for project/package listing.
    pub fn decode_yaml_unchecked(bytes: &[u8]) -> Result<Self, DefinitionError> {
        let value = parse_yaml_bytes(bytes)?;
        Self::decode_value_unchecked(value)
    }

    /// Decodes an already materialized JSON value, such as a Settings entry.
    pub fn decode_value(value: Value) -> Result<Self, DefinitionError> {
        let definition = Self::decode_value_unchecked(value)?;
        definition.validate()?;
        Ok(definition)
    }

    /// Structural decode that keeps semantic issues for listing.
    pub fn decode_value_unchecked(value: Value) -> Result<Self, DefinitionError> {
        check_value_bounds(&value)?;
        let definition = decode_object(value)?;
        let compact = serde_json::to_vec(&definition).map_err(|error| {
            DefinitionError::invalid_definition(format!("cannot serialize definition: {error}"))
        })?;
        if compact.len() > MAX_DEFINITION_BYTES {
            return Err(DefinitionError::invalid_definition(
                "definition exceeds 1 MiB of compact JSON",
            ));
        }
        Ok(definition)
    }

    /// The semantic issues a listing shows. Structural issues never reach a
    /// [`Definition`]; they are reported by the decode error instead.
    pub fn issues(&self) -> Vec<String> {
        match self.validate() {
            Ok(()) => Vec::new(),
            Err(error) => vec![error.message().to_string()],
        }
    }

    /// Applies the semantic rules of A.1 and §10.2. Called once at the boundary.
    pub fn validate(&self) -> Result<(), DefinitionError> {
        identity(&self.name, MAX_NAME, "definition name")?;
        if self.schema == Schema::V1 && matches!(self.execution, Execution::Script { .. }) {
            return Err(DefinitionError::invalid_definition(
                "v1 definitions cannot contain a script",
            ));
        }

        let mut names = std::collections::BTreeSet::new();
        for parameter in &self.parameters {
            identity(&parameter.name, MAX_ID, "parameter name")?;
            if !names.insert(parameter.name.as_str()) {
                return Err(DefinitionError::invalid_definition(format!(
                    "duplicate parameter {}",
                    parameter.name
                )));
            }
            if self.schema == Schema::V1
                && parameter
                    .default
                    .as_ref()
                    .is_some_and(|default| !default.is_string())
            {
                return Err(DefinitionError::invalid_definition(format!(
                    "parameter {} must be a string in v1",
                    parameter.name
                )));
            }
        }

        match &self.execution {
            Execution::Steps { steps } => self.validate_steps(steps),
            Execution::Script { source, .. } => {
                if source.len() > MAX_SCRIPT_BYTES {
                    return Err(DefinitionError::invalid_definition(
                        "script source exceeds 256 KiB",
                    ));
                }
                Ok(())
            }
        }
    }

    fn validate_steps(&self, steps: &[Step]) -> Result<(), DefinitionError> {
        if steps.is_empty() || steps.len() > MAX_STEPS {
            return Err(DefinitionError::invalid_definition(format!(
                "steps must contain 1 to {MAX_STEPS} entries"
            )));
        }

        let parameters: std::collections::BTreeSet<&str> = self
            .parameters
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect();
        let mut all = std::collections::BTreeSet::new();
        let mut previous = std::collections::BTreeSet::new();
        for step in steps {
            let stages = step.stages();
            if let Step::Parallel { parallel: _ } = step
                && !(MIN_PARALLEL..=MAX_PARALLEL).contains(&stages.len())
            {
                return Err(DefinitionError::invalid_definition(format!(
                    "parallel must contain {MIN_PARALLEL} to {MAX_PARALLEL} stages"
                )));
            }
            for stage in stages {
                identity(&stage.id, MAX_ID, "stage id")?;
                if stage.agent.as_deref() == Some("") {
                    return Err(DefinitionError::invalid_definition(format!(
                        "stage {} has an empty agent",
                        stage.id
                    )));
                }
                if let Some(model) = &stage.model
                    && (model.provider_id.is_empty() || model.model_id.is_empty())
                {
                    return Err(DefinitionError::invalid_definition(format!(
                        "stage {} has an empty model id",
                        stage.id
                    )));
                }
                if self.schema == Schema::V1 && !stage.target.is_local() {
                    return Err(DefinitionError::invalid_definition(
                        "v1 stages cannot have a target",
                    ));
                }
                if !all.insert(stage.id.as_str()) {
                    return Err(DefinitionError::invalid_definition(format!(
                        "duplicate stage {}",
                        stage.id
                    )));
                }
                let literal = scan_templates(&stage.prompt, &stage.id, |token| match token {
                    Token::Parameter(name) if !parameters.contains(name) => {
                        Err(DefinitionError::invalid_definition(format!(
                            "stage {} references undeclared parameter {name}",
                            stage.id
                        )))
                    }
                    Token::Stage(id) if !previous.contains(id) => {
                        Err(DefinitionError::invalid_definition(format!(
                            "stage {} references stage {id} before it",
                            stage.id
                        )))
                    }
                    _ => Ok(()),
                })?;
                if literal > MAX_PROMPT_BYTES {
                    return Err(DefinitionError::invalid_definition(format!(
                        "stage {} literal prompt exceeds 32 KiB",
                        stage.id
                    )));
                }
            }
            for stage in stages {
                previous.insert(stage.id.as_str());
            }
        }
        Ok(())
    }

    /// Accepts parameter values and applies declared defaults. For a steps
    /// definition every parameter a template references must be a string.
    pub fn accept_parameters(
        &self,
        supplied: Option<&Map<String, Value>>,
    ) -> Result<Parameters, DefinitionError> {
        let supplied = supplied.cloned().unwrap_or_default();
        let declared: std::collections::BTreeSet<&str> = self
            .parameters
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect();
        if let Some(name) = supplied
            .keys()
            .find(|name| !declared.contains(name.as_str()))
        {
            return Err(DefinitionError::invalid_parameters(format!(
                "unknown parameter {name}"
            )));
        }

        let mut values = Map::new();
        let mut total = 0usize;
        for parameter in &self.parameters {
            let value = supplied
                .get(&parameter.name)
                .cloned()
                .or_else(|| parameter.default.clone());
            let value = match value {
                Some(value) => value,
                None if parameter.required.unwrap_or(false) => {
                    return Err(DefinitionError::invalid_parameters(format!(
                        "missing required parameter {}",
                        parameter.name
                    )));
                }
                None if self.schema == Schema::V1 => Value::String(String::new()),
                None => continue,
            };
            if let Some(issue) = parameter_value_issue(&value, self.schema, &parameter.name) {
                return Err(DefinitionError::invalid_parameters(issue));
            }
            total = total.saturating_add(parameter_bytes(&value));
            if total > MAX_PARAMETERS_BYTES {
                return Err(DefinitionError::invalid_parameters(
                    "parameters exceed 256 KiB in total",
                ));
            }
            values.insert(parameter.name.clone(), value);
        }

        if let Execution::Steps { steps } = &self.execution {
            for step in steps {
                for stage in step.stages() {
                    scan_templates(&stage.prompt, &stage.id, |token| {
                        let Token::Parameter(name) = token else {
                            return Ok(());
                        };
                        match values.get(name) {
                            Some(Value::String(_)) => Ok(()),
                            Some(_) => Err(DefinitionError::invalid_parameters(format!(
                                "stage {} uses non-string parameter {name} in a template",
                                stage.id
                            ))),
                            None => Err(DefinitionError::invalid_parameters(format!(
                                "stage {} references parameter {name} without a value",
                                stage.id
                            ))),
                        }
                    })?;
                }
            }
        }
        Ok(Parameters(values))
    }

    /// Renders one stage prompt from the accepted parameters and settled results.
    pub fn render(
        &self,
        stage: &Stage,
        parameters: &Parameters,
        results: &BTreeMap<String, String>,
    ) -> Result<String, DefinitionError> {
        let mut prompt = String::new();
        let mut index = 0usize;
        while let Some(open) = stage.prompt[index..].find("{{") {
            let open = index + open;
            append_prompt(&mut prompt, &stage.prompt[index..open], &stage.id)?;
            let Some(close) = stage.prompt[open + 2..].find("}}") else {
                return Err(DefinitionError::invalid_definition(format!(
                    "stage {} has an unterminated template opener",
                    stage.id
                )));
            };
            let close = open + 2 + close;
            let token = parse_token(&stage.prompt[open + 2..close], &stage.id)?;
            match token {
                Token::Parameter(name) => {
                    let value = parameters
                        .get(name)
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            DefinitionError::invalid_parameters(format!(
                                "stage {} parameter {name} is not a string",
                                stage.id
                            ))
                        })?;
                    append_prompt(&mut prompt, value, &stage.id)?;
                }
                Token::Stage(id) => {
                    let value = results.get(id).ok_or_else(|| {
                        DefinitionError::invalid_parameters(format!(
                            "stage {} references unsettled stage {id}",
                            stage.id
                        ))
                    })?;
                    append_prompt(&mut prompt, value, &stage.id)?;
                }
            }
            index = close + 2;
        }
        append_prompt(&mut prompt, &stage.prompt[index..], &stage.id)?;
        Ok(prompt)
    }

    pub fn steps(&self) -> &[Step] {
        match &self.execution {
            Execution::Steps { steps } => steps,
            Execution::Script { .. } => &[],
        }
    }

    pub fn script(&self) -> Option<&str> {
        match &self.execution {
            Execution::Steps { .. } => None,
            Execution::Script { source, .. } => Some(source),
        }
    }

    pub fn is_script(&self) -> bool {
        matches!(self.execution, Execution::Script { .. })
    }
}

/// The accepted parameter values of one run.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Parameters(Map<String, Value>);

impl Parameters {
    pub(crate) fn from_map(map: Map<String, Value>) -> Self {
        Self(map)
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }

    pub fn map(&self) -> &Map<String, Value> {
        &self.0
    }

    pub fn into_map(self) -> Map<String, Value> {
        self.0
    }
}

/// A definition-boundary failure. `code` is the stable code the tool and
/// management faces return.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DefinitionError {
    #[error("invalid definition: {0}")]
    InvalidDefinition(String),
    #[error("invalid parameters: {0}")]
    InvalidParameters(String),
    #[error("prompt_too_large: {0}")]
    PromptTooLarge(String),
}

impl DefinitionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidDefinition(_) => "invalid_definition",
            Self::InvalidParameters(_) => "invalid_parameters",
            Self::PromptTooLarge(_) => "prompt_too_large",
        }
    }

    /// The diagnostic without the error-code prefix.
    pub fn message(&self) -> &str {
        match self {
            Self::InvalidDefinition(message)
            | Self::InvalidParameters(message)
            | Self::PromptTooLarge(message) => message,
        }
    }

    fn invalid_definition(message: impl Into<String>) -> Self {
        Self::InvalidDefinition(bounded_message(message.into()))
    }
}

fn bounded_message(mut message: String) -> String {
    if message.len() <= MAX_DIAGNOSTIC_BYTES {
        return message;
    }
    let mut end = MAX_DIAGNOSTIC_BYTES;
    while end > 0 && !message.is_char_boundary(end) {
        end -= 1;
    }
    message.truncate(end);
    message
}

impl DefinitionError {
    fn invalid_parameters(message: impl Into<String>) -> Self {
        Self::InvalidParameters(bounded_message(message.into()))
    }

    fn prompt_too_large(message: impl Into<String>) -> Self {
        Self::PromptTooLarge(bounded_message(message.into()))
    }
}

impl Serialize for Definition {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("schema", self.schema.as_str())?;
        map.serialize_entry("name", &self.name)?;
        map.serialize_entry("description", &self.description)?;
        if let Some(policy) = self.policy {
            map.serialize_entry("policy", &policy)?;
        }
        if !self.parameters.is_empty() {
            map.serialize_entry("parameters", &self.parameters)?;
        }
        match (&self.schema, &self.execution) {
            (Schema::V1, Execution::Steps { steps }) => {
                map.serialize_entry("steps", steps)?;
            }
            (Schema::V1, Execution::Script { .. }) => {
                return Err(serde::ser::Error::custom(
                    "v1 definitions cannot contain a script",
                ));
            }
            (Schema::V2, execution) => {
                map.serialize_entry("execution", execution)?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Definition {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let depth = Cell::new(0usize);
        let nodes = Cell::new(0usize);
        let value = StrictSeed {
            depth: &depth,
            nodes: &nodes,
        }
        .deserialize(deserializer)
        .map_err(de::Error::custom)?;
        Self::decode_value(value).map_err(de::Error::custom)
    }
}

impl Serialize for Target {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Local => serializer.serialize_none(),
            Self::Member(fields) => {
                let mut map = serializer.serialize_map(Some(fields.len() + 1))?;
                map.serialize_entry("kind", "member")?;
                for (key, value) in fields {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}

fn decode_object(value: Value) -> Result<Definition, DefinitionError> {
    let mut fields = Fields::new(value, "definition")?;
    let schema = Schema::parse(&fields.required_string("schema")?)?;
    let name = fields.required_string("name")?;
    let description = fields.required_string("description")?;
    let policy = fields
        .optional_string("policy")?
        .map(|policy| Policy::parse(&policy))
        .transpose()?;
    let parameters = fields
        .take("parameters")
        .map(decode_parameters)
        .transpose()?
        .unwrap_or_default();
    let execution = match schema {
        Schema::V1 => {
            let steps = fields.required_array("steps")?;
            Execution::Steps {
                steps: decode_steps(steps, false)?,
            }
        }
        Schema::V2 => {
            let execution = fields.required("execution")?;
            decode_execution(execution)?
        }
    };
    fields.finish()?;
    Ok(Definition {
        schema,
        name,
        description,
        policy,
        parameters,
        execution,
    })
}

fn decode_execution(value: Value) -> Result<Execution, DefinitionError> {
    let mut fields = Fields::new(value, "execution")?;
    let kind = fields.required_string("kind")?;
    match kind.as_str() {
        "steps" => {
            let steps = fields.required_array("steps")?;
            fields.finish()?;
            Ok(Execution::Steps {
                steps: decode_steps(steps, true)?,
            })
        }
        "script" => {
            let language = fields.required_string("language")?;
            if language != "javascript" {
                return Err(DefinitionError::invalid_definition(format!(
                    "unsupported script language {language:?}; expected javascript"
                )));
            }
            let source = fields.required_string("source")?;
            if source.len() > MAX_SCRIPT_BYTES {
                return Err(DefinitionError::invalid_definition(
                    "script source exceeds 256 KiB",
                ));
            }
            fields.finish()?;
            Ok(Execution::Script {
                language: ScriptLanguage::JavaScript,
                source,
            })
        }
        other => Err(DefinitionError::invalid_definition(format!(
            "unsupported execution kind {other:?}"
        ))),
    }
}

fn decode_steps(values: Vec<Value>, v2: bool) -> Result<Vec<Step>, DefinitionError> {
    if values.is_empty() || values.len() > MAX_STEPS {
        return Err(DefinitionError::invalid_definition(format!(
            "steps must contain 1 to {MAX_STEPS} entries"
        )));
    }
    let mut steps = Vec::with_capacity(values.len());
    for (index, value) in values.into_iter().enumerate() {
        let mut fields = Fields::new(value, &format!("steps[{index}]"))?;
        let stage = fields.take("stage");
        let parallel = fields.take("parallel");
        let step = match (stage, parallel) {
            (Some(stage), None) => Step::Stage {
                stage: decode_stage(stage, v2)?,
            },
            (None, Some(Value::Array(values))) => {
                if !(MIN_PARALLEL..=MAX_PARALLEL).contains(&values.len()) {
                    return Err(DefinitionError::invalid_definition(format!(
                        "parallel must contain {MIN_PARALLEL} to {MAX_PARALLEL} stages"
                    )));
                }
                let mut stages = Vec::with_capacity(values.len());
                for value in values {
                    stages.push(decode_stage(value, v2)?);
                }
                Step::Parallel { parallel: stages }
            }
            (None, Some(_)) => {
                return Err(DefinitionError::invalid_definition(
                    "parallel must be an array of stages",
                ));
            }
            (Some(_), Some(_)) => {
                return Err(DefinitionError::invalid_definition(
                    "a step must be either a stage or a parallel group",
                ));
            }
            (None, None) => {
                return Err(DefinitionError::invalid_definition(
                    "a step must contain stage or parallel",
                ));
            }
        };
        fields.finish()?;
        steps.push(step);
    }
    Ok(steps)
}

fn decode_stage(value: Value, v2: bool) -> Result<Stage, DefinitionError> {
    let mut fields = Fields::new(value, "stage")?;
    let id = fields.required_string("id")?;
    let prompt = fields.required_string("prompt")?;
    let agent = fields.optional_string("agent")?;
    let model = fields.take("model").map(decode_model).transpose()?;
    let target = match fields.take("target") {
        Some(value) if v2 => decode_target(value)?,
        Some(_) => {
            return Err(DefinitionError::invalid_definition(
                "v1 stages cannot have a target",
            ));
        }
        None => Target::Local,
    };
    fields.finish()?;
    Ok(Stage {
        id,
        prompt,
        agent,
        model,
        target,
    })
}

fn decode_model(value: Value) -> Result<ModelId, DefinitionError> {
    let mut fields = Fields::new(value, "model")?;
    let provider_id = fields.required_string("providerId")?;
    let model_id = fields.required_string("modelId")?;
    if provider_id.is_empty() || model_id.is_empty() {
        return Err(DefinitionError::invalid_definition(
            "model providerId and modelId must be nonempty",
        ));
    }
    fields.finish()?;
    Ok(ModelId {
        provider_id,
        model_id,
    })
}

fn decode_target(value: Value) -> Result<Target, DefinitionError> {
    let mut fields = Fields::new(value, "target")?;
    let kind = fields.required_string("kind")?;
    match kind.as_str() {
        "local" => {
            fields.finish()?;
            Ok(Target::Local)
        }
        "member" => Ok(Target::Member(fields.into_remaining())),
        other => Err(DefinitionError::invalid_definition(format!(
            "unsupported stage target {other:?}"
        ))),
    }
}

fn decode_parameters(value: Value) -> Result<Vec<Parameter>, DefinitionError> {
    let Value::Array(values) = value else {
        return Err(DefinitionError::invalid_definition(
            "parameters must be an array",
        ));
    };
    let mut parameters = Vec::with_capacity(values.len());
    for (index, value) in values.into_iter().enumerate() {
        let mut fields = Fields::new(value, &format!("parameters[{index}]"))?;
        let name = fields.required_string("name")?;
        identity(&name, MAX_ID, "parameter name")?;
        let description = fields.optional_string("description")?;
        let required = fields.optional_bool("required")?;
        let default = fields.take("default");
        fields.finish()?;
        parameters.push(Parameter {
            name,
            description,
            required,
            default,
        });
    }
    Ok(parameters)
}

fn parameter_value_issue(value: &Value, schema: Schema, name: &str) -> Option<String> {
    match schema {
        Schema::V1 => match value {
            Value::String(text) if text.len() <= MAX_PARAMETER_BYTES => None,
            Value::String(_) => Some(format!("parameter {name} exceeds 32 KiB")),
            _ => Some(format!("parameter {name} must be a string in v1")),
        },
        Schema::V2 => {
            if !json_depth_within(value, MAX_PARAMETER_DEPTH) {
                return Some(format!("parameter {name} exceeds 32 levels of nesting"));
            }
            if parameter_bytes(value) > MAX_PARAMETER_BYTES {
                return Some(format!("parameter {name} exceeds 32 KiB"));
            }
            None
        }
    }
}

/// The bytes a parameter occupies: a string's UTF-8 bytes, or a non-string
/// value's compact JSON.
fn parameter_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        _ => serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len()),
    }
}

fn json_depth_within(value: &Value, limit: usize) -> bool {
    let mut stack = vec![(value, 1usize)];
    while let Some((value, depth)) = stack.pop() {
        if depth > limit {
            return false;
        }
        match value {
            Value::Array(items) => {
                for item in items {
                    stack.push((item, depth + 1));
                }
            }
            Value::Object(fields) => {
                for item in fields.values() {
                    stack.push((item, depth + 1));
                }
            }
            _ => {}
        }
    }
    true
}

#[derive(Debug, Clone, Copy)]
enum Token<'a> {
    Parameter(&'a str),
    Stage(&'a str),
}

fn scan_templates<'a>(
    prompt: &'a str,
    stage: &str,
    mut on_token: impl FnMut(Token<'a>) -> Result<(), DefinitionError>,
) -> Result<usize, DefinitionError> {
    let mut literal = 0usize;
    let mut index = 0usize;
    while let Some(open) = prompt[index..].find("{{") {
        let open = index + open;
        literal = literal.saturating_add(prompt[index..open].len());
        let Some(close) = prompt[open + 2..].find("}}") else {
            return Err(DefinitionError::invalid_definition(
                "unterminated template opener",
            ));
        };
        let close = open + 2 + close;
        on_token(parse_token(&prompt[open + 2..close], stage)?)?;
        index = close + 2;
    }
    Ok(literal.saturating_add(prompt[index..].len()))
}

fn append_prompt(prompt: &mut String, part: &str, stage: &str) -> Result<(), DefinitionError> {
    if prompt.len().saturating_add(part.len()) > MAX_PROMPT_BYTES {
        return Err(DefinitionError::prompt_too_large(format!(
            "stage {stage} rendered prompt exceeds 32 KiB"
        )));
    }
    prompt.push_str(part);
    Ok(())
}

fn parse_token<'a>(token: &'a str, stage: &str) -> Result<Token<'a>, DefinitionError> {
    if let Some(name) = token.strip_prefix("params.") {
        identity(name, MAX_ID, "parameter reference")?;
        return Ok(Token::Parameter(name));
    }
    if let Some(rest) = token.strip_prefix("stages.")
        && let Some(id) = rest.strip_suffix(".result")
    {
        identity(id, MAX_ID, "stage reference")?;
        return Ok(Token::Stage(id));
    }
    Err(DefinitionError::invalid_definition(format!(
        "stage {stage}: invalid template token {{{{{token}}}}}"
    )))
}

fn identity(text: &str, max: usize, what: &str) -> Result<(), DefinitionError> {
    if text.is_empty()
        || text.len() > max
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(DefinitionError::invalid_definition(format!(
            "{what} must match [a-z0-9-]{{1,{max}}}, got {text:?}"
        )));
    }
    Ok(())
}

struct Fields {
    what: String,
    values: Map<String, Value>,
}

impl Fields {
    fn new(value: Value, what: &str) -> Result<Self, DefinitionError> {
        match value {
            Value::Object(values) => Ok(Self {
                what: what.to_string(),
                values,
            }),
            _ => Err(DefinitionError::invalid_definition(format!(
                "{what} must be an object"
            ))),
        }
    }

    fn take(&mut self, key: &str) -> Option<Value> {
        self.values.remove(key)
    }

    fn required(&mut self, key: &str) -> Result<Value, DefinitionError> {
        self.take(key).ok_or_else(|| {
            DefinitionError::invalid_definition(format!("{} is missing {key}", self.what))
        })
    }

    fn required_string(&mut self, key: &str) -> Result<String, DefinitionError> {
        match self.required(key)? {
            Value::String(text) => Ok(text),
            _ => Err(DefinitionError::invalid_definition(format!(
                "{} field {key} must be a string",
                self.what
            ))),
        }
    }

    fn optional_string(&mut self, key: &str) -> Result<Option<String>, DefinitionError> {
        match self.take(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(DefinitionError::invalid_definition(format!(
                "{} field {key} must be a string",
                self.what
            ))),
        }
    }

    fn optional_bool(&mut self, key: &str) -> Result<Option<bool>, DefinitionError> {
        match self.take(key) {
            None => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(value)),
            Some(_) => Err(DefinitionError::invalid_definition(format!(
                "{} field {key} must be a boolean",
                self.what
            ))),
        }
    }

    fn required_array(&mut self, key: &str) -> Result<Vec<Value>, DefinitionError> {
        match self.required(key)? {
            Value::Array(values) => Ok(values),
            _ => Err(DefinitionError::invalid_definition(format!(
                "{} field {key} must be an array",
                self.what
            ))),
        }
    }

    fn into_remaining(self) -> Map<String, Value> {
        self.values
    }

    fn finish(self) -> Result<(), DefinitionError> {
        if let Some(key) = self.values.keys().next() {
            return Err(DefinitionError::invalid_definition(format!(
                "{} has unknown field {key}",
                self.what
            )));
        }
        Ok(())
    }
}

fn parse_json_bytes(bytes: &[u8]) -> Result<Value, DefinitionError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(DefinitionError::invalid_definition(
            "definition exceeds 8 MiB",
        ));
    }
    parse_json(bytes)
}

fn parse_yaml_bytes(bytes: &[u8]) -> Result<Value, DefinitionError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(DefinitionError::invalid_definition(
            "definition file exceeds 8 MiB",
        ));
    }
    let text = std::str::from_utf8(bytes).map_err(|error| {
        DefinitionError::invalid_definition(format!("definition is not UTF-8: {error}"))
    })?;
    yaml_budget(text)?;
    yaml_events_to_value(text)
}

fn parse_json(bytes: &[u8]) -> Result<Value, DefinitionError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let depth = Cell::new(0usize);
    let nodes = Cell::new(0usize);
    let value = StrictSeed {
        depth: &depth,
        nodes: &nodes,
    }
    .deserialize(&mut deserializer)
    .map_err(|error| DefinitionError::invalid_definition(format!("invalid JSON: {error}")))?;
    deserializer
        .end()
        .map_err(|error| DefinitionError::invalid_definition(format!("invalid JSON: {error}")))?;
    Ok(value)
}

struct StrictSeed<'a> {
    depth: &'a Cell<usize>,
    nodes: &'a Cell<usize>,
}

impl<'de, 'a> DeserializeSeed<'de> for StrictSeed<'a> {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        let depth = self.depth.get() + 1;
        if depth > MAX_NESTING {
            return Err(de::Error::custom("definition exceeds 64 levels of nesting"));
        }
        let nodes = self.nodes.get() + 1;
        if nodes > MAX_NODES {
            return Err(de::Error::custom("definition exceeds 100,000 nodes"));
        }
        self.depth.set(depth);
        self.nodes.set(nodes);
        let value = deserializer.deserialize_any(StrictVisitor {
            depth: self.depth,
            nodes: self.nodes,
        })?;
        self.depth.set(depth - 1);
        Ok(value)
    }
}

struct StrictVisitor<'a> {
    depth: &'a Cell<usize>,
    nodes: &'a Cell<usize>,
}

impl<'de, 'a> Visitor<'de> for StrictVisitor<'a> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value > i64::MAX as u64 {
            return Err(E::custom("integer outside the supported i64 range"));
        }
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if !value.is_finite() || integral_out_of_range(value) {
            return Err(E::custom("integer outside the supported i64 range"));
        }
        if decimal_out_of_range(value) {
            return Err(E::custom("decimal outside the exact f64 range"));
        }
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite number"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Value::String(value.to_string()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictVisitor {
            depth: self.depth,
            nodes: self.nodes,
        })
    }

    fn visit_newtype_struct<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = seq.next_element_seed(StrictSeed {
            depth: self.depth,
            nodes: self.nodes,
        })? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut values = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let nodes = self.nodes.get() + 1;
            if nodes > MAX_NODES {
                return Err(de::Error::custom("definition exceeds 100,000 nodes"));
            }
            self.nodes.set(nodes);
            if values.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate key {key:?}")));
            }
            let value = map.next_value_seed(StrictSeed {
                depth: self.depth,
                nodes: self.nodes,
            })?;
            values.insert(key, value);
        }
        Ok(Value::Object(values))
    }
}

fn check_value_bounds(value: &Value) -> Result<(), DefinitionError> {
    let mut nodes = 0usize;
    let mut stack = vec![(value, 1usize)];
    while let Some((value, depth)) = stack.pop() {
        nodes = nodes.saturating_add(1);
        if nodes > MAX_NODES {
            return Err(DefinitionError::invalid_definition(
                "definition exceeds 100,000 nodes",
            ));
        }
        if depth > MAX_NESTING {
            return Err(DefinitionError::invalid_definition(
                "definition exceeds 64 levels of nesting",
            ));
        }
        match value {
            Value::Number(number) => check_number(number)?,
            Value::Array(items) => {
                for item in items {
                    stack.push((item, depth + 1));
                }
            }
            Value::Object(fields) => {
                nodes = nodes.saturating_add(fields.len());
                if nodes > MAX_NODES {
                    return Err(DefinitionError::invalid_definition(
                        "definition exceeds 100,000 nodes",
                    ));
                }
                for item in fields.values() {
                    stack.push((item, depth + 1));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_number(number: &Number) -> Result<(), DefinitionError> {
    if number.as_i64().is_some() {
        return Ok(());
    }
    if number.as_u64().is_some() {
        return Err(DefinitionError::invalid_definition(
            "integer outside the supported i64 range",
        ));
    }
    if let Some(value) = number.as_f64() {
        if !value.is_finite() || integral_out_of_range(value) {
            return Err(DefinitionError::invalid_definition(
                "integer outside the supported i64 range",
            ));
        }
        if decimal_out_of_range(value) {
            return Err(DefinitionError::invalid_definition(
                "decimal outside the exact f64 range",
            ));
        }
        return Ok(());
    }
    Err(DefinitionError::invalid_definition(
        "number is outside the supported range",
    ))
}

fn integral_out_of_range(value: f64) -> bool {
    value.fract() == 0.0
        && (value >= 9_223_372_036_854_775_808.0 || value <= -9_223_372_036_854_775_808.0)
}

fn decimal_out_of_range(value: f64) -> bool {
    value.abs() >= 9_007_199_254_740_992.0
}

#[derive(Clone, Copy, PartialEq)]
enum BudgetKind {
    Scalar,
    Sequence,
    Mapping,
}

#[derive(Clone, Copy)]
struct Budget {
    nodes: usize,
    bytes: usize,
    depth: usize,
    kind: BudgetKind,
    items: usize,
    pairs: usize,
}

enum FrameKind {
    Sequence,
    Mapping,
}

struct Frame {
    kind: FrameKind,
    anchor: usize,
    entries: Vec<Budget>,
    key: Option<Budget>,
    key_is_merge: bool,
    pairs: usize,
}

fn yaml_budget(text: &str) -> Result<(), DefinitionError> {
    let mut parser = Parser::new_from_str(text);
    let mut anchors: BTreeMap<usize, Budget> = BTreeMap::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut root: Option<Budget> = None;
    let mut documents = 0usize;
    while let Some(event) = parser.next_event() {
        match event {
            Ok((Event::DocumentStart(_), _)) => {
                documents += 1;
                if documents > 1 {
                    return Err(DefinitionError::invalid_definition(
                        "a definition file must contain exactly one YAML document",
                    ));
                }
            }
            Ok((Event::Alias(id), _)) => {
                let expanded = anchors.get(&id).copied().ok_or_else(|| {
                    DefinitionError::invalid_definition(format!("YAML alias {id} has no anchor"))
                })?;
                add_budget(&mut stack, &mut root, expanded)?;
            }
            Ok((Event::Scalar(value, style, anchor, tag), _)) => {
                let forced_string = match tag.as_ref() {
                    None => false,
                    Some(tag) if tag.is_yaml_core_schema() && tag.suffix == "str" => true,
                    Some(_) => {
                        return Err(DefinitionError::invalid_definition(
                            "definition YAML cannot contain tags",
                        ));
                    }
                };
                let is_key = stack.last().is_some_and(|frame| {
                    matches!(frame.kind, FrameKind::Mapping) && frame.key.is_none()
                });
                if is_key && let Some(frame) = stack.last_mut() {
                    frame.key_is_merge =
                        value.as_ref() == "<<" && style == ScalarStyle::Plain && !forced_string;
                }
                let budget = scalar_budget(&value, style, is_key, forced_string)?;
                if anchor > 0 {
                    anchors.insert(anchor, budget);
                }
                add_budget(&mut stack, &mut root, budget)?;
            }
            Ok((Event::SequenceStart(anchor, tag), _)) => {
                if tag.is_some() {
                    return Err(DefinitionError::invalid_definition(
                        "definition YAML cannot contain tags",
                    ));
                }
                let depth = stack.len() + 1;
                if depth > MAX_NESTING {
                    return Err(DefinitionError::invalid_definition(
                        "definition exceeds 64 levels of nesting",
                    ));
                }
                stack.push(Frame {
                    kind: FrameKind::Sequence,
                    anchor,
                    entries: Vec::new(),
                    key: None,
                    key_is_merge: false,
                    pairs: 0,
                });
            }
            Ok((Event::MappingStart(anchor, tag), _)) => {
                if tag.is_some() {
                    return Err(DefinitionError::invalid_definition(
                        "definition YAML cannot contain tags",
                    ));
                }
                let depth = stack.len() + 1;
                if depth > MAX_NESTING {
                    return Err(DefinitionError::invalid_definition(
                        "definition exceeds 64 levels of nesting",
                    ));
                }
                stack.push(Frame {
                    kind: FrameKind::Mapping,
                    anchor,
                    entries: Vec::new(),
                    key: None,
                    key_is_merge: false,
                    pairs: 0,
                });
            }
            Ok((Event::SequenceEnd | Event::MappingEnd, _)) => {
                let frame = stack.pop().ok_or_else(|| {
                    DefinitionError::invalid_definition("unexpected YAML collection end")
                })?;
                if matches!(frame.kind, FrameKind::Mapping) && frame.key.is_some() {
                    return Err(DefinitionError::invalid_definition(
                        "YAML mapping has a key without a value",
                    ));
                }
                let budget = frame_budget(&frame);
                if frame.anchor > 0 {
                    anchors.insert(frame.anchor, budget);
                }
                add_budget(&mut stack, &mut root, budget)?;
            }
            Ok(_) => {}
            Err(error) => {
                return Err(DefinitionError::invalid_definition(format!(
                    "invalid YAML: {error}"
                )));
            }
        }
    }
    if !stack.is_empty() {
        return Err(DefinitionError::invalid_definition(
            "YAML ended inside a collection",
        ));
    }
    root.ok_or_else(|| {
        DefinitionError::invalid_definition("a definition file must contain one YAML document")
    })?;
    Ok(())
}

fn scalar_budget(
    value: &str,
    style: ScalarStyle,
    is_key: bool,
    forced_string: bool,
) -> Result<Budget, DefinitionError> {
    let scalar = if is_key || forced_string || style != ScalarStyle::Plain {
        Scalar::String(Cow::Owned(value.to_string()))
    } else {
        Scalar::parse_from_cow(Cow::Owned(value.to_string()))
    };
    let value = scalar_to_value(&scalar)?;
    let bytes = serde_json::to_string(&value)
        .map_err(|error| DefinitionError::invalid_definition(error.to_string()))?
        .len();
    if bytes > MAX_DEFINITION_BYTES {
        return Err(DefinitionError::invalid_definition(
            "definition exceeds 1 MiB of compact JSON",
        ));
    }
    Ok(Budget {
        nodes: 1,
        bytes,
        depth: 1,
        kind: BudgetKind::Scalar,
        items: 0,
        pairs: 0,
    })
}

fn frame_budget(frame: &Frame) -> Budget {
    let nodes = frame
        .entries
        .iter()
        .fold(1usize, |total, entry| total.saturating_add(entry.nodes));
    let payload = frame
        .entries
        .iter()
        .fold(0usize, |total, entry| total.saturating_add(entry.bytes));
    let bytes = match frame.kind {
        FrameKind::Sequence => 2usize
            .saturating_add(payload)
            .saturating_add(frame.entries.len().saturating_sub(1)),
        FrameKind::Mapping => 2usize
            .saturating_add(payload)
            .saturating_add(frame.pairs)
            .saturating_add(frame.pairs.saturating_sub(1)),
    };
    let depth = frame.entries.iter().fold(1usize, |total, entry| {
        total.max(entry.depth.saturating_add(1))
    });
    Budget {
        nodes,
        bytes,
        depth,
        kind: match frame.kind {
            FrameKind::Sequence => BudgetKind::Sequence,
            FrameKind::Mapping => BudgetKind::Mapping,
        },
        items: match frame.kind {
            FrameKind::Sequence => frame.entries.len(),
            FrameKind::Mapping => 0,
        },
        pairs: match frame.kind {
            FrameKind::Sequence => 0,
            FrameKind::Mapping => frame.pairs,
        },
    }
}

fn add_budget(
    stack: &mut [Frame],
    root: &mut Option<Budget>,
    budget: Budget,
) -> Result<(), DefinitionError> {
    let total = if let Some(frame) = stack.last_mut() {
        match frame.kind {
            FrameKind::Sequence => {
                frame.entries.push(budget);
            }
            FrameKind::Mapping => {
                if frame.key.is_none() {
                    frame.key = Some(budget);
                } else if let Some(_key) = frame.key.take() {
                    if frame.key_is_merge {
                        frame.key_is_merge = false;
                        match budget.kind {
                            BudgetKind::Mapping => {
                                frame.pairs = frame.pairs.saturating_add(budget.pairs);
                                frame.entries.push(Budget {
                                    nodes: budget.nodes.saturating_sub(1),
                                    bytes: budget.bytes.saturating_sub(2),
                                    depth: budget.depth,
                                    ..budget
                                });
                            }
                            BudgetKind::Sequence => {
                                let items = budget.items;
                                frame.pairs = frame.pairs.saturating_add(budget.pairs);
                                frame.entries.push(Budget {
                                    nodes: budget.nodes.saturating_sub(items),
                                    bytes: budget
                                        .bytes
                                        .saturating_sub(2 + items.saturating_sub(1) + 2 * items),
                                    depth: budget.depth,
                                    ..budget
                                });
                            }
                            BudgetKind::Scalar => {
                                frame.entries.push(budget);
                            }
                        }
                    } else {
                        frame.entries.push(_key);
                        frame.pairs += 1;
                        frame.entries.push(budget);
                    }
                }
            }
        }
        None
    } else {
        *root = Some(budget);
        Some(budget)
    };
    if budget.depth.saturating_add(stack.len()) > MAX_NESTING {
        return Err(DefinitionError::invalid_definition(
            "definition exceeds 64 levels of nesting after alias expansion",
        ));
    }
    if let Some(total) = total {
        check_budget(total)?;
    }
    Ok(())
}

fn check_budget(total: Budget) -> Result<(), DefinitionError> {
    if total.nodes > MAX_NODES || total.bytes > MAX_DEFINITION_BYTES {
        return Err(DefinitionError::invalid_definition(
            "definition exceeds 100,000 nodes or 1 MiB of compact JSON after alias expansion",
        ));
    }
    if total.depth > MAX_NESTING {
        return Err(DefinitionError::invalid_definition(
            "definition exceeds 64 levels of nesting after alias expansion",
        ));
    }
    Ok(())
}

enum YamlFrame {
    Mapping {
        pending: Option<(String, ScalarStyle)>,
        entries: Vec<(String, ScalarStyle, Value)>,
    },
    Sequence(Vec<Value>),
}

struct YamlFrameState {
    node: YamlFrame,
    anchor: usize,
}

fn yaml_scalar(value: &str, style: ScalarStyle) -> Scalar<'static> {
    if style == ScalarStyle::Plain {
        Scalar::parse_from_cow(Cow::Owned(value.to_string()))
    } else {
        Scalar::String(Cow::Owned(value.to_string()))
    }
}

fn yaml_add_value(
    stack: &mut [YamlFrameState],
    root: &mut Option<Value>,
    value: Value,
) -> Result<(), DefinitionError> {
    if let Some(frame) = stack.last_mut() {
        match &mut frame.node {
            YamlFrame::Sequence(values) => values.push(value),
            YamlFrame::Mapping { pending, entries } => {
                let Some((key, style)) = pending.take() else {
                    return Err(DefinitionError::invalid_definition(
                        "YAML mapping value has no key",
                    ));
                };
                entries.push((key, style, value));
            }
        }
    } else if root.replace(value).is_some() {
        return Err(DefinitionError::invalid_definition(
            "a definition file must contain one YAML document",
        ));
    }
    Ok(())
}

fn yaml_mapping(
    mut merged: Vec<Map<String, Value>>,
    explicit: Map<String, Value>,
    entries: Vec<(String, ScalarStyle, Value)>,
) -> Result<Value, DefinitionError> {
    let mut explicit_map = explicit;
    for (key, style, value) in entries {
        if key == "<<" && style == ScalarStyle::Plain {
            match value {
                Value::Object(map) => merged.push(map),
                Value::Array(items) => {
                    for item in items {
                        let Value::Object(map) = item else {
                            return Err(DefinitionError::invalid_definition(
                                "YAML merge value must be a mapping",
                            ));
                        };
                        merged.push(map);
                    }
                }
                _ => {
                    return Err(DefinitionError::invalid_definition(
                        "YAML merge value must be a mapping",
                    ));
                }
            }
            continue;
        }
        if explicit_map.contains_key(&key) {
            return Err(DefinitionError::invalid_definition(format!(
                "duplicate key {key:?}"
            )));
        }
        explicit_map.insert(key, value);
    }
    let mut output = Map::new();
    for map in merged {
        for (key, value) in map {
            output.entry(key).or_insert(value);
        }
    }
    for (key, value) in explicit_map {
        output.insert(key, value);
    }
    Ok(Value::Object(output))
}

fn yaml_events_to_value(text: &str) -> Result<Value, DefinitionError> {
    let mut parser = Parser::new_from_str(text);
    let mut anchors: BTreeMap<usize, Value> = BTreeMap::new();
    let mut stack: Vec<YamlFrameState> = Vec::new();
    let mut root = None;
    let mut nodes = 0usize;
    while let Some(event) = parser.next_event() {
        match event {
            Ok((Event::Scalar(value, style, anchor, tag), _)) => {
                let forced_string = match tag.as_ref() {
                    None => false,
                    Some(tag) if tag.is_yaml_core_schema() && tag.suffix == "str" => true,
                    Some(_) => {
                        return Err(DefinitionError::invalid_definition(
                            "definition YAML cannot contain tags",
                        ));
                    }
                };
                nodes = nodes.saturating_add(1);
                if nodes > MAX_NODES {
                    return Err(DefinitionError::invalid_definition(
                        "definition exceeds 100,000 nodes after alias expansion",
                    ));
                }
                let is_key = stack.last().is_some_and(|frame| {
                    matches!(&frame.node, YamlFrame::Mapping { pending: None, .. })
                });
                if is_key {
                    let key = if forced_string {
                        value.to_string()
                    } else {
                        let Scalar::String(key) = yaml_scalar(&value, style) else {
                            return Err(DefinitionError::invalid_definition(
                                "definition mapping keys must be strings",
                            ));
                        };
                        key.to_string()
                    };
                    stack
                        .last_mut()
                        .and_then(|frame| match &mut frame.node {
                            YamlFrame::Mapping { pending, .. } => {
                                *pending = Some((
                                    key.to_string(),
                                    if forced_string {
                                        ScalarStyle::SingleQuoted
                                    } else {
                                        style
                                    },
                                ));
                                Some(())
                            }
                            YamlFrame::Sequence(_) => None,
                        })
                        .ok_or_else(|| {
                            DefinitionError::invalid_definition(
                                "definition mapping keys must be strings",
                            )
                        })?;
                    continue;
                }
                let value = if forced_string {
                    Value::String(value.to_string())
                } else {
                    scalar_to_value(&yaml_scalar(&value, style))?
                };
                if anchor > 0 {
                    anchors.insert(anchor, value.clone());
                }
                yaml_add_value(&mut stack, &mut root, value)?;
            }
            Ok((Event::Alias(id), _)) => {
                if stack.last().is_some_and(|frame| {
                    matches!(&frame.node, YamlFrame::Mapping { pending: None, .. })
                }) {
                    return Err(DefinitionError::invalid_definition(
                        "definition mapping keys must be strings",
                    ));
                }
                let value = anchors.get(&id).cloned().ok_or_else(|| {
                    DefinitionError::invalid_definition(format!("YAML alias {id} has no anchor"))
                })?;
                yaml_add_value(&mut stack, &mut root, value)?;
            }
            Ok((Event::SequenceStart(anchor, tag), _)) => {
                if tag.is_some() {
                    return Err(DefinitionError::invalid_definition(
                        "definition YAML cannot contain tags",
                    ));
                }
                if stack.last().is_some_and(|frame| {
                    matches!(&frame.node, YamlFrame::Mapping { pending: None, .. })
                }) {
                    return Err(DefinitionError::invalid_definition(
                        "definition mapping keys must be strings",
                    ));
                }
                stack.push(YamlFrameState {
                    node: YamlFrame::Sequence(Vec::new()),
                    anchor,
                });
            }
            Ok((Event::MappingStart(anchor, tag), _)) => {
                if tag.is_some() {
                    return Err(DefinitionError::invalid_definition(
                        "definition YAML cannot contain tags",
                    ));
                }
                if stack.last().is_some_and(|frame| {
                    matches!(&frame.node, YamlFrame::Mapping { pending: None, .. })
                }) {
                    return Err(DefinitionError::invalid_definition(
                        "definition mapping keys must be strings",
                    ));
                }
                stack.push(YamlFrameState {
                    node: YamlFrame::Mapping {
                        pending: None,
                        entries: Vec::new(),
                    },
                    anchor,
                });
            }
            Ok((Event::SequenceEnd | Event::MappingEnd, _)) => {
                let frame = stack.pop().ok_or_else(|| {
                    DefinitionError::invalid_definition("unexpected YAML collection end")
                })?;
                let value = match frame.node {
                    YamlFrame::Sequence(values) => Value::Array(values),
                    YamlFrame::Mapping { pending, entries } => {
                        if pending.is_some() {
                            return Err(DefinitionError::invalid_definition(
                                "YAML mapping has a key without a value",
                            ));
                        }
                        yaml_mapping(Vec::new(), Map::new(), entries)?
                    }
                };
                if frame.anchor > 0 {
                    anchors.insert(frame.anchor, value.clone());
                }
                yaml_add_value(&mut stack, &mut root, value)?;
            }
            Ok((Event::DocumentStart(_), _)) => {}
            Ok(_) => {}
            Err(error) => {
                return Err(DefinitionError::invalid_definition(format!(
                    "invalid YAML: {error}"
                )));
            }
        }
    }
    if !stack.is_empty() {
        return Err(DefinitionError::invalid_definition(
            "YAML ended inside a collection",
        ));
    }
    root.ok_or_else(|| {
        DefinitionError::invalid_definition("a definition file must contain one YAML document")
    })
}

fn scalar_to_value(scalar: &Scalar<'_>) -> Result<Value, DefinitionError> {
    match scalar {
        Scalar::Null => Ok(Value::Null),
        Scalar::Boolean(value) => Ok(Value::Bool(*value)),
        Scalar::Integer(value) => Ok(Value::Number(Number::from(*value))),
        Scalar::FloatingPoint(value) => {
            if !value.0.is_finite() || integral_out_of_range(value.0) {
                return Err(DefinitionError::invalid_definition(
                    "integer outside the supported i64 range",
                ));
            }
            if decimal_out_of_range(value.0) {
                return Err(DefinitionError::invalid_definition(
                    "decimal outside the exact f64 range",
                ));
            }
            Number::from_f64(value.0).map(Value::Number).ok_or_else(|| {
                DefinitionError::invalid_definition("definition YAML has a non-finite number")
            })
        }
        Scalar::String(text) => Ok(Value::String(text.to_string())),
    }
}
