use dim_agent_types::PermissionPolicy;
use serde_json::Value;
use std::collections::BTreeSet;

fn policy(value: &Value) -> PermissionPolicy {
    serde_json::from_value(value.clone()).unwrap()
}

fn names(list: &[String]) -> BTreeSet<&str> {
    list.iter().map(String::as_str).collect()
}

#[test]
fn cap_and_within_match_the_shared_fixtures() {
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/permission-policy-cap.json"
    ))
    .unwrap();
    for case in fixtures["cap"].as_array().unwrap() {
        let name = &case["name"];
        let requested = policy(&case["requested"]);
        let capped = requested.cap(&policy(&case["bound"]));
        let expected = policy(&case["capped"]);
        assert_eq!(capped.preset, expected.preset, "{name}");
        assert_eq!(
            names(&capped.allowed_tools),
            names(&expected.allowed_tools),
            "{name}"
        );
        assert_eq!(
            names(&capped.disallowed_tools),
            names(&expected.disallowed_tools),
            "{name}"
        );
        assert_eq!(
            Value::Bool(requested.within(&policy(&case["bound"]))),
            case["within"],
            "{name}"
        );
    }
    for case in fixtures["reuse"].as_array().unwrap() {
        let name = &case["name"];
        let actual = policy(&case["x"]);
        for (bound, expected) in [
            ("savedEffective", "withinSaved"),
            ("liveBound", "withinLive"),
        ] {
            assert_eq!(
                Value::Bool(actual.within(&policy(&case[bound]))),
                case[expected],
                "{name} {bound}"
            );
        }
    }
}

#[test]
fn persisted_tool_lists_read_the_retired_entry_spelling_as_run_js() {
    let policy = policy(&serde_json::json!({
        "preset": "workspace-write",
        "allowedTools": ["codemode", "read"],
        "disallowedTools": ["codemode"],
    }));
    assert_eq!(
        names(&policy.allowed_tools),
        BTreeSet::from(["read", "run_js"])
    );
    assert_eq!(names(&policy.disallowed_tools), BTreeSet::from(["run_js"]));
    assert_eq!(
        serde_json::to_value(&policy).unwrap()["allowedTools"],
        serde_json::json!(["run_js", "read"])
    );
}
