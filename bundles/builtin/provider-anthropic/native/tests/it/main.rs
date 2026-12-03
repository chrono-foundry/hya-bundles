//! Integration tests for `hya-provider-anthropic`, built as one binary.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../provider-openai/native/core/tests/support/fixtures.rs"]
mod fixtures;
#[path = "../../../../provider-openai/native/core/tests/support/registration.rs"]
mod registration;

mod conformance;
mod http;
mod output_limits;
mod tool_result_images;

#[test]
fn registers_kind_anthropic() {
    let protocols = registration::protocols::<hya_provider_anthropic::Bundle>();
    assert_eq!(protocols.len(), 1);
    assert_eq!(protocols[0].kind, "anthropic");
    assert!(registration::oauth::<hya_provider_anthropic::Bundle>().is_empty());
    assert!(protocols[0].prompt_cache);
}
