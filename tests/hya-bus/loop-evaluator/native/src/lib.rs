//! Test-only provider. A first incomplete verdict produces a directive that
//! must be visible in the second worker's transcript before a clean stop.
use hya_bundle_loop_contract::{self as contract, Contract, PLANNER, SHOULD_STOP, VERIFIER};
use hya_bus::bus::{self, ExecuteCapabilityRequest, ExecuteCapabilityResponse, Spec, provider};
use hya_bus::status::{STATUS_INVALID_ARGUMENT, STATUS_RESOURCE_EXHAUSTED};
use hya_bus::wire::handshake::DescribeResponse;
use hya_bus::{AttachmentData, BundleAuthor, CallContext, CallError, Packet, Router};

const ROUTES: [(u64, Contract); 3] = [(1, VERIFIER), (2, PLANNER), (3, SHOULD_STOP)];
const TARGET: &str = "finish the loop";
const LONG_TARGET: &str = "verify the complete loop evidence";
static EVIDENCE: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!(":begin-{}-end", "0123456789abcdef".repeat(1600)));
const SUMMARY: &str = "draft received";
const DIRECTIVE: &str = "check the draft";

fn spec(route: Contract) -> Spec {
    Spec {
        namespace: contract::NAMESPACE.into(),
        operation: route.operation.into(),
        major: contract::MAJOR,
        revision: contract::REVISION,
        schema_sha256: route.schema_sha256.to_vec(),
    }
}

struct Evaluator;

impl BundleAuthor for Evaluator {
    fn new() -> Self {
        Self
    }

    fn describe(&self) -> DescribeResponse {
        let mut desc = DescribeResponse::default();
        for (handle, route) in ROUTES {
            bus::offer(&mut desc, handle, route.operation, false, [spec(route)]);
        }
        desc
    }

    fn route(router: &mut Router<Self>) {
        hya_bus::register_interface!(router, provider);
    }
}

fn evidence(target: &str) -> Result<&'static str, contract::Error> {
    match target {
        TARGET => Ok(""),
        LONG_TARGET => Ok(EVIDENCE.as_str()),
        _ => Err(contract::Error::Invalid),
    }
}

fn draft(suffix: &str) -> contract::Verdict {
    contract::Verdict {
        score: 45,
        satisfied: false,
        evidence_quality: "claim_only".into(),
        critical_gaps: vec!["verification".into()],
        iteration_summary: SUMMARY.into(),
        reason: format!("draft only{suffix}"),
    }
}

fn evaluate(route: Contract, bytes: &[u8]) -> Result<Vec<u8>, contract::Error> {
    if route == PLANNER {
        let plan = contract::Plan::decode(bytes)?;
        if plan.last != draft(evidence(&plan.target)?)
            || plan.history != [SUMMARY]
            || !plan.planner_notes.is_empty()
        {
            return Err(contract::Error::Invalid);
        }
        return contract::Directive {
            directive: DIRECTIVE.into(),
            continuity_brief: "use the checklist".into(),
            planner_notes: "waiting".into(),
            strategy_change: false,
            change_note: String::new(),
        }
        .encode();
    }
    let input = contract::Input::decode(bytes)?;
    let suffix = evidence(&input.target)?;
    let last = input
        .transcript
        .lines()
        .last()
        .and_then(|line| line.strip_suffix(suffix));
    if route == SHOULD_STOP {
        let stop = last == Some("[Assistant] checked")
            && input.transcript.contains(DIRECTIVE)
            && input.transcript.contains("use the checklist");
        return contract::Stop {
            stop,
            reason: "verified plan".into(),
        }
        .encode();
    }
    if last != Some("[Assistant] draft") {
        return Err(contract::Error::Invalid);
    }
    draft(suffix).encode()
}

fn respond(
    packet: Packet<ExecuteCapabilityRequest, AttachmentData>,
) -> Result<Packet<ExecuteCapabilityResponse, AttachmentData>, CallError> {
    let msg = packet.message;
    let (_, route) = ROUTES
        .into_iter()
        .find(|(handle, _)| *handle == msg.handle)
        .ok_or(STATUS_INVALID_ARGUMENT)?;
    if !packet.attachments.is_empty() || msg.exact != Some(spec(route)) {
        return Err(STATUS_INVALID_ARGUMENT.into());
    }
    let payload = evaluate(route, &msg.payload).map_err(|err| match err {
        contract::Error::TooLarge => STATUS_RESOURCE_EXHAUSTED,
        contract::Error::Invalid => STATUS_INVALID_ARGUMENT,
    })?;
    Ok(Packet::new(ExecuteCapabilityResponse {
        exact: msg.exact,
        payload,
        prepared_event_offers: Vec::new(),
    }))
}

impl provider::Handler<CallContext<'_>, AttachmentData> for Evaluator {
    async fn execute(
        &self,
        _: &CallContext<'_>,
        packet: Packet<ExecuteCapabilityRequest, AttachmentData>,
    ) -> Result<Packet<ExecuteCapabilityResponse, AttachmentData>, CallError> {
        respond(packet)
    }
}

hya_bus::export_native_bundle_v3!(Evaluator, id = "test/loop-evaluator", version = "1.0.0");

#[cfg(test)]
mod tests {
    use super::*;

    fn request(payload: Vec<u8>) -> Packet<ExecuteCapabilityRequest, AttachmentData> {
        Packet::new(ExecuteCapabilityRequest {
            handle: 1,
            exact: Some(spec(VERIFIER)),
            payload,
            ..Default::default()
        })
    }

    fn rejected(packet: Packet<ExecuteCapabilityRequest, AttachmentData>) {
        assert!(matches!(respond(packet), Err(err) if err.code == STATUS_INVALID_ARGUMENT));
    }

    #[test]
    fn verifier_checks_the_complete_message_before_judging() -> Result<(), contract::Error> {
        for target in [TARGET, LONG_TARGET] {
            let suffix = evidence(target)?;
            let text = format!("[Assistant] draft{suffix}");
            let input = contract::Input::encode_parts(target, &text)?;
            let response = respond(request(input.clone())).expect("valid verifier request");
            assert!(response.attachments.is_empty());
            assert_eq!(response.message.exact, Some(spec(VERIFIER)));
            assert_eq!(
                contract::Verdict::decode(&response.message.payload)?,
                draft(suffix)
            );

            let mut truncated = input.clone();
            truncated.pop();
            rejected(request(truncated));
            let mut changed = input;
            let index = changed.len() / 2;
            changed[index] ^= 1;
            rejected(request(changed));
        }
        Ok(())
    }

    #[test]
    fn rejects_wrong_identity_handles_and_unexpected_attachments() -> Result<(), CallError> {
        let payload = contract::Input::encode_parts(TARGET, "[Assistant] draft")
            .map_err(|_| STATUS_INVALID_ARGUMENT)?;
        let mut packet = request(payload.clone());
        packet.message.handle = 2;
        rejected(packet);
        let mut packet = request(payload.clone());
        packet.message.exact = None;
        rejected(packet);
        for exact in [
            spec(PLANNER),
            Spec {
                revision: 2,
                ..spec(VERIFIER)
            },
            Spec {
                schema_sha256: vec![0; 32],
                ..spec(VERIFIER)
            },
        ] {
            let mut packet = request(payload.clone());
            packet.message.exact = Some(exact);
            rejected(packet);
        }
        let mut packet = request(payload);
        packet.attach(AttachmentData {
            media: 0,
            bytes: Vec::new(),
        })?;
        rejected(packet);
        Ok(())
    }
}
