//! Goal-mode iteration driver and structural condition validation.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use hya_bundle_iteration_driver::{
    DriverRunOutcome, GateOutcome, IterationDriver, IterationExecutor, IterationGate, SafetyCaps,
    session_runs::SessionRunner,
};
use hya_bus::conversion::{decode_body, model, model_ref};
use hya_bus::dispatch::{bundle::driver, host::turn_runner};
use hya_bus::status::STATUS_CANCELLED;
use hya_bus::wire::{bundle as b, host as h};
use hya_bus::{AgentName, ModelRef, SessionId};
use hya_bus::{AttachmentData, CallContext, CallError, Packet};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::review::{ActiveGoal, ActiveGoals, REPORT_HINT, TOOL, Verdict};

/// Stable driver identifier registered by `hya/goal`.
pub const GOAL_DRIVER_ID: &str = "goal";

/// Goal-condition contract sections (`/guided-goal` shape): when an author
/// structures a goal at all, these are the expected `##` sections.
const GOAL_CONTRACT_SECTIONS: [&str; 5] = [
    "objective",
    "success criteria",
    "verification",
    "boundaries",
    "stop conditions",
];

/// Validate the structural goal-condition contract.
///
/// Free-form conditions stay allowed — the checks apply only when the author
/// already uses `##` section structure:
/// - at least four of the five contract sections must be present;
/// - the `verification` section, when present, must contain an executable
///   signal: a fenced code block, a backtick-quoted command, or a `$ ` line.
///
/// # Errors
/// Returns [`CallError`] with the missing sections / missing
/// verification signal.
pub fn validate_goal_condition(condition: &str) -> Result<(), CallError> {
    let section_line = |section: &str| {
        condition.lines().any(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with("## ")
                && trimmed[3..]
                    .trim()
                    .to_ascii_lowercase()
                    .starts_with(section)
        })
    };
    let present = GOAL_CONTRACT_SECTIONS
        .iter()
        .filter(|section| section_line(section))
        .count();
    if present == 0 {
        return Ok(());
    }
    if present < 4 {
        return Err(hya_bundle_native_v3::error(
            hya_bus::status::STATUS_INVALID_ARGUMENT,
            format!(
                "structured goal condition carries only {present}/5 contract sections \
             (objective, success criteria, verification, boundaries, stop conditions); \
             either complete the structure or drop the `##` headers"
            ),
        ));
    }
    let verification = condition
        .lines()
        .skip_while(|line| {
            !line
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("## verification")
        })
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with("## "))
        .collect::<Vec<_>>()
        .join("\n");
    let has_executable_signal = verification.contains("```")
        || verification.contains('`')
        || verification
            .lines()
            .any(|line| line.trim_start().starts_with("$ "));
    if !has_executable_signal {
        return Err(hya_bundle_native_v3::error(
            hya_bus::status::STATUS_INVALID_ARGUMENT,
            "structured goal condition has a `## Verification` section without an \
             executable signal; add the exact command (fenced block, backticks, or a \
             `$ ` line)"
                .to_string(),
        ));
    }
    Ok(())
}

/// Only the review of a completion report can confirm the goal. The gate
/// runs that review after the worker's turn has ended, so work the worker
/// does after reporting is part of what the reviewer inspects.
pub(crate) struct GoalGate<'a> {
    pub(crate) goal: ActiveGoal,
    pub(crate) runtime: &'a CallContext<'a>,
}

impl GoalGate<'_> {
    async fn review(&self, cancel: &CancellationToken) -> Result<Option<Verdict>, CallError> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(STATUS_CANCELLED.into()),
            verdict = self.goal.review(self.runtime) => Ok(verdict),
        }
    }

    /// The wrap-up pass after a cap runs without the gate, but `goal_complete`
    /// still works there: a confirmed report from it achieves the goal.
    pub(crate) async fn settle(
        &self,
        outcome: DriverRunOutcome,
        cancel: &CancellationToken,
    ) -> DriverRunOutcome {
        let DriverRunOutcome::BudgetLimited { iterations, .. } = outcome else {
            return outcome;
        };
        match self.review(cancel).await {
            Ok(Some(verdict)) if verdict.met => DriverRunOutcome::Achieved {
                iterations,
                reason: verdict.reason,
            },
            Ok(_) => outcome,
            Err(_) => DriverRunOutcome::Cancelled,
        }
    }
}

#[async_trait]
impl IterationGate for GoalGate<'_> {
    async fn judge(
        &self,
        _activity: &str,
        cancel: &CancellationToken,
    ) -> Result<GateOutcome, CallError> {
        let condition = self.goal.condition();
        let directive = match self.review(cancel).await? {
            Some(verdict) if verdict.met => {
                return Ok(GateOutcome::Stop {
                    reason: verdict.reason,
                });
            }
            Some(verdict) => format!(
                "{condition}\n\nThe reviewer did not confirm the goal: {}\nContinue working \
                 toward it, then call `{TOOL}` again.",
                verdict.reason
            ),
            None => format!("{condition}\n\nContinue working toward the goal. {REPORT_HINT}"),
        };
        Ok(GateOutcome::Continue { directive })
    }
}

struct LeadTurnExecutor<'a> {
    runtime: &'a CallContext<'a>,
    session: SessionId,
    agent: Option<AgentName>,
    model: Option<ModelRef>,
}

#[async_trait]
impl IterationExecutor for LeadTurnExecutor<'_> {
    async fn run_iteration(
        &self,
        directive: &str,
        cancel: &CancellationToken,
    ) -> Result<String, CallError> {
        let host = self.runtime.host();
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(STATUS_CANCELLED.into()),
            outcome = host.call(turn_runner::RUN_TURN, Packet::new(h::TurnStartInput {
                    session: self.session.to_string(),
                    prompt: Some(directive.into()),
                    agent: self.agent.as_ref().map(ToString::to_string),
                    model: self.model.as_ref().map(model),
                    start: h::TurnStart::Always as i32,
                    ..Default::default()
                })) => outcome?,
        };
        hya_bundle_native_v3::session::turn_text(outcome)
    }
}

/// Default worker iteration limit for CLI and session goals.
pub const DEFAULT_MAX_ITERATIONS: u32 = 6;

#[derive(serde::Deserialize)]
struct GoalArgs {
    #[serde(alias = "goal")]
    prompt: String,
    #[serde(default)]
    max_iterations: Option<u32>,
}

impl LeadTurnExecutor<'_> {
    async fn run(
        &self,
        args: GoalArgs,
        goals: &Arc<ActiveGoals>,
        cancel: CancellationToken,
    ) -> Result<DriverRunOutcome, CallError> {
        validate_goal_condition(&args.prompt)?;
        let gate = GoalGate {
            goal: goals.begin(self.session, &args.prompt)?,
            runtime: self.runtime,
        };
        let caps = SafetyCaps {
            max_iterations: args.max_iterations.unwrap_or(DEFAULT_MAX_ITERATIONS),
            ..SafetyCaps::default()
        };
        let directive = format!("{}\n\n{REPORT_HINT}", args.prompt);
        let outcome = IterationDriver::new(caps)
            .with_stall_guard()
            .run(self, &gate, directive, cancel.clone())
            .await?;
        Ok(gate.settle(outcome, &cancel).await)
    }
}

/// Native ABI v3 driver `hya/goal:goal`.
#[derive(Debug, Default, Clone)]
pub struct NativeGoalDriver {
    /// Shared with the `goal_complete` tool of the same bundle instance.
    pub goals: Arc<ActiveGoals>,
}

impl driver::Handler<CallContext<'_>, AttachmentData> for NativeGoalDriver {
    async fn run(
        &self,
        runtime: &CallContext<'_>,
        input: Packet<b::RunRequest, AttachmentData>,
    ) -> Result<Packet<b::RunResponse, AttachmentData>, CallError> {
        let args: GoalArgs = decode_body(&input, &input.message.args)?
            .ok_or(hya_bus::status::STATUS_INVALID_ARGUMENT)?;
        let request = input.message;
        let worker = LeadTurnExecutor {
            runtime,
            session: parse_session(&request.session)?,
            agent: request.agent.map(AgentName::new),
            model: request.model.as_ref().map(model_ref),
        };
        let outcome = worker
            .run(args, &self.goals, runtime.cancellation().clone())
            .await?;
        Ok(Packet::new(b::RunResponse {
            stdout: format!("goal outcome: {outcome:?}\n"),
            ..b::RunResponse::default()
        }))
    }
}

fn start_goal(body: &Value) -> Result<GoalArgs, String> {
    let start: GoalArgs =
        serde_json::from_value(body.clone()).map_err(|_| "a goal is required".to_owned())?;
    if start.prompt.trim().is_empty() {
        return Err("a goal is required".into());
    }
    validate_goal_condition(&start.prompt).map_err(|error| error.message)?;
    Ok(start)
}

/// Runs a goal in an open session for the `/goal` command, on the same path
/// as `hya goal`: the session's own agent works, and its `goal_complete`
/// report is reviewed after the turn.
#[derive(Debug, Default, Clone)]
pub struct GoalRunner {
    /// Shared with the `goal_complete` tool of the same bundle instance.
    pub goals: Arc<ActiveGoals>,
}

impl SessionRunner for GoalRunner {
    fn describe(&self, body: &Value) -> Result<String, String> {
        let start = start_goal(body)?;
        Ok(start.prompt.lines().next().unwrap_or_default().to_owned())
    }

    fn run<'a>(
        &'a self,
        runtime: &'a CallContext<'a>,
        session: SessionId,
        body: Value,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<String, CallError>> + Send + 'a>> {
        Box::pin(async move {
            let start = start_goal(&body).map_err(|message| {
                hya_bundle_native_v3::error(hya_bus::status::STATUS_INVALID_ARGUMENT, message)
            })?;
            let worker = LeadTurnExecutor {
                runtime,
                session,
                agent: None,
                model: None,
            };
            let outcome = worker.run(start, &self.goals, cancel).await?;
            Ok(outcome.describe())
        })
    }
}

fn parse_session(session: &str) -> Result<SessionId, CallError> {
    session.parse::<SessionId>().map_err(|err| {
        hya_bundle_native_v3::error(hya_bus::status::STATUS_INVALID_ARGUMENT, err.to_string())
    })
}
