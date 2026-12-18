#![allow(clippy::unwrap_used)]
use super::*;
use async_trait::async_trait;
use hya_bundle_iteration_driver::{
    DriverRunOutcome, GateOutcome, IterationDriver, IterationExecutor, IterationGate, SafetyCaps,
};
use hya_bus::dispatch::host::turn_runner;
use hya_bus::test_host::TestHost;
use hya_bus::wire::{self as w, host as h};
use hya_bus::{AttachmentData, Packet, SessionId};
use serde_json::json;

use hya_bus::{
    CallError,
    status::{STATUS_CANCELLED, STATUS_UNAVAILABLE},
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_util::sync::CancellationToken;

struct WrapFailureExecutor {
    calls: AtomicUsize,
    cancel_on_wrap: bool,
}

#[async_trait]
impl IterationExecutor for WrapFailureExecutor {
    async fn run_iteration(
        &self,
        _directive: &str,
        _cancel: &CancellationToken,
    ) -> Result<String, CallError> {
        let n = self.calls.fetch_add(1, Ordering::Relaxed);
        if n == 0 {
            Ok("first round".to_string())
        } else if self.cancel_on_wrap {
            Err(STATUS_CANCELLED.into())
        } else {
            Err(STATUS_UNAVAILABLE.into())
        }
    }
}

struct AlwaysContinueGate;

#[async_trait]
impl IterationGate for AlwaysContinueGate {
    async fn judge(
        &self,
        _activity: &str,
        _cancel: &CancellationToken,
    ) -> Result<GateOutcome, CallError> {
        Ok(GateOutcome::Continue {
            directive: "keep going".into(),
        })
    }
}

#[test]
fn goal_contract_validation_accepts_freeform_and_validates_structured_sections() {
    assert!(validate_goal_condition("make the tests pass").is_ok());
    assert!(
        validate_goal_condition("## Objective\nShip it.\n## Boundaries\nrepo only.\n").is_err()
    );
    assert!(
            validate_goal_condition(
                "## Objective\nShip it.\n## Success criteria\nall green.\n## Verification\nrun the suite somehow.\n## Boundaries\nrepo only.\n## Stop conditions\ntwo failures.\n"
            )
            .is_err()
        );
    assert!(
            validate_goal_condition(
                "## Objective\nShip it.\n## Success criteria\nall green.\n## Verification\n`cargo test`\n## Boundaries\nrepo only.\n## Stop conditions\ntwo failures.\n"
            )
            .is_ok()
        );
}

#[tokio::test]
async fn wrap_up_failure_propagates_error_and_preserves_cancellation() {
    let caps = SafetyCaps {
        max_iterations: 1,
        ..SafetyCaps::default()
    };
    let err_res = IterationDriver::new(caps)
        .run(
            &WrapFailureExecutor {
                calls: AtomicUsize::new(0),
                cancel_on_wrap: false,
            },
            &AlwaysContinueGate,
            "work".into(),
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(err_res, Err(ref err) if err.code == STATUS_UNAVAILABLE),
        "{err_res:?}"
    );

    let cancel_res = IterationDriver::new(caps)
        .run(
            &WrapFailureExecutor {
                calls: AtomicUsize::new(0),
                cancel_on_wrap: true,
            },
            &AlwaysContinueGate,
            "work".into(),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(cancel_res.unwrap(), DriverRunOutcome::Cancelled);
}

fn turn(session: SessionId, text: &str) -> Packet<h::TurnOutcome, AttachmentData> {
    Packet::new(h::TurnOutcome {
        session: session.to_string(),
        output_text: text.into(),
        ..Default::default()
    })
}

async fn run_driver(host: &TestHost, session: SessionId, limit: u32) -> Result<String, CallError> {
    use hya_bus::conversion::json as attach_json;
    use hya_bus::dispatch::bundle::driver::Handler;
    let mut request = Packet::new(b::RunRequest {
        session: session.to_string(),
        ..Default::default()
    });
    request.message.args = Some(attach_json(
        &mut request,
        &json!({"prompt":"test", "max_iterations": limit}),
    )?);
    let reply = NativeGoalDriver::default()
        .run(&host.context(), request)
        .await?;
    Ok(reply.message.stdout)
}

#[test]
fn goal_requires_only_the_turn_runner() {
    let desc = Goal::new().describe();
    assert_eq!(desc.requires.len(), 1);
    assert_eq!(desc.requires[0].interface, "hya.native.v3.host.TurnRunner");
    assert!(desc.optional.is_empty());
    assert!(desc.declared_points.is_empty());
}

#[tokio::test]
async fn no_report_cannot_finish_even_when_worker_claims_success() -> Result<(), CallError> {
    let host = TestHost::new(BUNDLE_ID);
    let session = SessionId::new();
    host.script(turn_runner::RUN_TURN, Ok(turn(session, r#"{"met":true}"#)))?;
    host.script(turn_runner::RUN_TURN, Ok(turn(session, "wrap up")))?;
    let outcome = run_driver(&host, session, 1).await?;
    assert!(
        outcome.contains("BudgetLimited { iterations: 1"),
        "{outcome}"
    );
    assert!(outcome.contains("max_iterations"), "{outcome}");
    Ok(())
}

#[tokio::test]
async fn long_running_goal_uses_only_round_output_and_never_reads_history() -> Result<(), CallError>
{
    use hya_bus::dispatch::host::session_store;
    let host = TestHost::new(BUNDLE_ID);
    let session = SessionId::new();
    // A pending poison pill proves that even ignored projection reads would
    // fail this test. Neither progress nor review requires a history page.
    host.script(
        session_store::READ_PROJECTION,
        Err(STATUS_UNAVAILABLE.into()),
    )?;
    for suffix in ["one", "two", "two"] {
        let mut reply = turn(session, "");
        reply.message.output_body = Some(reply.attach(AttachmentData {
            media: 0,
            bytes: format!("{}{suffix}", "work".repeat(64 * 1024)).into_bytes(),
        })?);
        host.script(turn_runner::RUN_TURN, Ok(reply))?;
    }
    let outcome = run_driver(&host, session, 6).await?;
    assert!(outcome.contains("Stalled { iterations: 3 }"), "{outcome}");
    let marker = host
        .context()
        .host()
        .call(
            session_store::READ_PROJECTION,
            Packet::new(h::ReadProjectionRequest {
                session: session.to_string(),
                ..Default::default()
            }),
        )
        .await;
    assert!(matches!(marker, Err(e) if e.code == STATUS_UNAVAILABLE));
    Ok(())
}

#[tokio::test]
async fn cancellation_and_zero_budget_do_not_start_another_turn() -> Result<(), CallError> {
    let host = TestHost::new(BUNDLE_ID);
    let session = SessionId::new();
    let mut cancelled = turn(session, "");
    cancelled.message.finish_reason = w::FinishReason::Cancelled as i32;
    host.script(turn_runner::RUN_TURN, Ok(cancelled))?;
    assert!(
        run_driver(&host, session, 0)
            .await?
            .contains("Capped { iterations: 0")
    );
    assert!(run_driver(&host, session, 4).await?.contains("Cancelled"));
    let executor = WrapFailureExecutor {
        calls: AtomicUsize::new(0),
        cancel_on_wrap: false,
    };
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        IterationDriver::new(SafetyCaps::default())
            .run(&executor, &AlwaysContinueGate, "work".into(), cancel)
            .await?,
        DriverRunOutcome::Cancelled
    );
    assert_eq!(executor.calls.load(Ordering::Relaxed), 0);
    assert!(matches!(
        IterationDriver::new(SafetyCaps { max_wall_clock: std::time::Duration::ZERO, ..SafetyCaps::default() })
            .run(&executor, &AlwaysContinueGate, "work".into(), CancellationToken::new())
            .await?,
        DriverRunOutcome::Capped { iterations: 0, which } if which == "max_wall_clock"
    ));
    assert_eq!(executor.calls.load(Ordering::Relaxed), 0);
    Ok(())
}

#[tokio::test]
async fn goal_service_tracks_start_stop_and_health() -> Result<(), CallError> {
    use hya_bus::dispatch::bundle::service::Handler;
    use hya_bus::wire::bundle as b;
    let host = TestHost::new(BUNDLE_ID);
    let service = GoalDriverService::new();
    let context = host.context();
    assert!(
        !service
            .health(&context, Packet::default())
            .await?
            .message
            .healthy
    );
    service.start(&context, Packet::default()).await?;
    assert!(
        service
            .health(&context, Packet::default())
            .await?
            .message
            .healthy
    );
    service
        .stop(&context, Packet::new(b::StopRequest::default()))
        .await?;
    assert!(
        !service
            .health(&context, Packet::default())
            .await?
            .message
            .healthy
    );
    Ok(())
}

mod review;
