//! `hya/provider-openai`: the OpenAI Responses (`kind: openai-response`) and
//! ChatGPT Codex subscription (`kind: openai-codex`) provider kinds, with the
//! Codex OAuth login (`--type openai-codex`).

use std::sync::Arc;

use hya_provider_openai_core::codec::{
    Protocol,
    abi::{ProviderBundle, Providers},
};

mod oauth;
mod protocol;

pub use hya_provider_openai_core::OpenAiResponsesProtocol;
pub use oauth::CodexAuthFlow;
pub use protocol::OpenAiCodexProtocol;

/// The provider kinds exported by this bundle.
pub struct BundleProviders;
/// ABI v3 implementation for the exported provider kinds.
pub type Bundle = ProviderBundle<BundleProviders>;

impl Providers for BundleProviders {
    type Auth = CodexAuthFlow;

    fn protocols(_: &str) -> Vec<Arc<dyn Protocol>> {
        vec![
            Arc::new(OpenAiResponsesProtocol),
            Arc::new(OpenAiCodexProtocol),
        ]
    }
}

hya_bundle_sdk::export_native_bundle_v3!(Bundle, id = "hya/provider-openai", version = "0.2.0");

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "../core/tests/support/parity.rs"]
mod parity;

#[cfg(test)]
#[tokio::test]
async fn golden_openai_response_abi_v2_parity() {
    parity::assert_parity::<Bundle>(
        "openai-response",
        1,
        include_str!("../core/tests/golden/openai-response.json"),
    )
    .await;
}

#[cfg(test)]
#[tokio::test]
async fn golden_openai_codex_abi_v2_parity() {
    parity::assert_parity::<Bundle>(
        "openai-codex",
        2,
        include_str!("../core/tests/golden/openai-codex.json"),
    )
    .await;
}
