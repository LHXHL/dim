use dim_workflow::definition::{
    MAX_DEFINITION_BYTES, MAX_FILE_BYTES, MAX_PARAMETER_DEPTH, MAX_PROMPT_BYTES, MAX_SCRIPT_BYTES,
};
use dim_workflow::{Definition, DefinitionError, Parameters, Schema, Target};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const V1_YAML: &str = r#"
schema: dim.workflow/v1
name: review
description: Analyze and review
policy: workspace_write
parameters:
  - name: task
    required: true
steps:
  - stage:
      id: analyze
      prompt: "Analyze {{params.task}}."
  - parallel:
      - id: correctness
        prompt: "Review {{stages.analyze.result}}."
      - id: security
        prompt: "Secure {{stages.analyze.result}}."
"#;

const V1_JSON: &str = r#"{
  "schema": "dim.workflow/v1",
  "name": "review",
  "description": "Analyze and review",
  "policy": "workspace_write",
  "parameters": [{"name": "task", "required": true}],
  "steps": [
    {"stage": {"id": "analyze", "prompt": "Analyze {{params.task}}."}},
    {"parallel": [
      {"id": "correctness", "prompt": "Review {{stages.analyze.result}}."},
      {"id": "security", "prompt": "Secure {{stages.analyze.result}}."}
    ]}
  ]
}"#;

fn v2_steps() -> String {
    r#"{
      "schema": "dim.workflow/v2",
      "name": "review",
      "description": "Analyze and review",
      "parameters": [{"name": "task", "default": "a task"}],
      "execution": {
        "kind": "steps",
        "steps": [{"stage": {"id": "analyze", "prompt": "Analyze {{params.task}}."}}]
      }
    }"#
    .to_string()
}

fn script(source: &str) -> String {
    format!(
        r#"{{"schema":"dim.workflow/v2","name":"dynamic","description":"Dynamic","execution":{{"kind":"script","language":"javascript","source":{}}}}}"#,
        serde_json::to_string(source).unwrap()
    )
}

fn rendered(definition: &Definition, results: &[(&str, &str)]) -> String {
    let parameters = definition.accept_parameters(None).unwrap();
    let results: BTreeMap<String, String> = results
        .iter()
        .map(|(id, result)| ((*id).to_string(), (*result).to_string()))
        .collect();
    let stage = definition.steps()[0].stages()[0].clone();
    definition.render(&stage, &parameters, &results).unwrap()
}

#[test]
fn numeric_defaults_agree_between_json_and_yaml() {
    let text = v2_steps().replace(r#""default": "a task""#, r#""default": 9007199254740993"#);
    let json = Definition::decode_json(text.as_bytes()).unwrap();
    let yaml = "schema: dim.workflow/v2\nname: review\ndescription: Analyze and review\nparameters:\n  - name: task\n    default: 9007199254740993\nexecution:\n  kind: steps\n  steps:\n    - stage:\n        id: analyze\n        prompt: \"Analyze {{params.task}}\"\n";
    let yaml = Definition::decode_yaml(yaml.as_bytes()).unwrap();
    assert_eq!(
        serde_json::to_value(json).unwrap()["parameters"][0]["default"],
        json!(9007199254740993_u64)
    );
    assert_eq!(
        serde_json::to_value(yaml).unwrap()["parameters"][0]["default"],
        json!(9007199254740993_u64)
    );
}

#[test]
fn decimal_defaults_below_2_53_agree_between_json_and_yaml() {
    for literal in ["9007199254740991.0", "4503599627370495.5"] {
        let text = v2_steps().replace(
            r#""default": "a task""#,
            &format!(r#""default": {literal}"#),
        );
        let json = Definition::decode_json(text.as_bytes()).unwrap();
        let yaml = format!(
            "schema: dim.workflow/v2\nname: review\ndescription: Analyze and review\nparameters:\n  - name: task\n    default: {literal}\nexecution:\n  kind: steps\n  steps:\n    - stage:\n        id: analyze\n        prompt: \"Analyze {{params.task}}\"\n"
        );
        let yaml = Definition::decode_yaml(yaml.as_bytes()).unwrap();
        assert_eq!(
            serde_json::to_value(json.parameters[0].default.clone()).unwrap(),
            serde_json::to_value(yaml.parameters[0].default.clone()).unwrap(),
            "{literal}"
        );
    }
}

#[test]
fn wide_decimal_defaults_are_rejected_in_both_inputs() {
    let text = v2_steps().replace(r#""default": "a task""#, r#""default": 9007199254740993.0"#);
    assert!(Definition::decode_json(text.as_bytes()).is_err());
    let yaml = "schema: dim.workflow/v2\nname: review\ndescription: Analyze and review\nparameters:\n  - name: task\n    default: 9007199254740993.0\nexecution:\n  kind: steps\n  steps:\n    - stage:\n        id: analyze\n        prompt: \"Analyze {{params.task}}\"\n";
    assert!(Definition::decode_yaml(yaml.as_bytes()).is_err());
}

#[test]
fn unchecked_decode_keeps_semantic_issues_for_listing() {
    let text = v2_steps().replace("{{params.task}}", "{{stages.later.result}}");
    assert!(Definition::decode_json(text.as_bytes()).is_err());
    let definition = Definition::decode_json_unchecked(text.as_bytes()).unwrap();
    assert!(
        definition
            .issues()
            .iter()
            .any(|issue| issue.contains("before it")),
        "{:?}",
        definition.issues()
    );
}

#[test]
fn out_of_range_integers_are_rejected_in_both_inputs() {
    for value in [
        "9223372036854775808",
        "9223372036854775809",
        "-9223372036854775809",
        "18446744073709551615",
    ] {
        let text = v2_steps().replace(r#""default": "a task""#, &format!(r#""default": {value}"#));
        assert!(Definition::decode_json(text.as_bytes()).is_err(), "{value}");
        let yaml = format!(
            "schema: dim.workflow/v2\nname: review\ndescription: Analyze and review\nparameters:\n  - name: task\n    default: {value}\nexecution:\n  kind: steps\n  steps:\n    - stage:\n        id: analyze\n        prompt: \"Analyze {{params.task}}\"\n"
        );
        assert!(Definition::decode_yaml(yaml.as_bytes()).is_err(), "{value}");
    }
    let value = json!({
        "schema": "dim.workflow/v2",
        "name": "review",
        "description": "review",
        "parameters": [{"name": "task", "default": u64::MAX}],
        "execution": {"kind": "script", "language": "javascript", "source": ""}
    });
    assert!(Definition::decode_value(value).is_err());
}

#[test]
fn v1_absent_optional_parameters_render_empty() {
    let text = r#"{"schema":"dim.workflow/v1","name":"review","description":"Review","parameters":[{"name":"task"}],"steps":[{"stage":{"id":"analyze","prompt":"Analyze {{params.task}}."}}]}"#;
    let definition = Definition::decode_json(text.as_bytes()).unwrap();
    let parameters = definition.accept_parameters(None).unwrap();
    assert_eq!(parameters.get("task"), Some(&json!("")));
    assert_eq!(rendered(&definition, &[]), "Analyze .");
}

#[test]
fn v1_round_trips_through_its_wire_shape() {
    let definition = Definition::decode_yaml(V1_YAML.as_bytes()).unwrap();
    let encoded = serde_json::to_string(&definition).unwrap();
    assert!(encoded.contains("\"steps\":[{\"stage\":{"), "{encoded}");
    assert_eq!(
        Definition::decode_json(encoded.as_bytes()).unwrap(),
        definition
    );
}

#[test]
fn v1_yaml_and_json_produce_the_same_definition() {
    let yaml = Definition::decode_yaml(V1_YAML.as_bytes()).unwrap();
    let json = Definition::decode_json(V1_JSON.as_bytes()).unwrap();
    assert_eq!(yaml, json);
    assert_eq!(yaml.schema, Schema::V1);
    assert_eq!(yaml.steps().len(), 2);
    assert_eq!(yaml.steps()[1].stages().len(), 2);
}

#[test]
fn v2_steps_yaml_and_json_produce_the_same_definition() {
    let json = Definition::decode_json(v2_steps().as_bytes()).unwrap();
    let yaml = "schema: dim.workflow/v2\nname: review\ndescription: Analyze and review\nparameters:\n  - name: task\n    default: a task\nexecution:\n  kind: steps\n  steps:\n    - stage:\n        id: analyze\n        prompt: \"Analyze {{params.task}}.\"\n";
    let yaml = Definition::decode_yaml(yaml.as_bytes()).unwrap();
    assert_eq!(json, yaml);
}

#[test]
fn v2_script_round_trips() {
    let definition = Definition::decode_json(
        script("return await workflow.stage({id: 'a', prompt: 'x'})").as_bytes(),
    )
    .unwrap();
    assert!(definition.is_script());
    assert_eq!(definition.steps().len(), 0);
    assert_eq!(
        definition.script(),
        Some("return await workflow.stage({id: 'a', prompt: 'x'})")
    );
    let encoded = serde_json::to_string(&definition).unwrap();
    assert_eq!(
        Definition::decode_json(encoded.as_bytes()).unwrap(),
        definition
    );
}

#[test]
fn unknown_fields_are_rejected() {
    let text = v2_steps().replace(
        "\"name\": \"review\"",
        "\"name\": \"review\", \"unknown\": true",
    );
    assert!(matches!(
        Definition::decode_json(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("unknown field")
    ));
}

#[test]
fn duplicate_json_keys_are_rejected() {
    let text = r#"{"schema":"dim.workflow/v1","name":"a","name":"b","description":"d","steps":[]}"#;
    assert!(matches!(
        Definition::decode_json(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("duplicate key")
    ));
}

#[test]
fn duplicate_yaml_keys_are_rejected() {
    let text = "schema: dim.workflow/v1\nschema: dim.workflow/v2\n";
    assert!(matches!(
        Definition::decode_yaml(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(_))
    ));
}

#[test]
fn json_nesting_is_bounded() {
    let mut nested = json!(null);
    for _ in 0..65 {
        nested = json!([nested]);
    }
    let text = v2_steps().replace(
        r#""description": "Analyze and review""#,
        &format!(r#""description": "Analyze and review", "nested": {nested}"#),
    );
    assert!(matches!(
        Definition::decode_json(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("64 levels")
    ));
}

#[test]
fn yaml_nesting_is_bounded() {
    let nested = format!("{}0{}", "[".repeat(65), "]".repeat(65));
    let text = format!(
        "schema: dim.workflow/v2\nname: deep\ndescription: {nested}\nparameters: []\nexecution: {{kind: script, language: javascript, source: \"\"}}\n"
    );
    assert!(matches!(
        Definition::decode_yaml(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("64 levels")
    ));
}

#[test]
fn yaml_aliases_within_budget_are_expanded() {
    let text = "schema: dim.workflow/v2\nname: alias\ndescription: alias\nparameters:\n  - name: first\n    default: &shared \"value\"\n  - name: second\n    default: *shared\nexecution: {kind: script, language: javascript, source: \"\"}\n";
    let definition = Definition::decode_yaml(text.as_bytes()).unwrap();
    assert_eq!(definition.parameters[0].default, Some(json!("value")));
    assert_eq!(definition.parameters[1].default, Some(json!("value")));
}

#[test]
fn yaml_merge_keys_inherit_and_override() {
    let text = "schema: dim.workflow/v2\nname: merge\ndescription: merge\nparameters:\n  - name: base\n    default: &base {x: 1, y: 2}\n  - name: merged\n    default:\n      <<: *base\n      y: 3\nexecution: {kind: script, language: javascript, source: \"\"}\n";
    let definition = Definition::decode_yaml(text.as_bytes()).unwrap();
    assert_eq!(
        definition.parameters[1].default,
        Some(json!({"x": 1, "y": 3}))
    );
}

#[test]
fn quoted_yaml_merge_key_stays_data() {
    let text = "schema: dim.workflow/v2\nname: quoted\ndescription: quoted\nparameters:\n  - name: value\n    default: {\"<<\": {x: 1}}\nexecution: {kind: script, language: javascript, source: \"\"}\n";
    let definition = Definition::decode_yaml(text.as_bytes()).unwrap();
    assert_eq!(
        definition.parameters[0].default,
        Some(json!({"<<": {"x": 1}}))
    );
}

#[test]
fn a_string_tagged_merge_key_stays_data() {
    let text = "schema: dim.workflow/v2\nname: tagged-merge\ndescription: tagged\nparameters:\n  - name: value\n    default: {!!str <<: {x: 1}}\nexecution: {kind: script, language: javascript, source: \"\"}\n";
    let definition = Definition::decode_yaml(text.as_bytes()).unwrap();
    assert_eq!(
        definition.parameters[0].default,
        Some(json!({"<<": {"x": 1}}))
    );
}

#[test]
fn yaml_explicit_tags_are_strings_or_rejected() {
    let text = "schema: dim.workflow/v2\nname: tagged\ndescription: tagged\nparameters:\n  - name: value\n    default: !!str 1\nexecution: {kind: script, language: javascript, source: \"\"}\n";
    let definition = Definition::decode_yaml(text.as_bytes()).unwrap();
    assert_eq!(definition.parameters[0].default, Some(json!("1")));
    let text = text.replace("!!str 1", "!foo bar");
    assert!(matches!(
        Definition::decode_yaml(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("cannot contain tags")
    ));
    let text = text.replace("!foo bar", "!foo {x: 1}");
    assert!(matches!(
        Definition::decode_yaml(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("cannot contain tags")
    ));
}

#[test]
fn yaml_requires_exactly_one_document_before_loading() {
    let text = "schema: dim.workflow/v2\nname: one\ndescription: one\nexecution: {kind: script, language: javascript, source: \"\"}\n---\nschema: dim.workflow/v2\nname: two\ndescription: two\nexecution: {kind: script, language: javascript, source: \"\"}\n";
    assert!(matches!(
        Definition::decode_yaml(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("exactly one")
    ));
}

#[test]
fn yaml_aliases_are_bounded() {
    let mut text = String::from(
        "schema: dim.workflow/v2\nname: alias\ndescription: alias\nparameters: []\nexecution: {kind: script, language: javascript, source: \"\"}\na0: &a0 [0,0,0,0,0,0,0,0,0,0]\n",
    );
    for level in 1..=6 {
        let refs = format!("*a{},", level - 1).repeat(10);
        text.push_str(&format!(
            "a{level}: &a{level} [{}]\n",
            refs.trim_end_matches(',')
        ));
    }
    assert!(matches!(
        Definition::decode_yaml(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("alias")
    ));
}

#[test]
fn the_node_budget_is_bounded() {
    let items = vec!["0"; 100_001].join(",");
    let text = v2_steps().replace(
        r#""default": "a task""#,
        &format!(r#""default": [{items}]"#),
    );
    assert!(matches!(
        Definition::decode_json(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("100,000 nodes")
    ));
}

#[test]
fn definition_files_are_bounded_before_parsing() {
    let bytes = vec![b' '; MAX_FILE_BYTES + 1];
    assert!(matches!(
        Definition::decode_json(&bytes),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("8 MiB")
    ));
    assert!(matches!(
        Definition::decode_yaml(&bytes),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("8 MiB")
    ));
}

#[test]
fn yaml_keys_must_be_strings() {
    let text = "schema: dim.workflow/v2\nname: keys\ndescription: keys\nparameters: []\nexecution: {kind: script, language: javascript, source: \"\"}\n1: 2\n";
    assert!(matches!(
        Definition::decode_yaml(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("keys must be strings")
    ));
}

#[test]
fn trailing_json_is_rejected() {
    let mut text = v2_steps();
    text.push('x');
    assert!(matches!(
        Definition::decode_json(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(_))
    ));
}

#[test]
fn v2_requires_one_execution_shape() {
    for execution in [
        r#"null"#,
        r#"{"kind":"other"}"#,
        r#"{"kind":"steps"}"#,
        r#"{"kind":"script","language":"typescript","source":""}"#,
        r#"{"kind":"script","language":"javascript"}"#,
        r#"{"kind":"script","language":"javascript","source":"","extra":true}"#,
    ] {
        let text = format!(
            r#"{{"schema":"dim.workflow/v2","name":"a","description":"d","execution":{execution}}}"#
        );
        assert!(
            Definition::decode_json(text.as_bytes()).is_err(),
            "{execution}"
        );
    }

    let text = v2_steps().replace(
        r#""description": "Analyze and review","#,
        r#""description": "Analyze and review", "steps": [],"#,
    );
    assert!(Definition::decode_json(text.as_bytes()).is_err());
}

#[test]
fn v1_requires_a_description() {
    let text =
        r#"{"schema":"dim.workflow/v1","name":"a","steps":[{"stage":{"id":"s","prompt":"p"}}]}"#;
    assert!(matches!(
        Definition::decode_json(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("description")
    ));
}

#[test]
fn stage_and_parameter_identities_are_checked() {
    let duplicate_stage = v2_steps().replace(
        "\"steps\": [{\"stage\": {\"id\": \"analyze\", \"prompt\": \"Analyze {{params.task}}.\"}}]",
        "\"steps\": [{\"stage\": {\"id\": \"same\", \"prompt\": \"p\"}}, {\"stage\": {\"id\": \"same\", \"prompt\": \"p\"}}]",
    );
    assert!(matches!(
        Definition::decode_json(duplicate_stage.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("duplicate stage")
    ));

    let duplicate_parameter = v2_steps().replace(
        "\"parameters\": [{\"name\": \"task\", \"default\": \"a task\"}]",
        "\"parameters\": [{\"name\": \"task\"}, {\"name\": \"task\"}]",
    );
    assert!(matches!(
        Definition::decode_json(duplicate_parameter.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("duplicate parameter")
    ));
}

#[test]
fn template_references_must_be_declared_and_earlier() {
    let undeclared = v2_steps().replace("{{params.task}}", "{{params.missing}}");
    assert!(matches!(
        Definition::decode_json(undeclared.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("undeclared parameter")
    ));

    let forward = v2_steps().replace("{{params.task}}", "{{stages.later.result}}");
    assert!(matches!(
        Definition::decode_json(forward.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("before it")
    ));

    let sibling = r#"{
      "schema":"dim.workflow/v2","name":"a","description":"d",
      "execution":{"kind":"steps","steps":[{"parallel":[
        {"id":"a","prompt":"{{stages.b.result}}"},
        {"id":"b","prompt":"b"}
      ]}]}
    }"#;
    assert!(matches!(
        Definition::decode_json(sibling.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("before it")
    ));
}

#[test]
fn literal_braces_and_standalone_closers_are_preserved() {
    let text = v2_steps().replace(
        "Analyze {{params.task}}.",
        "Analyze {\\\"a\\\":{\\\"b\\\":1}} and }} then {{params.task}}.",
    );
    let definition = Definition::decode_json(text.as_bytes()).unwrap();
    assert_eq!(
        rendered(&definition, &[]),
        "Analyze {\"a\":{\"b\":1}} and }} then a task."
    );
}

#[test]
fn unterminated_and_malformed_tokens_are_rejected() {
    for prompt in ["Analyze {{params.task", "Analyze {{ params.task }}"] {
        let text = v2_steps().replace("Analyze {{params.task}}.", prompt);
        assert!(matches!(
            Definition::decode_json(text.as_bytes()),
            Err(DefinitionError::InvalidDefinition(_))
        ));
    }
}

#[test]
fn v1_parameters_are_strings_and_v2_parameters_are_json() {
    let v1 = V1_JSON.replace(
        r#"{"name": "task", "required": true}"#,
        r#"{"name": "task", "default": 1}"#,
    );
    assert!(matches!(
        Definition::decode_json(v1.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("must be a string in v1")
    ));

    let v2 = v2_steps()
        .replace(
            r#""default": "a task""#,
            r#""default": {"task": [1, true, null]}"#,
        )
        .replace("Analyze {{params.task}}.", "Analyze.");
    let definition = Definition::decode_json(v2.as_bytes()).unwrap();
    let parameters = definition.accept_parameters(None).unwrap();
    assert_eq!(
        parameters.get("task"),
        Some(&json!({"task": [1, true, null]}))
    );
}

#[test]
fn a_steps_template_requires_string_parameters() {
    let text = v2_steps().replace(r#""default": "a task""#, r#""default": {"nested": true}"#);
    let definition = Definition::decode_json(text.as_bytes()).unwrap();
    assert!(matches!(
        definition.accept_parameters(None),
        Err(DefinitionError::InvalidParameters(message)) if message.contains("non-string parameter")
    ));
}

#[test]
fn parameter_bounds_are_enforced() {
    let too_large = "x".repeat(32 * 1024 + 1);
    let text = v2_steps().replace(
        r#""default": "a task""#,
        &format!(
            "\"default\": {}",
            serde_json::to_string(&too_large).unwrap()
        ),
    );
    let definition = Definition::decode_json(text.as_bytes()).unwrap();
    assert!(matches!(
        definition.accept_parameters(None),
        Err(DefinitionError::InvalidParameters(message)) if message.contains("32 KiB")
    ));

    let mut nested = json!(null);
    for _ in 0..=MAX_PARAMETER_DEPTH {
        nested = json!([nested]);
    }
    let text = v2_steps().replace(r#""default": "a task""#, &format!("\"default\": {nested}"));
    let definition = Definition::decode_json(text.as_bytes()).unwrap();
    assert!(matches!(
        definition.accept_parameters(None),
        Err(DefinitionError::InvalidParameters(message)) if message.contains("levels of nesting")
    ));
}

#[test]
fn definitions_are_limited_to_one_mib_of_compact_json() {
    let description = "x".repeat(MAX_DEFINITION_BYTES + 1);
    let text = v2_steps().replace(
        "\"description\": \"Analyze and review\"",
        &format!("\"description\": {description:?}"),
    );
    assert!(matches!(
        Definition::decode_json(text.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("1 MiB")
    ));
}

#[test]
fn script_source_is_bounded() {
    let source = "x".repeat(MAX_SCRIPT_BYTES + 1);
    assert!(matches!(
        Definition::decode_json(script(&source).as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("256 KiB")
    ));
}

#[test]
fn rendered_prompts_are_bounded() {
    let text = v2_steps().replace("Analyze {{params.task}}.", "{{params.task}}");
    let definition = Definition::decode_json(text.as_bytes()).unwrap();
    let stage = definition.steps()[0].stages()[0].clone();
    let too_large = "x".repeat(MAX_PROMPT_BYTES + 1);
    let parameters: Parameters = serde_json::from_value(json!({"task": too_large})).unwrap();
    assert!(matches!(
        definition.render(&stage, &parameters, &BTreeMap::new()),
        Err(DefinitionError::PromptTooLarge(_))
    ));
}

#[test]
fn targets_are_v2_only_and_member_fields_are_preserved() {
    let local = v2_steps().replace(
        r#""prompt": "Analyze {{params.task}}.""#,
        r#""prompt": "Analyze {{params.task}}.", "target": {"kind": "local"}"#,
    );
    let definition = Definition::decode_json(local.as_bytes()).unwrap();
    assert!(definition.steps()[0].stages()[0].target.is_local());

    let member = v2_steps().replace(
        r#""prompt": "Analyze {{params.task}}.""#,
        r#""prompt": "Analyze {{params.task}}.", "target": {"kind": "member", "node": "peer-a"}"#,
    );
    let definition = Definition::decode_json(member.as_bytes()).unwrap();
    assert_eq!(
        definition.steps()[0].stages()[0].target,
        Target::Member(json!({"node": "peer-a"}).as_object().unwrap().clone())
    );

    let v1 = V1_JSON.replace(
        r#""prompt": "Analyze {{params.task}}.""#,
        r#""prompt": "Analyze {{params.task}}.", "target": {"kind": "local"}"#,
    );
    assert!(matches!(
        Definition::decode_json(v1.as_bytes()),
        Err(DefinitionError::InvalidDefinition(message)) if message.contains("v1 stages cannot have a target")
    ));
}

#[test]
fn policy_and_model_round_trip() {
    let text = v2_steps().replace(
        r#""description": "Analyze and review""#,
        r#""description": "Analyze and review", "policy": "read_only""#,
    );
    let text = text.replace(
        r#""id": "analyze""#,
        r#""id": "analyze", "agent": "writer", "model": {"providerId": "p", "modelId": "m"}"#,
    );
    let definition = Definition::decode_json(text.as_bytes()).unwrap();
    let stage = &definition.steps()[0].stages()[0];
    assert_eq!(
        definition.policy.map(|policy| policy.as_str()),
        Some("read_only")
    );
    assert_eq!(stage.agent.as_deref(), Some("writer"));
    assert_eq!(
        stage.model,
        Some(dim_agent_types::ModelId {
            provider_id: "p".to_string(),
            model_id: "m".to_string(),
        })
    );
}

#[test]
fn render_stops_at_the_first_over_bound_substitution() {
    let prompt = "{{params.task}}".repeat(2_000);
    let text = v2_steps()
        .replace("Analyze {{params.task}}.", &prompt)
        .replace(
            r#""default": "a task""#,
            &format!(r#""default": "{}""#, "x".repeat(32 * 1024)),
        );
    let definition = Definition::decode_json(text.as_bytes()).unwrap();
    let parameters = definition.accept_parameters(None).unwrap();
    let stage = definition.steps()[0].stages()[0].clone();
    assert!(matches!(
        definition.render(&stage, &parameters, &BTreeMap::new()),
        Err(DefinitionError::PromptTooLarge(_))
    ));
}

#[test]
fn declarative_shape_rejections_are_covered() {
    let steps = |count: usize, parallel: bool| {
        let stages: Vec<Value> = (0..count)
            .map(|index| json!({"id": format!("s{index}"), "prompt": "p"}))
            .collect();
        let step = if parallel {
            json!({"parallel": stages})
        } else {
            json!({"stage": stages[0]})
        };
        let steps = if parallel {
            vec![step]
        } else {
            (0..count).map(|_| step.clone()).collect()
        };
        json!({
            "schema": "dim.workflow/v2",
            "name": "shape",
            "description": "shape",
            "execution": {"kind": "steps", "steps": steps}
        })
    };
    assert!(Definition::decode_json(steps(33, false).to_string().as_bytes()).is_err());
    assert!(Definition::decode_json(steps(1, true).to_string().as_bytes()).is_err());
    assert!(Definition::decode_json(steps(9, true).to_string().as_bytes()).is_err());
}

#[test]
fn parameter_admission_rejections_are_covered() {
    let definition = Definition::decode_json(v2_steps().as_bytes()).unwrap();
    let mut unknown = Map::new();
    unknown.insert("other".into(), json!("x"));
    assert!(matches!(
        definition.accept_parameters(Some(&unknown)),
        Err(DefinitionError::InvalidParameters(message)) if message.contains("unknown parameter")
    ));

    let required = json!({
        "schema": "dim.workflow/v2",
        "name": "required",
        "description": "required",
        "parameters": [{"name": "task", "required": true}],
        "execution": {"kind": "script", "language": "javascript", "source": "return input"}
    });
    let definition = Definition::decode_json(required.to_string().as_bytes()).unwrap();
    assert!(matches!(
        definition.accept_parameters(None),
        Err(DefinitionError::InvalidParameters(message)) if message.contains("missing required")
    ));

    let definition = Definition::decode_json(v2_steps().as_bytes()).unwrap();
    let mut supplied = Map::new();
    supplied.insert("task".into(), json!({"nested": true}));
    assert!(matches!(
        definition.accept_parameters(Some(&supplied)),
        Err(DefinitionError::InvalidParameters(message)) if message.contains("non-string parameter")
    ));

    let parameters: Vec<Value> = (0..9)
        .map(|index| json!({"name": format!("p{index}"), "default": "x".repeat(32 * 1024)}))
        .collect();
    let text = json!({
        "schema": "dim.workflow/v2",
        "name": "total",
        "description": "total",
        "parameters": parameters,
        "execution": {"kind": "script", "language": "javascript", "source": "return 1"}
    });
    let definition = Definition::decode_json(text.to_string().as_bytes()).unwrap();
    assert!(matches!(
        definition.accept_parameters(None),
        Err(DefinitionError::InvalidParameters(message)) if message.contains("256 KiB")
    ));
}

#[test]
fn diagnostics_are_bounded() {
    let text = format!(
        r#"{{"schema":"{}","name":"a","description":"d","steps":[]}}"#,
        "x".repeat(800_000)
    );
    let error = Definition::decode_json(text.as_bytes()).unwrap_err();
    assert!(
        error.to_string().len() <= 4 * 1024,
        "{}",
        error.to_string().len()
    );
}

#[test]
fn version_mixing_is_rejected() {
    let v1_execution = r#"{"schema":"dim.workflow/v1","name":"a","description":"d","steps":[],"execution":{"kind":"script","language":"javascript","source":""}}"#;
    assert!(Definition::decode_json(v1_execution.as_bytes()).is_err());
    let v2_steps = r#"{"schema":"dim.workflow/v2","name":"a","description":"d","steps":[],"execution":{"kind":"script","language":"javascript","source":""}}"#;
    assert!(Definition::decode_json(v2_steps.as_bytes()).is_err());
}
