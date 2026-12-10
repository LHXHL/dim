#[test]
fn entry_matches_fixture_and_protocol_markers() {
    let expected = include_str!("fixtures/entry.txt").trim_end_matches(['\r', '\n']);
    let texts = dim_event_hub::EventHubTexts::default();
    assert_eq!(dim_event_hub::ENTRY, expected);
    assert_eq!(texts.entry, expected);
    assert!(
        !dim_event_hub::ENTRY.contains(['\n', '\r']),
        "the guide entry is one line"
    );
    for token in [
        "<dim-event ",
        "source=",
        "type=",
        "id=",
        "file",
        "bytes",
        "truncated=\"true\"",
        "<dim-event-guide ",
    ] {
        assert!(
            dim_event_hub::ENTRY.contains(token),
            "the guide entry names `{token}`"
        );
    }
}
