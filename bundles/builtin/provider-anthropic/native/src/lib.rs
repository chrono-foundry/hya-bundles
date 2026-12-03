//! `hya/provider-anthropic`: the Anthropic Messages provider kind
//! (`kind: anthropic`).

use std::sync::Arc;

use hya_provider_openai_core::codec::{
    Protocol,
    abi::{ProviderBundle, Providers},
};

mod decoder;
mod protocol;

pub use decoder::AnthropicDecoder;
pub use protocol::{AnthropicMessagesProtocol, anthropic_budget, anthropic_effort};

/// The provider kinds exported by this bundle.
pub struct BundleProviders;
/// ABI v3 implementation for the exported provider kinds.
pub type Bundle = ProviderBundle<BundleProviders>;

impl Providers for BundleProviders {
    type Auth = hya_provider_openai_core::codec::abi::NoAuth;

    fn protocols(_: &str) -> Vec<Arc<dyn Protocol>> {
        vec![Arc::new(AnthropicMessagesProtocol)]
    }
}

hya_bundle_sdk::export_native_bundle_v3!(Bundle, id = "hya/provider-anthropic", version = "0.2.0");

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "../../../provider-openai/native/core/tests/support/parity.rs"]
mod parity;

#[cfg(test)]
#[tokio::test]
async fn golden_anthropic_abi_v2_parity() {
    parity::assert_parity::<Bundle>(
        "anthropic",
        1,
        include_str!("../../../provider-openai/native/core/tests/golden/anthropic.json"),
    )
    .await;
}
