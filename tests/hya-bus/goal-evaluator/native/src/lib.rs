//! Test-only evaluator. Its fixed condition and known answer let the integration
//! test distinguish a bus verdict from the scripted fallback model.
use hya_bundle_goal_evaluation as contract;
use hya_bus::bus::{self, ExecuteCapabilityRequest, ExecuteCapabilityResponse, Spec, provider};
use hya_bus::status::STATUS_INVALID_ARGUMENT;
use hya_bus::wire::handshake::DescribeResponse;
use hya_bus::{AttachmentData, BundleAuthor, CallContext, CallError, Packet, Router};
use serde::Deserialize;

const HANDLE: u64 = 1;

fn spec() -> Spec {
    Spec {
        namespace: contract::NAMESPACE.into(),
        operation: contract::OPERATION.into(),
        major: contract::MAJOR,
        revision: contract::REVISION,
        schema_sha256: contract::SCHEMA_SHA256.to_vec(),
    }
}

struct Evaluator;

impl BundleAuthor for Evaluator {
    fn new() -> Self {
        Self
    }

    fn describe(&self) -> DescribeResponse {
        let mut desc = DescribeResponse::default();
        bus::offer(&mut desc, HANDLE, "evaluate", false, [spec()]);
        desc
    }

    fn route(router: &mut Router<Self>) {
        hya_bus::register_interface!(router, provider);
    }
}

#[derive(Deserialize)]
struct Input {
    condition: String,
    transcript: String,
}

impl provider::Handler<CallContext<'_>, AttachmentData> for Evaluator {
    async fn execute(
        &self,
        _: &CallContext<'_>,
        packet: Packet<ExecuteCapabilityRequest, AttachmentData>,
    ) -> Result<Packet<ExecuteCapabilityResponse, AttachmentData>, CallError> {
        let msg = packet.message;
        if !msg.payload.trim_ascii_start().starts_with(b"{")
            || !packet.attachments.is_empty()
            || msg.handle != HANDLE
            || msg.exact != Some(spec())
        {
            return Err(STATUS_INVALID_ARGUMENT.into());
        }
        let input: Input =
            serde_json::from_slice(&msg.payload).map_err(|_| STATUS_INVALID_ARGUMENT)?;
        if input.condition != "Return the release marker" {
            return Err(STATUS_INVALID_ARGUMENT.into());
        }
        let met = input.transcript.lines().last() == Some("[Assistant] verified-42");
        let payload = serde_json::to_vec(&serde_json::json!({
            "met": met, "reason": "independent bus verdict"
        }))
        .map_err(|_| STATUS_INVALID_ARGUMENT)?;
        Ok(Packet::new(ExecuteCapabilityResponse {
            exact: msg.exact,
            payload,
        }))
    }
}

hya_bus::export_native_bundle_v3!(Evaluator, id = "test/goal-evaluator", version = "1.0.0");
