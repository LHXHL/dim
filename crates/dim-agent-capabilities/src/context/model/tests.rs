use super::*;
use crate::context::policy::{ContextPolicy, input_budget};

fn chat_request() -> ModelRequest {
    let mut request = ModelRequest::new("local", "test", vec![]);
    request.metadata.get_or_insert_default().extensions.insert(
        "providerProtocol".into(),
        serde_json::json!(ModelProtocol::OpenaiCompatible),
    );
    request
}

#[tokio::test]
async fn adopted_windows_keep_the_largest_sendable_output_at_each_boundary() {
    for (window, declared, full, threshold, unchanged, last) in [
        (8_000, 8_000, 4_000, 3200., 4000, 4000),
        (16_000, 4_000, 4_000, 9600., 12000, 12000),
        (32_000, 8_000, 8_000, 19200., 24000, 24000),
        (32_768, 32_768, 16_384, 13414.4, 16000, 16384),
        (64_000, 32_000, 32_000, 38400., 30976, 46976),
        (128_000, 128_000, 64_000, 96000., 62976, 110976),
        (200_000, 64_000, 64_000, 165600., 134976, 182976),
        (272_000, 128_000, 128_000, 230400., 142976, 254976),
        (500_000, 128_000, 128_000, 435600., 370976, 482976),
        (1_000_000, 128_000, 128_000, 885600., 870976, 982976),
        (272_000, 16_001, 16_001, 230400., 255998, 255999),
    ] {
        let snapshot = ModelCapabilitySnapshot {
            target: ModelId {
                provider_id: "local".into(),
                model_id: "test".into(),
            },
            capabilities: ModelCapabilities::with_limits(window, declared),
            reasoning: None,
            service_tier: None,
        };
        let mut request = chat_request();
        request.config = adopted_config(Some(&snapshot), None);
        request.capability_snapshot = Some(snapshot);
        let model = ProductContextModel
            .resolve(Arc::new(request), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(model.output_tokens(), full as f64);
        assert_eq!(model.threshold_tokens(), threshold);
        assert_eq!(input_budget(model.as_ref()), last as f64);
        let unchanged = unchanged as f64;
        let last = last as f64;
        for input in [
            threshold - 1.,
            threshold,
            threshold + 1.,
            unchanged - 1.,
            unchanged,
            unchanged + 0.25,
            unchanged + 1.,
            last - 1.,
            last,
            last + 0.25,
            last + 1.,
        ] {
            let limit = ContextPolicy::check_output(input, model.as_ref(), None);
            if input > last {
                assert!(limit.is_err());
            } else {
                let sent = limit.unwrap();
                assert_eq!(sent, full as f64 - (input.ceil() - unchanged).max(0.));
                assert!(ContextPolicy::check_output(input, model.as_ref(), Some(sent)).is_ok());
                assert!(
                    ContextPolicy::check_output(input, model.as_ref(), Some(sent + 1.)).is_err()
                );
            }
        }
    }
}

#[test]
fn the_small_window_and_reserve_transitions_never_advance_the_threshold() {
    for window in [
        8000, 16000, 32000, 64000, 95999, 96000, 96001, 128000, 175999, 176000, 176001, 200000,
    ] {
        for declared in [4000, 8000, 16000, 32000, 64000, 128000, window, window + 1] {
            let full = declared.min(window / 2);
            let reserve = full.min(16000);
            let budget = window - reserve;
            let expected = match budget {
                ..=80000 => 8 * budget,
                80001..=160000 => 10 * (budget - 16000),
                _ => 9 * budget,
            } as f64
                / 10.;
            let model = window_facts(window, full as f64, &chat_request());
            let margin = (full - reserve).min(1024);
            let start = (window - full - margin) as f64;
            let last = (window - reserve - margin) as f64;
            assert!((model.threshold_tokens() - expected).abs() < 1e-8);
            for input in [
                expected - 1.,
                expected,
                expected + 1.,
                start - 1.,
                start,
                start + 1.,
                last - 1.,
                last,
                last + 0.25,
                last + 1.,
            ] {
                let reference =
                    (input <= last).then(|| full as f64 - (input.ceil() - start).max(0.));
                assert_eq!(
                    model.output_limit(input),
                    reference,
                    "{window} {declared} {input}"
                );
            }
        }
    }
}

#[test]
fn a_narrow_automatic_window_leaves_physical_space_for_output() {
    let mut request = chat_request();
    for (window, threshold) in [(64000, 38400.), (32000, 12800.)] {
        request.metadata.get_or_insert_default().startup = Some(ModelStartup {
            auto_compact_window: Some(window),
            ..Default::default()
        });
        let model = window_facts(272000, 128000., &request);
        assert_eq!(model.threshold_tokens(), threshold);
        assert_eq!(model.output_limit(254976.), Some(16000.));
        assert_eq!(model.output_limit(254976.25), None);
    }
}
