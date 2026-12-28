use super::*;
use dim_agent_types::Usage;

async fn streamed_usage(connection: ModelConnection, payload: impl Into<Bytes>) -> Option<Usage> {
    let (fetch, send) = scripted();
    let body = ScriptedBody::default();
    body.push(payload);
    body.close();
    send.send(ScriptedReply {
        status: http::StatusCode::OK,
        headers: headers("text/event-stream"),
        body,
    })
    .unwrap();
    let driver = driver(fetch);
    let stream = driver
        .invoke(Arc::new(request()), connection, CancellationToken::new())
        .await
        .unwrap();
    let mut result = None;
    for chunk in chunks(stream).await {
        if let ModelChunk::Usage(usage) = chunk.unwrap() {
            assert!(result.replace(usage).is_none(), "duplicate usage");
        }
    }
    result
}

fn chat(usage: Value) -> String {
    sse(&[
        json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"hi"}}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        json!({"choices":[],"usage":usage}),
    ]) + "data: [DONE]\n\n"
}

fn responses(usage: Value) -> String {
    let item = json!({
        "type":"message", "id":"msg_1", "status":"completed", "role":"assistant",
        "content":[{"type":"output_text","text":"hi","annotations":[]}]
    });
    sse(&[
        json!({"type":"response.created","sequence_number":0,"response":{
            "id":"resp_1","object":"response","created_at":1,"model":"test-model",
            "status":"in_progress","output":[]
        }}),
        json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,
            "item":{"type":"message","id":"msg_1","status":"in_progress",
                "role":"assistant","content":[]}}),
        json!({"type":"response.output_text.delta","sequence_number":2,"item_id":"msg_1",
            "output_index":0,"content_index":0,"delta":"hi"}),
        json!({"type":"response.output_item.done","sequence_number":3,"output_index":0,
            "item":item}),
        json!({"type":"response.completed","sequence_number":4,"response":{
            "id":"resp_1","object":"response","created_at":1,"model":"test-model",
            "status":"completed","output":[item],"usage":usage
        }}),
    ])
}

#[tokio::test]
async fn chat_adds_reasoning_only_when_the_reported_total_counts_it_separately() {
    let ModelConnection::Http(mut preset) = connection(ModelProtocol::OpenaiCompatible) else {
        unreachable!()
    };
    preset.preset = Some("xai".into());
    for route in [
        connection(ModelProtocol::Xai),
        ModelConnection::Http(preset),
        connection(ModelProtocol::OpenaiCompatible),
        connection(ModelProtocol::OpenaiChat),
    ] {
        for (total, output) in [
            (Some(135), 103.0),
            (Some(41), 9.0),
            (Some(150), 9.0),
            (None, 9.0),
        ] {
            let mut raw = json!({
                "prompt_tokens":32, "completion_tokens":9,
                "prompt_tokens_details":{"cached_tokens":6},
                "completion_tokens_details":{"reasoning_tokens":94}
            });
            if let Some(total) = total {
                raw["total_tokens"] = json!(total);
            }
            let usage = streamed_usage(route.clone(), chat(raw)).await.unwrap();
            assert_eq!(usage.prompt_tokens, 32.0);
            assert_eq!(usage.completion_tokens, output);
            assert_eq!(usage.total_tokens, 32.0 + output);
            assert_eq!(usage.cache_read_tokens, Some(6.0));
            assert_eq!(usage.reasoning_tokens, Some(94.0));
        }
    }
}

#[tokio::test]
async fn xai_responses_counts_reasoning_once() {
    for (input, output, cached, reasoning, total) in
        [(131, 624, 128, 246, 755), (32, 119, 8, 110, 261)]
    {
        let payload = responses(json!({
            "input_tokens":input, "input_tokens_details":{"cached_tokens":cached},
            "output_tokens":output, "output_tokens_details":{"reasoning_tokens":reasoning},
            "total_tokens":total,
        }));
        let usage = streamed_usage(connection(ModelProtocol::XaiResponses), payload)
            .await
            .unwrap();
        assert_eq!(usage.prompt_tokens, f64::from(input));
        assert_eq!(usage.completion_tokens, f64::from(total - input));
        assert_eq!(usage.total_tokens, f64::from(total));
        assert_eq!(usage.cache_read_tokens, Some(f64::from(cached)));
        assert_eq!(usage.reasoning_tokens, Some(f64::from(reasoning)));
    }
}
