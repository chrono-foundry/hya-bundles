use super::*;
use crate::driver::GoalGate;
use crate::review::{
    ActiveGoals, GoalComplete, NO_VERDICT_REASON, REPORT_HINT, REVIEW_FAILED_REASON, TOOL,
};
use hya_bundle_native_v3::error;
use hya_bus::conversion::json as attach_json;
use hya_bus::status::STATUS_FAILED_PRECONDITION;
use hya_bus::tools::{Tool, ToolRequest};
use hya_bus::wire::bundle as b;

fn reviewer_reply(host: &TestHost, text: &str) -> Result<(), CallError> {
    host.script(
        turn_runner::SPAWN_SESSION_AND_RUN,
        Ok(Packet::new(h::TurnOutcome {
            session: "review-session".into(),
            output_text: text.into(),
            ..Default::default()
        })),
    )
}

async fn report(
    host: &TestHost,
    tool: &GoalComplete,
    session: SessionId,
) -> Result<serde_json::Value, CallError> {
    report_summary(host, tool, session, "wrote answer.txt").await
}

async fn report_summary(
    host: &TestHost,
    tool: &GoalComplete,
    session: SessionId,
    summary: &str,
) -> Result<serde_json::Value, CallError> {
    let mut packet = Packet::new(w::Empty::default());
    let arguments = attach_json(&mut packet, &json!({"summary": summary}))?;
    let output = tool
        .execute(
            &host.context(),
            1,
            ToolRequest {
                message: b::ToolBatchItem {
                    call: Some(w::ToolInvocation {
                        tool: TOOL.into(),
                        arguments: Some(arguments),
                        ..Default::default()
                    }),
                    context: Some(b::ToolCallContext {
                        session: session.to_string(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                attachments: &packet.attachments,
            },
        )
        .await?;
    Ok(serde_json::from_slice(&output.bytes).unwrap())
}

/// The directive of a round the gate does not end.
async fn continued(gate: &GoalGate<'_>, cancel: &CancellationToken) -> Result<String, CallError> {
    match gate.judge("worker says complete", cancel).await? {
        GateOutcome::Continue { directive } => Ok(directive),
        outcome => panic!("expected the round to continue, got {outcome:?}"),
    }
}

#[tokio::test]
async fn the_gate_reviews_the_latest_report_once() -> Result<(), CallError> {
    let host = TestHost::new(BUNDLE_ID);
    let context = host.context();
    let goals = Arc::new(ActiveGoals::default());
    let tool = GoalComplete(Arc::clone(&goals));
    let session = SessionId::new();
    let cancel = CancellationToken::new();

    // Without a running goal there is nothing to review.
    let idle = report(&host, &tool, session).await.unwrap_err();
    assert_eq!(idle.code, STATUS_FAILED_PRECONDITION);

    let gate = GoalGate {
        goal: goals.begin(session, "answer.txt holds 42")?,
        runtime: &context,
    };
    // No report, no review.
    let directive = continued(&gate, &cancel).await?;
    assert!(directive.starts_with("answer.txt holds 42") && directive.contains(REPORT_HINT));

    // The report itself starts no reviewer: none is scripted yet.
    let reported = report(&host, &tool, session).await?;
    assert!(
        reported["output"]
            .as_str()
            .unwrap()
            .contains("After this turn ends")
    );
    reviewer_reply(
        &host,
        "The file holds 41.\n{\"met\": false, \"reason\": \"answer.txt holds 41\"}",
    )?;
    let refused = continued(&gate, &cancel).await?;
    assert!(refused.contains("answer.txt holds 41") && refused.contains(TOOL));
    assert!(!refused.contains("worker says complete"));
    // A report is reviewed once.
    assert!(continued(&gate, &cancel).await?.contains(REPORT_HINT));

    // A reviewer that never states a verdict, or quotes a claim before
    // rejecting it, does not confirm the goal.
    for reply in [
        "Looks fine to me.",
        r#"Worker said {"met": true}. I could not verify that."#,
    ] {
        report(&host, &tool, session).await?;
        reviewer_reply(&host, reply)?;
        assert!(continued(&gate, &cancel).await?.contains(NO_VERDICT_REASON));
    }

    // A reviewer that cannot run refuses the goal; the worker reports again.
    report(&host, &tool, session).await?;
    host.script(
        turn_runner::SPAWN_SESSION_AND_RUN,
        Err(error(STATUS_UNAVAILABLE, "no reviewer")),
    )?;
    let failed = continued(&gate, &cancel).await?;
    assert!(failed.contains(REVIEW_FAILED_REASON) && failed.contains("no reviewer"));

    // Prose and code fences around the verdict are accepted.
    report(&host, &tool, session).await?;
    reviewer_reply(
        &host,
        "Checked {the file}.\n```json\n{\"met\": true, \"reason\": \"verified\"}\n```",
    )?;
    assert_eq!(
        gate.judge("", &cancel).await?,
        GateOutcome::Stop {
            reason: "verified".into()
        }
    );

    drop(gate);
    let ended = report(&host, &tool, session).await.unwrap_err();
    assert_eq!(ended.code, STATUS_FAILED_PRECONDITION);
    Ok(())
}

/// Reports completion, then deletes the reported file in the same turn.
struct ReportThenUndo<'a> {
    host: &'a TestHost,
    tool: &'a GoalComplete,
    session: SessionId,
    answer: std::path::PathBuf,
    calls: AtomicUsize,
}

#[async_trait]
impl IterationExecutor for ReportThenUndo<'_> {
    async fn run_iteration(
        &self,
        _directive: &str,
        _cancel: &CancellationToken,
    ) -> Result<String, CallError> {
        if self.calls.fetch_add(1, Ordering::Relaxed) > 0 {
            return Ok("wrapped up".into());
        }
        std::fs::write(&self.answer, "42").unwrap();
        // No reviewer is scripted while the turn runs, so a review started by
        // the report itself would fail the call.
        report(self.host, self.tool, self.session).await?;
        std::fs::remove_file(&self.answer).unwrap();
        // A reviewer started now sees the workspace as the turn left it.
        let met = self.answer.exists();
        reviewer_reply(
            self.host,
            &json!({"met": met, "reason": format!("answer.txt exists: {met}")}).to_string(),
        )?;
        Ok("cleaned up".into())
    }
}

#[tokio::test]
async fn work_after_a_report_is_part_of_the_review() -> Result<(), CallError> {
    let host = TestHost::new(BUNDLE_ID);
    let context = host.context();
    let goals = Arc::new(ActiveGoals::default());
    let tool = GoalComplete(Arc::clone(&goals));
    let session = SessionId::new();
    let scratch = std::env::temp_dir().join(format!("hya-goal-{session}"));
    std::fs::create_dir_all(&scratch).unwrap();
    let gate = GoalGate {
        goal: goals.begin(session, "answer.txt holds 42")?,
        runtime: &context,
    };
    let worker = ReportThenUndo {
        host: &host,
        tool: &tool,
        session,
        answer: scratch.join("answer.txt"),
        calls: AtomicUsize::new(0),
    };
    let cancel = CancellationToken::new();
    let caps = SafetyCaps {
        max_iterations: 1,
        ..SafetyCaps::default()
    };
    let outcome = IterationDriver::new(caps)
        .with_stall_guard()
        .run(&worker, &gate, "answer.txt holds 42".into(), cancel.clone())
        .await?;
    std::fs::remove_dir_all(&scratch).unwrap();
    assert_eq!(
        gate.settle(outcome, &cancel).await,
        DriverRunOutcome::BudgetLimited {
            iterations: 1,
            which: "max_iterations".into(),
        }
    );
    Ok(())
}

#[tokio::test]
async fn reports_are_bounded_and_reviewing_a_truncated_reply_cannot_confirm()
-> Result<(), CallError> {
    let host = TestHost::new(BUNDLE_ID);
    let context = host.context();
    let goals = Arc::new(ActiveGoals::default());
    let tool = GoalComplete(Arc::clone(&goals));
    let session = SessionId::new();
    let cancel = CancellationToken::new();
    let gate = GoalGate {
        goal: goals.begin(session, "ship it")?,
        runtime: &context,
    };
    assert!(goals.begin(session, "another goal").is_err());
    for summary in ["  ", &"x".repeat(2049)] {
        let err = report_summary(&host, &tool, session, summary)
            .await
            .unwrap_err();
        assert_eq!(err.code, hya_bus::status::STATUS_INVALID_ARGUMENT);
        assert!(continued(&gate, &cancel).await?.contains(REPORT_HINT));
    }

    let mut truncated = turn(session, r#"{"met":true}"#);
    truncated.message.finish_reason = w::FinishReason::Length as i32;
    host.script(turn_runner::SPAWN_SESSION_AND_RUN, Ok(truncated))?;
    report(&host, &tool, session).await?;
    assert!(continued(&gate, &cancel).await?.contains(NO_VERDICT_REASON));

    let mut reply = turn(session, "");
    reply.message.output_body = Some(
        reply.attach(AttachmentData {
            media: 0,
            bytes: format!(
                "{}\n{}",
                "evidence".repeat(1024),
                r#"{"met":true,"reason":"verified"}"#
            )
            .into_bytes(),
        })?,
    );
    host.script(turn_runner::SPAWN_SESSION_AND_RUN, Ok(reply))?;
    report(&host, &tool, session).await?;
    assert!(matches!(
        gate.judge("", &cancel).await?,
        GateOutcome::Stop { .. }
    ));
    Ok(())
}

#[test]
fn the_bundle_ships_the_reviewer_agent_and_tool_it_names() {
    // The names in code must match the packaged agent and tool definitions.
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    let agent = std::fs::read_to_string(format!("{root}/agents/hya-goal-verifier.md")).unwrap();
    assert!(agent.contains(&format!("id: {}", crate::review::REVIEWER_AGENT)));
    let tool = std::fs::read_to_string(format!("{root}/tools/{TOOL}.json")).unwrap();
    let tool: serde_json::Value = serde_json::from_str(&tool).unwrap();
    assert_eq!(tool["name"], TOOL);
    assert_eq!(tool["entrypoint"]["native"], TOOL);
}

/// Works one round, then reports completion during the wrap-up pass.
struct WrapUpReporter<'a> {
    host: &'a TestHost,
    tool: &'a GoalComplete,
    session: SessionId,
    reply: &'a str,
    calls: AtomicUsize,
}

#[async_trait]
impl IterationExecutor for WrapUpReporter<'_> {
    async fn run_iteration(
        &self,
        _directive: &str,
        _cancel: &CancellationToken,
    ) -> Result<String, CallError> {
        if self.calls.fetch_add(1, Ordering::Relaxed) == 0 {
            return Ok("worked".into());
        }
        reviewer_reply(self.host, self.reply)?;
        report(self.host, self.tool, self.session).await?;
        Ok("wrapped up".into())
    }
}

#[tokio::test]
async fn a_review_requested_during_wrap_up_decides_the_outcome() -> Result<(), CallError> {
    let host = TestHost::new(BUNDLE_ID);
    let goals = Arc::new(ActiveGoals::default());
    let tool = GoalComplete(Arc::clone(&goals));
    let session = SessionId::new();
    let caps = SafetyCaps {
        max_iterations: 1,
        ..SafetyCaps::default()
    };
    let context = host.context();
    let cancel = CancellationToken::new();
    for (reply, achieved) in [
        (r#"{"met": true, "reason": "verified"}"#, true),
        (r#"{"met": false, "reason": "missing file"}"#, false),
    ] {
        let gate = GoalGate {
            goal: goals.begin(session, "ship it")?,
            runtime: &context,
        };
        let worker = WrapUpReporter {
            host: &host,
            tool: &tool,
            session,
            reply,
            calls: AtomicUsize::new(0),
        };
        let outcome = IterationDriver::new(caps)
            .with_stall_guard()
            .run(&worker, &gate, "ship it".into(), cancel.clone())
            .await?;
        let budget_limited = DriverRunOutcome::BudgetLimited {
            iterations: 1,
            which: "max_iterations".into(),
        };
        assert_eq!(outcome, budget_limited);
        let expected = if achieved {
            DriverRunOutcome::Achieved {
                iterations: 1,
                reason: "verified".into(),
            }
        } else {
            budget_limited
        };
        assert_eq!(gate.settle(outcome, &cancel).await, expected);
    }
    Ok(())
}
