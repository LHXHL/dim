#[test]
fn default_tool_description_matches_fixture_and_lists_contract_actions() {
    let expected = include_str!("fixtures/tool.txt").trim_end_matches(['\r', '\n']);
    let texts = dim_event_hub::EventHubTexts::default();
    assert_eq!(texts.tool, expected);
    assert!(!texts.tool.is_empty(), "the tool description is non-empty");
    assert!(
        !texts.tool.contains(['\n', '\r']),
        "the description is one line"
    );
    for token in [
        "sources",
        "subscribe",
        "unsubscribe",
        "list",
        "<dim-event>",
        "queue",
        "steer",
        "append",
    ] {
        assert!(
            texts.tool.contains(token),
            "the tool description names `{token}`"
        );
    }
}
