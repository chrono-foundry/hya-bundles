use super::*;
use crate::driver::GoalGate;
use crate::review::{ActiveGoals, GoalComplete, NO_VERDICT_REASON, TOOL, Verdict};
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

#[tokio::test]
async fn a_completion_report_starts_the_reviewer_and_returns_its_verdict() -> Result<(), CallError>
{
    let host = TestHost::new(BUNDLE_ID);
    let goals = Arc::new(ActiveGoals::default());
    let tool = GoalComplete(Arc::clone(&goals));
    let session = SessionId::new();

    // Without a running goal there is nothing to review and no agent starts.
    let idle = report(&host, &tool, session).await.unwrap_err();
    assert_eq!(idle.code, STATUS_FAILED_PRECONDITION);

    let active = goals.begin(session, "answer.txt holds 42")?;
    reviewer_reply(
        &host,
        "The file holds 41.\n{\"met\": false, \"reason\": \"answer.txt holds 41\"}",
    )?;
    let refused = report(&host, &tool, session).await?;
    assert_eq!(refused["metadata"]["met"], false);
    assert_eq!(refused["metadata"]["review_session"], "review-session");
    assert!(
        refused["output"]
            .as_str()
            .unwrap()
            .contains("answer.txt holds 41")
    );
    assert_eq!(
        active.take_verdict(),
        Some(Verdict {
            met: false,
            reason: "answer.txt holds 41".into()
        })
    );
    // A verdict is consumed once.
    assert_eq!(active.take_verdict(), None);

    // Prose and code fences around the verdict are accepted.
    reviewer_reply(
        &host,
        "Checked {the file}.\n```json\n{\"met\": true, \"reason\": \"verified\"}\n```",
    )?;
    assert_eq!(
        report(&host, &tool, session).await?["metadata"]["met"],
        true
    );
    assert!(active.take_verdict().unwrap().met);

    // A reviewer that never states a verdict does not confirm the goal.
    reviewer_reply(&host, "Looks fine to me.")?;
    assert_eq!(
        report(&host, &tool, session).await?["metadata"]["met"],
        false
    );
    assert_eq!(active.take_verdict().unwrap().reason, NO_VERDICT_REASON);

    // A quoted claim followed by a rejection is not a terminal verdict.
    reviewer_reply(
        &host,
        r#"Worker said {"met": true}. I could not verify that."#,
    )?;
    assert_eq!(
        report(&host, &tool, session).await?["metadata"]["met"],
        false
    );
    assert_eq!(active.take_verdict().unwrap().reason, NO_VERDICT_REASON);

    // A reviewer that cannot run fails the call and still refuses the goal,
    // and the worker needs to request a new review.
    host.script(
        turn_runner::SPAWN_SESSION_AND_RUN,
        Err(error(STATUS_UNAVAILABLE, "no reviewer")),
    )?;
    let failed = report(&host, &tool, session).await.unwrap_err();
    assert_eq!(failed.code, STATUS_UNAVAILABLE);
    let refused = active.take_verdict().unwrap();
    assert!(!refused.met && refused.reason.ends_with("no reviewer"));

    drop(active);
    let ended = report(&host, &tool, session).await.unwrap_err();
    assert_eq!(ended.code, STATUS_FAILED_PRECONDITION);
    Ok(())
}

#[tokio::test]
async fn only_a_positive_final_review_ends_a_round() -> Result<(), CallError> {
    let host = TestHost::new(BUNDLE_ID);
    let goals = Arc::new(ActiveGoals::default());
    let session = SessionId::new();
    let gate = GoalGate(goals.begin(session, "ship it")?);
    let tool = GoalComplete(Arc::clone(&goals));
    let cancel = CancellationToken::new();
    let judge = || gate.judge("worker says complete", &cancel);

    for answer in [
        None,
        Some(r#"{"met":false,"reason":"missing file"}"#),
        Some("unsure"),
    ] {
        if let Some(text) = answer {
            reviewer_reply(&host, text)?;
            report(&host, &tool, session).await?;
        }
        let GateOutcome::Continue { directive } = judge().await? else {
            panic!("a report with no confirmation must continue the run");
        };
        assert!(directive.starts_with("ship it") && directive.contains(TOOL));
        assert!(!directive.contains("worker says complete"));
    }

    host.script(
        turn_runner::SPAWN_SESSION_AND_RUN,
        Err(STATUS_UNAVAILABLE.into()),
    )?;
    assert!(report(&host, &tool, session).await.is_err());
    assert!(matches!(judge().await?, GateOutcome::Continue { .. }));
    reviewer_reply(&host, r#"{"met":true,"reason":"tests ran"}"#)?;
    report(&host, &tool, session).await?;
    assert_eq!(
        judge().await?,
        GateOutcome::Stop {
            reason: "tests ran".into()
        }
    );
    assert!(matches!(judge().await?, GateOutcome::Continue { .. }));
    Ok(())
}

#[tokio::test]
async fn reports_are_bounded_and_reviewing_a_truncated_reply_cannot_confirm()
-> Result<(), CallError> {
    let host = TestHost::new(BUNDLE_ID);
    let goals = Arc::new(ActiveGoals::default());
    let tool = GoalComplete(Arc::clone(&goals));
    let session = SessionId::new();
    let active = goals.begin(session, "ship it")?;
    assert!(goals.begin(session, "another goal").is_err());
    for summary in ["  ", &"x".repeat(2049)] {
        let err = report_summary(&host, &tool, session, summary)
            .await
            .unwrap_err();
        assert_eq!(err.code, hya_bus::status::STATUS_INVALID_ARGUMENT);
        assert_eq!(active.take_verdict(), None);
    }

    let mut truncated = turn(session, r#"{"met":true}"#);
    truncated.message.finish_reason = w::FinishReason::Length as i32;
    host.script(turn_runner::SPAWN_SESSION_AND_RUN, Ok(truncated))?;
    report(&host, &tool, session).await?;
    assert!(!active.take_verdict().unwrap().met);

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
    assert!(active.take_verdict().unwrap().met);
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
    for (reply, achieved) in [
        (r#"{"met": true, "reason": "verified"}"#, true),
        (r#"{"met": false, "reason": "missing file"}"#, false),
    ] {
        let gate = GoalGate(goals.begin(session, "ship it")?);
        let worker = WrapUpReporter {
            host: &host,
            tool: &tool,
            session,
            reply,
            calls: AtomicUsize::new(0),
        };
        let outcome = IterationDriver::new(caps)
            .with_stall_guard()
            .run(&worker, &gate, "ship it".into(), CancellationToken::new())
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
        assert_eq!(gate.settle(outcome), expected);
    }
    Ok(())
}
