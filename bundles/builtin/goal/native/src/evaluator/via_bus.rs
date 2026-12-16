//! Single-target routing for the session's independent evaluator.
use hya_bundle_goal_evaluation as contract;
use hya_bundle_native_v3::error;
use hya_bundle_sdk::status::{
    STATUS_DATA_LOSS, STATUS_FAILED_PRECONDITION, STATUS_INTERNAL, STATUS_NOT_FOUND,
    STATUS_RESOURCE_EXHAUSTED,
};
use hya_bundle_sdk::{CallContext, CallError, bus};

use super::{EvaluateHookInput, EvaluateHookReply, Verdict};

fn spec() -> bus::Spec {
    bus::Spec {
        namespace: contract::NAMESPACE.into(),
        operation: contract::OPERATION.into(),
        major: contract::MAJOR,
        revision: contract::REVISION,
        schema_sha256: contract::SCHEMA_SHA256.to_vec(),
    }
}

/// Only an ungranted interface or an empty discovery permits legacy routing.
pub(super) async fn evaluate(
    runtime: &CallContext<'_>,
    input: &EvaluateHookInput<'_>,
) -> Result<Option<Verdict>, CallError> {
    if !bus::available(runtime) {
        return Ok(None);
    }
    let found = match bus::discover(runtime, &[spec()], None).await {
        Err(err) if err.code == STATUS_NOT_FOUND => return Ok(None),
        result => result?,
    };
    let target = found.selected().ok_or_else(|| {
        error(
            STATUS_FAILED_PRECONDITION,
            "multiple hya-bus goal evaluators match, authorize exactly one",
        )
    })?;

    // Skip allocating an oversized copy. The SDK checks the final encoded size.
    if input.condition.len().saturating_add(input.transcript.len()) > bus::MAX_PAYLOAD {
        return Err(STATUS_RESOURCE_EXHAUSTED.into());
    }
    let payload = serde_json::to_vec(input).map_err(|_| STATUS_INTERNAL)?;
    let reply = bus::invoke(runtime, &target.spec, Some(&target.provider), payload).await?;
    // Serde also accepts a positional array for a struct. The published
    // verdict contract requires an object with a named boolean `met`.
    let malformed = || error(STATUS_DATA_LOSS, "invalid hya-bus goal verdict");
    if !reply.payload.trim_ascii_start().starts_with(b"{") {
        return Err(malformed());
    }
    let EvaluateHookReply { met, reason } =
        serde_json::from_slice(&reply.payload).map_err(|_| malformed())?;
    Ok(Some(Verdict { met, reason }))
}
