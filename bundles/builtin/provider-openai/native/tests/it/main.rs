//! Integration tests for `hya-provider-openai`, built as one binary.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../core/tests/support/fixtures.rs"]
mod fixtures;
#[path = "../../core/tests/support/registration.rs"]
mod registration;

mod conformance;
mod http;
mod tool_result_images;

#[test]
fn registers_kind_openai_response_and_openai_codex() {
    let protocols = registration::protocols::<hya_provider_openai::Bundle>();
    assert_eq!(protocols.len(), 2);
    assert_eq!(protocols[1].kind, "openai-codex");
    assert!(
        protocols
            .iter()
            .all(|codec| codec.compact && codec.min_output_tokens == 16)
    );
    let flows = registration::oauth::<hya_provider_openai::Bundle>();
    assert_eq!(flows.len(), 1);
    assert_eq!(flows[0].protocol_handle, 2);
    assert_eq!(flows[0].oauth_type, "openai-codex");
    assert_eq!(flows[0].supports_loopback, true);
    assert_eq!(
        flows[0].default_base_url,
        "https://chatgpt.com/backend-api/codex"
    );
    assert_eq!(protocols[0].kind, "openai-response");
}
