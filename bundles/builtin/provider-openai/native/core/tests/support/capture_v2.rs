// Append this as a module in each provider library of an archive of 2274c51.
// Keep the v2 SDK and production sources unchanged. Copy scenario.rs beside
// this module as scenario_v2.rs, replacing the SDK domain import with hya_proto.
// reference_cases() supplies (kind, &Protocol) for each library. For Grok use
// GrokBuildProtocol::new("1.2.3"). Set PROVIDER_GOLDEN_OUTPUT before running the
// capture test. Grok's v2 test target needs base64 as a dev-dependency.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod capture_reference {
    use super::*;
    use hya_provider::{
        CompletionRequest, Protocol, ReasoningEffort, RequestPurpose, RouteCredential,
    };
    use serde_json::json;

    mod scenario {
        include!("scenario_v2.rs");
    }

    #[test]
    fn capture() {
        let cases: &[(&str, &dyn Protocol)] = &super::reference_cases();
        for &(kind, codec) in cases {
            let credential = RouteCredential::new("fixture-key", Some("fixture-account".into()));
            let mut steps = Vec::new();
            for (unchanged, messages) in scenario::transcript(kind) {
                let request = CompletionRequest {
                    model: hya_proto::ModelRef::new(scenario::model(kind)),
                    system: Some("instructions".into()),
                    messages,
                    tools: scenario::tools(),
                    temperature: Some(0.2),
                    max_output_tokens: Some(2048),
                    reasoning: Some(ReasoningEffort::High),
                    headers: Default::default(),
                };
                let mut body = codec.encode_for_model(&request, Some(8192), true).unwrap();
                let mut headers: std::collections::BTreeMap<String, String> = codec
                    .auth_headers(
                        Some(&credential),
                        RequestPurpose::Completion,
                        Some(scenario::model(kind)),
                    )
                    .into_iter()
                    .map(|header| (header.name, header.value))
                    .collect();
                codec.post_encode(&mut body, &mut headers, true);
                steps.push(json!({"unchanged":unchanged, "body":serde_json::to_string(&body).unwrap(), "headers":headers}));
            }
            let mut decoder = codec.decoder(
                scenario::session(),
                scenario::message_id(),
                Some(ReasoningEffort::High),
            );
            let mut ids = Default::default();
            let mut reads = Vec::new();
            for batch in scenario::sse(kind).chunks(3) {
                let events: Vec<_> = batch
                    .iter()
                    .flat_map(|line| decoder.push(line).unwrap())
                    .collect();
                reads.push(
                    events
                        .iter()
                        .map(|event| scenario::stable_event(event, &mut ids))
                        .collect::<Vec<_>>(),
                );
            }
            let eof = decoder
                .finish()
                .unwrap()
                .iter()
                .map(|event| scenario::stable_event(event, &mut ids))
                .collect::<Vec<_>>();
            let gateway: std::collections::BTreeMap<_, _> = codec
                .gateway_auth_headers(
                    Some(&credential),
                    RequestPurpose::Completion,
                    Some(scenario::model(kind)),
                )
                .into_iter()
                .map(|header| (header.name, header.value))
                .collect();
            let compact = codec.compaction().map(|wire| {
                let messages = scenario::transcript(kind).remove(0).1;
                let body = wire
                    .encode(&messages, Some("instructions"), scenario::model(kind), true)
                    .unwrap();
                let model = scenario::model(kind);
                let headers: std::collections::BTreeMap<_, _> = codec
                    .auth_headers(Some(&credential), RequestPurpose::Completion, Some(model))
                    .into_iter()
                    .map(|header| (header.name, header.value))
                    .collect();
                let response =
                    json!({"output":[{"type":"compaction","encrypted_content":"compact-proof"}]});
                let marker = wire.parse(&response).unwrap();
                json!({
                    "url":wire.endpoint("https://example.test/v1"),
                    "body":serde_json::to_string(&body).unwrap(),
                    "headers":headers,
                    "response":response,
                    "marker":serde_json::to_string(&marker).unwrap(),
                })
            });
            let value = json!({"commit":"2274c51", "steps":steps, "reads":reads, "eof":eof,
                "gateway":gateway, "compact":compact});
            let output = std::env::var("PROVIDER_GOLDEN_OUTPUT").unwrap();
            std::fs::write(
                std::path::Path::new(&output).join(format!("{kind}.json")),
                serde_json::to_string_pretty(&value).unwrap() + "\n",
            )
            .unwrap();
        }
    }
}
