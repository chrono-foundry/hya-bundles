//! The worker's completion report and the independent review it starts.
//!
//! The worker calls `goal_complete` when it believes the goal is met. The
//! tool starts the bundle's own reviewer agent in a child session and returns
//! that agent's verdict as the tool result. The reviewer inspects the
//! workspace with its own tools, so the worker's report is only a claim.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use hya_bundle_native_v3::session::turn_text;
use hya_bundle_native_v3::{arguments, error};
use hya_bus::dispatch::host::turn_runner;
use hya_bus::status::{STATUS_FAILED_PRECONDITION, STATUS_INVALID_ARGUMENT};
use hya_bus::tools::{Tool, ToolOutput, ToolRequest};
use hya_bus::wire::{self as w, bundle as b, host as h};
use hya_bus::{AttachmentData, CallContext, CallError, Packet, SessionId};
use serde_json::json;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) met: bool,
    pub(crate) reason: String,
}

const MAX_REPORT_CHARS: usize = 2048;

/// Name of the tool the worker calls to report completion.
pub const TOOL: &str = "goal_complete";

/// The bundle's reviewer agent (`agents/hya-goal-verifier.md`).
pub const REVIEWER_AGENT: &str = "hya-goal-verifier";

/// Tell the worker how to request a decision.
pub const REPORT_HINT: &str = "When the goal is fully met, call `goal_complete` with a brief summary of what you did \
     and how to check it. An independent reviewer then decides whether the goal is met. Saying \
     that you are done does not end the goal.";

/// Prefix of the reason recorded when the reviewer could not run.
pub const REVIEW_FAILED_REASON: &str = "the review could not run";

/// Reason recorded when the reviewer ends without a verdict.
pub const NO_VERDICT_REASON: &str = "the reviewer returned no verdict";

struct Active {
    condition: String,
    verdict: Mutex<Option<Verdict>>,
}

/// A late reviewer can only update the run for which it was started.
#[derive(Default)]
pub struct ActiveGoals(Mutex<HashMap<String, Arc<Active>>>);

impl std::fmt::Debug for ActiveGoals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ActiveGoals")
    }
}

pub(crate) struct ActiveGoal {
    goals: Arc<ActiveGoals>,
    session: String,
    run: Arc<Active>,
}

impl ActiveGoals {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Active>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn begin(
        self: &Arc<Self>,
        session: SessionId,
        condition: &str,
    ) -> Result<ActiveGoal, CallError> {
        let session = session.to_string();
        let mut goals = self.lock();
        let std::collections::hash_map::Entry::Vacant(slot) = goals.entry(session.clone()) else {
            return Err(error(
                STATUS_FAILED_PRECONDITION,
                "a goal is already running in this session",
            ));
        };
        let run = Arc::new(Active {
            condition: condition.into(),
            verdict: Mutex::new(None),
        });
        slot.insert(Arc::clone(&run));
        Ok(ActiveGoal {
            goals: Arc::clone(self),
            session,
            run,
        })
    }
}

impl ActiveGoal {
    pub(crate) fn condition(&self) -> &str {
        &self.run.condition
    }

    pub(crate) fn take_verdict(&self) -> Option<Verdict> {
        self.run
            .verdict
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

impl Drop for ActiveGoal {
    fn drop(&mut self) {
        self.goals.lock().remove(&self.session);
    }
}

fn review_prompt(condition: &str, report: &str) -> String {
    format!(
        "Verify whether this goal is complete. The worker's report is a claim, not evidence: \
         inspect the workspace yourself and run the checks the goal names.\n\n\
         ## GOAL\n{condition}\n\n## WORKER REPORT\n{report}\n\n\
         End your reply with one line of JSON: {{\"met\": true|false, \"reason\": \"...\"}}."
    )
}

/// A reviewer may explain the evidence before the final verdict. A reply
/// without a final verdict counts as not met.
fn parse_verdict(reply: &str) -> Verdict {
    #[derive(serde::Deserialize)]
    struct Json {
        met: bool,
        #[serde(default)]
        reason: String,
    }
    hya_bundle_native_v3::session::parse_final_verdict(reply, |text| {
        serde_json::from_str::<Json>(text).ok()
    })
    .map_or_else(
        || Verdict {
            met: false,
            reason: NO_VERDICT_REASON.into(),
        },
        |verdict| Verdict {
            met: verdict.met,
            reason: verdict.reason,
        },
    )
}

/// The `goal_complete` tool.
#[derive(Debug)]
pub struct GoalComplete(pub Arc<ActiveGoals>);

impl Tool for GoalComplete {
    async fn effects(
        &self,
        request: Packet<b::EffectsRequest, AttachmentData>,
    ) -> Result<b::EffectsResponse, CallError> {
        Ok(b::EffectsResponse {
            footprints: vec![
                b::EffectFootprint {
                    effect_class: b::EffectClass::SessionControl as i32,
                    ..Default::default()
                };
                request.message.arguments.len()
            ],
        })
    }

    async fn execute(
        &self,
        context: &CallContext<'_>,
        _: u64,
        request: ToolRequest<'_>,
    ) -> Result<ToolOutput, CallError> {
        let session = request
            .message
            .context
            .as_ref()
            .map(|ctx| ctx.session.clone())
            .filter(|session| !session.is_empty())
            .ok_or_else(|| error(STATUS_INVALID_ARGUMENT, "goal_complete requires a session"))?;
        let active = self.0.lock().get(&session).cloned().ok_or_else(|| {
            error(
                STATUS_FAILED_PRECONDITION,
                "no goal is active in this session",
            )
        })?;
        let input = arguments(&request)?;
        let report = input
            .get("summary")
            .and_then(serde_json::Value::as_str)
            .filter(|report| {
                !report.trim().is_empty() && report.chars().count() <= MAX_REPORT_CHARS
            })
            .ok_or_else(|| {
                error(
                    STATUS_INVALID_ARGUMENT,
                    format!("summary must contain 1 to {MAX_REPORT_CHARS} characters"),
                )
            })?;
        let spawned = context
            .host()
            .call(
                turn_runner::SPAWN_SESSION_AND_RUN,
                Packet::new(h::SpawnSessionAndRunRequest {
                    parent: Some(session),
                    agent: REVIEWER_AGENT.into(),
                    title: Some("Goal review".into()),
                    prompt: review_prompt(&active.condition, report),
                    ..Default::default()
                }),
            )
            .await
            .and_then(|mut reply| {
                let session = std::mem::take(&mut reply.message.session);
                let finish = reply.message.finish_reason();
                let text = turn_text(reply)?;
                let verdict = match finish {
                    w::FinishReason::Stop | w::FinishReason::Unspecified => parse_verdict(&text),
                    _ => Verdict {
                        met: false,
                        reason: NO_VERDICT_REASON.into(),
                    },
                };
                Ok((session, verdict))
            });
        let record = |verdict| {
            *active
                .verdict
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(verdict);
        };
        let (review_session, verdict) = match spawned {
            Ok(decision) => decision,
            Err(failure) => {
                record(Verdict {
                    met: false,
                    reason: format!("{REVIEW_FAILED_REASON}: {}", failure.message),
                });
                return Err(failure);
            }
        };
        let (title, output) = if verdict.met {
            (
                "Goal confirmed",
                format!(
                    "The reviewer confirmed the goal: {}\nStop working and give your final answer.",
                    verdict.reason
                ),
            )
        } else {
            (
                "Goal not confirmed",
                format!(
                    "The reviewer did not confirm the goal: {}\nKeep working, then call \
                     `{TOOL}` again.",
                    verdict.reason
                ),
            )
        };
        let met = verdict.met;
        record(verdict);
        Ok(ToolOutput {
            bytes: json!({
                "title": title,
                "output": output,
                "metadata": { "met": met, "review_session": review_session },
            })
            .to_string()
            .into_bytes(),
            opaque: false,
            notices: w::NoticesPolicy::Unspecified,
        })
    }
}
