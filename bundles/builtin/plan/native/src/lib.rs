//! Plan mode: the `/plan` run, the plan approval tool and its visibility hook.
//!
//! The host owns a session's agent, so the bundle cannot switch it. `/plan`
//! instead runs the read-only `hya-plan` agent in a child session. When the
//! user approves the plan through `plan_exit`, the session's own agent
//! implements it in the next turn.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use hya_bundle_iteration_driver::session_runs::{SessionRunner, SessionRuns};
use hya_bundle_native_v3::session::turn_text;
use hya_bus::conversion::{decode_body, json};
use hya_bus::dispatch::{
    bundle::{bundle_api, hook, service, tool},
    host::{session_store, tool_host, turn_runner},
};
use hya_bus::status::{
    STATUS_CANCELLED, STATUS_FAILED_PRECONDITION, STATUS_INTERNAL, STATUS_INVALID_ARGUMENT,
};
use hya_bus::tools::{Tool, ToolOutput, ToolRequest, Tools};
use hya_bus::wire::{self as w, bundle as b, handshake as hs, host as h};
use hya_bus::{AttachmentData, BundleAuthor, CallContext, CallError, Packet, Router, SessionId};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const NAME: &str = "plan_exit";
/// The read-only agent a `/plan` turn runs as.
const PLAN_AGENT: &str = "hya-plan";
const IMPLEMENT: &str = "The user approved this plan. Implement it now.";

/// Session metadata key holding the token of the `/plan` run that started a
/// plan child. Other `hya-plan` sessions under the same parent carry none or
/// another run's token. Tokens are random, so a child from before a restart
/// never carries the token of a run in this process.
const RUN_KEY: &str = "hya_plan_run";

/// The `/plan` run waiting in a parent session.
struct Run {
    token: u64,
    approved: Option<String>,
}

#[derive(Default)]
struct Approvals {
    runs: Mutex<HashMap<String, Run>>,
}

impl Approvals {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Run>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start waiting for the plan of a run in `session`. Returns the token
    /// its plan child carries.
    fn begin(&self, session: &str) -> u64 {
        let token = uuid::Uuid::new_v4().as_u64_pair().0;
        self.lock().insert(
            session.to_owned(),
            Run {
                token,
                approved: None,
            },
        );
        token
    }

    /// Stop waiting in `session`, returning the approved plan, if any.
    fn finish(&self, session: &str) -> Option<String> {
        self.lock().remove(session)?.approved
    }

    /// Record `plan` for the run in `session` that started the child with
    /// `token`. `false` when no `/plan` run will act on it.
    fn approve(&self, session: &str, token: u64, plan: &str) -> bool {
        match self.lock().get_mut(session) {
            Some(run) if run.token == token => {
                run.approved = Some(plan.to_owned());
                true
            }
            _ => false,
        }
    }

    /// Drop the plan approved for the run that started the child with `token`.
    fn withdraw(&self, session: &str, token: u64) {
        if let Some(run) = self.lock().get_mut(session)
            && run.token == token
        {
            run.approved = None;
        }
    }
}

async fn summary(
    runtime: &CallContext<'_>,
    session: &str,
) -> Result<Packet<h::SessionMetadataResponse, AttachmentData>, CallError> {
    let request = Packet::new(w::SessionRef {
        session: session.to_owned(),
    });
    runtime
        .host()
        .call(session_store::SESSION_METADATA, request)
        .await
}

/// The agent `session` runs and, for a child that a `/plan` run started, its
/// parent and the run's token.
async fn caller(
    runtime: &CallContext<'_>,
    session: &str,
) -> Result<(Option<String>, Option<(String, u64)>), CallError> {
    let reply = summary(runtime, session).await?;
    let Some(summary) = reply.message.metadata.as_ref() else {
        return Ok((None, None));
    };
    let metadata: Option<Value> = decode_body(&reply, &summary.metadata)?;
    let token = metadata.and_then(|metadata| metadata.get(RUN_KEY)?.as_u64());
    Ok((summary.agent.clone(), summary.parent.clone().zip(token)))
}

/// Runs `/plan <request>`: the plan agent in a child session, then the
/// implementation by the session's own agent once the plan is approved.
struct PlanRunner(Arc<Approvals>);

fn plan_request(body: &Value) -> Result<String, String> {
    body.get("request")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|request| !request.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "say what to plan".to_owned())
}

/// The plan agent's turn in a child of `session`, tagged with the run's `token`.
async fn plan_turn(
    runtime: &CallContext<'_>,
    session: SessionId,
    request: &str,
    token: u64,
    cancel: &CancellationToken,
) -> Result<(), CallError> {
    let host = runtime.host();
    let mut spawn = Packet::new(h::SpawnSessionAndRunRequest {
        parent: Some(session.to_string()),
        agent: PLAN_AGENT.into(),
        title: Some("Plan".into()),
        prompt: request.into(),
        ..Default::default()
    });
    spawn.message.metadata = Some(json(&mut spawn, &json!({ RUN_KEY: token }))?);
    let outcome = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(STATUS_CANCELLED.into()),
        outcome = host.call(turn_runner::SPAWN_SESSION_AND_RUN, spawn) => outcome?,
    };
    turn_text(outcome).map(drop)
}

async fn implement_turn(
    runtime: &CallContext<'_>,
    session: SessionId,
    plan: &str,
    cancel: &CancellationToken,
) -> Result<(), CallError> {
    let host = runtime.host();
    let start = Packet::new(h::TurnStartInput {
        session: session.to_string(),
        prompt: Some(format!("{IMPLEMENT}\n\n{plan}")),
        start: h::TurnStart::Always as i32,
        ..Default::default()
    });
    let outcome = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(STATUS_CANCELLED.into()),
        outcome = host.call(turn_runner::RUN_TURN, start) => outcome?,
    };
    turn_text(outcome).map(drop)
}

/// Where a `/plan` run stands once the plan agent's turn has ended.
#[derive(Debug, PartialEq)]
enum Planned {
    Implement(String),
    Report(&'static str),
}

/// A turn that did not finish, as the run's failure: where the plan stands and why.
fn unfinished(what: &str, error: CallError, effect: &str) -> CallError {
    CallError {
        message: format!("{what} did not finish ({}): {effect}", error.message),
        ..error
    }
}

/// A stopped plan turn is the user's choice, not a failure, and never leads
/// to the implementation, whether or not a plan was approved before it.
fn planned(turn: Result<(), CallError>, approved: Option<String>) -> Result<Planned, CallError> {
    match (turn, approved) {
        (Err(error), Some(_)) if error.code == STATUS_CANCELLED => Ok(Planned::Report(
            "plan approved, but planning was stopped: nothing was changed",
        )),
        (Err(error), None) if error.code == STATUS_CANCELLED => Ok(Planned::Report(
            "planning was stopped before a plan was approved: nothing was changed",
        )),
        (Err(error), None) => Err(unfinished("planning", error, "nothing was changed")),
        (Ok(()), None) => Ok(Planned::Report(
            "plan ready, not approved: nothing was changed",
        )),
        // An approved plan is complete even when the plan agent's turn failed after it.
        (_, Some(plan)) => Ok(Planned::Implement(plan)),
    }
}

/// The run's result once the implementation turn has ended.
fn implemented(turn: Result<(), CallError>) -> Result<String, CallError> {
    match turn {
        Ok(()) => Ok("plan approved and implemented".to_owned()),
        Err(error) if error.code == STATUS_CANCELLED => Ok(
            "plan approved, but the implementation was stopped: changes may be partial".to_owned(),
        ),
        Err(error) => Err(unfinished(
            "plan approved, but the implementation",
            error,
            "changes may be partial",
        )),
    }
}

impl SessionRunner for PlanRunner {
    fn describe(&self, body: &Value) -> Result<String, String> {
        let request = plan_request(body)?;
        Ok(request.lines().next().unwrap_or_default().to_owned())
    }

    fn run<'a>(
        &'a self,
        runtime: &'a CallContext<'a>,
        session: SessionId,
        body: Value,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<String, CallError>> + Send + 'a>> {
        Box::pin(async move {
            let request = plan_request(&body).map_err(|message| CallError {
                code: STATUS_INVALID_ARGUMENT,
                message,
                detail: Vec::new(),
            })?;
            let key = session.to_string();
            let token = self.0.begin(&key);
            let turn = plan_turn(runtime, session, &request, token, &cancel).await;
            let plan = match planned(turn, self.0.finish(&key))? {
                Planned::Implement(plan) => plan,
                Planned::Report(state) => return Ok(state.to_owned()),
            };
            let own_agent = summary(runtime, &key)
                .await?
                .message
                .metadata
                .and_then(|summary| summary.agent);
            if own_agent.as_deref() == Some(PLAN_AGENT) {
                return Ok(format!(
                    "plan approved, but this session runs the read-only {PLAN_AGENT} agent: \
                     switch with /agent to implement it"
                ));
            }
            implemented(implement_turn(runtime, session, &plan, &cancel).await)
        })
    }
}

/// Starts and stops the worker behind `/plan` with the bundle.
struct Lifecycle(Arc<SessionRuns<PlanRunner>>);

impl service::Handler<CallContext<'_>, AttachmentData> for Lifecycle {
    async fn start(
        &self,
        runtime: &CallContext<'_>,
        _: Packet<b::ExportRef, AttachmentData>,
    ) -> Result<Packet<w::Empty, AttachmentData>, CallError> {
        self.0.start(runtime)?;
        Ok(Packet::default())
    }

    async fn stop(
        &self,
        _: &CallContext<'_>,
        _: Packet<b::StopRequest, AttachmentData>,
    ) -> Result<Packet<w::Empty, AttachmentData>, CallError> {
        self.0.stop().await;
        Ok(Packet::default())
    }

    async fn health(
        &self,
        _: &CallContext<'_>,
        _: Packet<b::ExportRef, AttachmentData>,
    ) -> Result<Packet<b::HealthResponse, AttachmentData>, CallError> {
        Ok(Packet::new(b::HealthResponse {
            healthy: true,
            status: "ready".into(),
            details: None,
        }))
    }
}

struct Plan {
    tools: Tools<PlanExit>,
    service: Lifecycle,
}

impl BundleAuthor for Plan {
    fn new() -> Self {
        let approvals = Arc::new(Approvals::default());
        Self {
            tools: Tools::new(PlanExit(Arc::clone(&approvals))),
            service: Lifecycle(Arc::new(SessionRuns::new(PlanRunner(approvals)))),
        }
    }

    fn describe(&self) -> hs::DescribeResponse {
        use hs::registration::Descriptor;
        hs::DescribeResponse {
            concurrency: hs::Concurrency::Concurrent as i32,
            requires: ["SessionStore", "TurnRunner", "ToolHost"]
                .map(|name| hs::InterfaceRequirement {
                    interface: format!("hya.native.v3.host.{name}"),
                    min_revision: 1,
                    min_host_release: None,
                })
                .into(),
            exports: vec![hs::Export {
                interface: "hya.native.v3.bundle.Service".into(),
                interface_id: service::ID,
                revision: service::REVISION,
                handle: 3,
                name: "plan".into(),
                ..Default::default()
            }],
            registrations: vec![
                hs::Registration {
                    handle: 4,
                    interface_id: bundle_api::ID,
                    descriptor: Some(Descriptor::Api(b::ApiRegistration {
                        endpoints: SessionRuns::<PlanRunner>::endpoints("plan"),
                    })),
                },
                hs::Registration {
                    handle: 1,
                    interface_id: tool::ID,
                    descriptor: Some(Descriptor::Tool(b::ToolRegistration {
                        schema: Some(w::ToolSchema {
                            name: NAME.into(),
                            description: "Ask the user to approve the finished plan so that it can be implemented.".into(),
                            ..Default::default()
                        }),
                        conduit_completions: true,
                        ..Default::default()
                    })),
                },
                hs::Registration {
                    handle: 2,
                    interface_id: hook::ID,
                    descriptor: Some(Descriptor::Hook(b::HookRegistration {
                        interests: vec![b::HookInterest {
                            point: b::HookPoint::ToolVisibility as i32,
                            mode: b::HookMode::Intercept as i32,
                            ..Default::default()
                        }],
                        ..Default::default()
                    })),
                },
            ],
            ..Default::default()
        }
    }

    fn route(router: &mut Router<Self>) {
        Tools::register(router, |bundle| &bundle.tools);
        hya_bus::register_interface!(router, hook);
        router.register(service::ID, |bundle, ctx, req, packet| {
            Box::pin(service::dispatch(
                &bundle.service,
                ctx,
                service::REVISION,
                req.method,
                req.context.encoding,
                packet,
            ))
        });
        router.register(bundle_api::ID, |bundle, ctx, req, packet| {
            Box::pin(bundle_api::dispatch(
                bundle.service.0.as_ref(),
                ctx,
                bundle_api::REVISION,
                req.method,
                req.context.encoding,
                packet,
            ))
        });
    }
}

struct PlanExit(Arc<Approvals>);

impl Tool for PlanExit {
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
            .ok_or_else(|| CallError {
                code: STATUS_INVALID_ARGUMENT,
                message: "plan_exit requires a session".into(),
                detail: Vec::new(),
            })?;
        // Only the text the user saw in the interaction may be implemented.
        let input = hya_bundle_native_v3::arguments(&request)?;
        let plan = input
            .get("plan")
            .and_then(Value::as_str)
            .filter(|plan| !plan.trim().is_empty())
            .ok_or_else(|| CallError {
                code: STATUS_INVALID_ARGUMENT,
                message: "plan_exit requires the complete plan".into(),
                detail: Vec::new(),
            })?;
        // Only the `/plan` run that started this session can hand the plan on:
        // the host owns the session's agent.
        let (agent, run) = caller(context, &session).await?;
        // A new proposal replaces an earlier approval, whatever the user answers.
        if let Some((parent, token)) = &run {
            self.0.withdraw(parent, *token);
        }
        let response = context
            .host()
            .call(
                tool_host::APPLY_EFFECTS,
                Packet::new(h::ApplyEffectsRequest {
                    effects: vec![h::ToolEffect {
                        effect_id: 1,
                        effect: Some(h::tool_effect::Effect::Ask(h::AskQuestions {
                            questions: vec![h::Question {
                                question: format!("{plan}\n\nApprove it and start implementing?"),
                                header: "Plan approval".into(),
                                options: ["Yes", "No"]
                                    .map(|label| h::QuestionOption {
                                        label: label.into(),
                                        description: String::new(),
                                    })
                                    .into(),
                                allow_custom: Some(false),
                                ..Default::default()
                            }],
                        })),
                    }],
                }),
            )
            .await?;
        let answers = match response
            .message
            .completions
            .into_iter()
            .next()
            .and_then(|c| c.outcome)
        {
            Some(h::effect_completion::Outcome::Answers(answers)) => answers,
            Some(h::effect_completion::Outcome::Error(error)) => {
                return Err(CallError {
                    code: error.code,
                    message: error.message,
                    detail: Vec::new(),
                });
            }
            _ => return Err(STATUS_INTERNAL.into()),
        };
        if !matches!(answers.answers.first().and_then(|a| a.answer.as_ref()),
            Some(h::question_answer::Answer::Selected(options)) if options.indices == [0])
        {
            return Err(CallError {
                code: STATUS_FAILED_PRECONDITION,
                message: "plan exit rejected by user".into(),
                detail: Vec::new(),
            });
        }
        let output = if run.is_some_and(|(parent, token)| self.0.approve(&parent, token, plan)) {
            "The user approved the plan. End your turn now: the session's agent implements it next."
        } else if agent.as_deref() == Some(PLAN_AGENT) {
            "The user approved the plan. This session still runs the read-only plan agent, which \
             cannot implement it. Tell the user to switch agents with `/agent` and then ask for \
             the implementation."
        } else {
            "The user approved the plan. Implement it now."
        };
        Ok(ToolOutput {
            bytes: json!({
                "title": "Plan approved",
                "output": output,
                "metadata": {},
            })
            .to_string()
            .into_bytes(),
            opaque: false,
            notices: w::NoticesPolicy::Unspecified,
        })
    }
}

impl hook::Handler<CallContext<'_>, AttachmentData> for Plan {
    async fn intercept(
        &self,
        _: &CallContext<'_>,
        request: Packet<b::InterceptRequest, AttachmentData>,
    ) -> Result<Packet<b::InterceptResponse, AttachmentData>, CallError> {
        let outcome = match request.message.input {
            Some(b::intercept_request::Input::Visibility(input)) if !input.interactive => Some(
                b::intercept_response::Outcome::Visibility(b::VisibilityOutcome {
                    decision: b::VisibilityDecision::Hide as i32,
                    tools: vec![NAME.into()],
                }),
            ),
            _ => None,
        };
        Ok(Packet::new(b::InterceptResponse {
            outcome,
            ..Default::default()
        }))
    }
}

hya_bus::export_native_bundle_v3!(Plan, id = "hya/plan", version = "0.2.6");

#[cfg(test)]
mod tests {
    use super::*;
    use hook::Handler;
    use hya_bus::test_host::TestHost;

    /// Scripts the user's answer, and the metadata of `test-session`: a child
    /// of `lead-session` running `agent`, started by the `/plan` run with
    /// token `run`, if any.
    fn answer(host: &TestHost, index: u32, agent: &str, run: Option<u64>) -> Result<(), CallError> {
        host.script(
            tool_host::APPLY_EFFECTS,
            Ok(Packet::new(h::ApplyEffectsResponse {
                completions: vec![h::EffectCompletion {
                    effect_id: 1,
                    outcome: Some(h::effect_completion::Outcome::Answers(h::Answers {
                        answers: vec![h::QuestionAnswer {
                            answer: Some(h::question_answer::Answer::Selected(
                                h::SelectedOptions {
                                    indices: vec![index],
                                },
                            )),
                        }],
                    })),
                }],
            })),
        )?;
        let mut reply = Packet::new(h::SessionMetadataResponse {
            metadata: Some(h::SessionSummary {
                session: "test-session".into(),
                parent: Some("lead-session".into()),
                agent: Some(agent.into()),
                ..Default::default()
            }),
        });
        if let Some(token) = run {
            let metadata = json(&mut reply, &json!({ RUN_KEY: token }))?;
            if let Some(summary) = reply.message.metadata.as_mut() {
                summary.metadata = Some(metadata);
            }
        }
        host.script(session_store::SESSION_METADATA, Ok(reply))
    }

    async fn propose(
        host: &TestHost,
        approvals: &Arc<Approvals>,
        plan: &str,
    ) -> Result<ToolOutput, CallError> {
        let mut packet = Packet::new(w::Empty::default());
        let arguments = json(&mut packet, &json!({"plan": plan}))?;
        PlanExit(Arc::clone(approvals))
            .execute(
                &host.context(),
                1,
                ToolRequest {
                    message: b::ToolBatchItem {
                        call: Some(w::ToolInvocation {
                            tool: NAME.into(),
                            arguments: Some(arguments),
                            ..Default::default()
                        }),
                        context: Some(b::ToolCallContext {
                            session: "test-session".into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    attachments: &packet.attachments,
                },
            )
            .await
    }

    #[tokio::test]
    async fn approval_uses_the_scoped_question_effect() -> Result<(), CallError> {
        let host = TestHost::new("hya/plan");
        for index in [0, 1, 2] {
            let approvals = Arc::new(Approvals::default());
            // Only the first call has a `/plan` run waiting on its approval.
            let run = (index == 0).then(|| approvals.begin("lead-session"));
            answer(&host, index, PLAN_AGENT, run)?;
            let plan = if index == 2 { "   " } else { "Add a retry." };
            let result = propose(&host, &approvals, plan).await;
            if index == 0 {
                let output: serde_json::Value =
                    serde_json::from_slice(&result?.bytes).map_err(|_| STATUS_INTERNAL)?;
                assert_eq!(output["title"], "Plan approved");
                // The `/plan` run hands this plan to the implementation turn.
                assert_eq!(
                    approvals.finish("lead-session").as_deref(),
                    Some("Add a retry.")
                );
                assert!(
                    output["output"]
                        .as_str()
                        .is_some_and(|text| text.contains("implements it next"))
                );
            } else if index == 1 {
                assert!(matches!(result, Err(error) if error.message.contains("rejected")));
            } else {
                assert!(matches!(result, Err(error) if error.code == STATUS_INVALID_ARGUMENT));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_later_rejection_withdraws_an_earlier_approval() -> Result<(), CallError> {
        let host = TestHost::new("hya/plan");
        let approvals = Arc::new(Approvals::default());
        let run = approvals.begin("lead-session");
        answer(&host, 0, PLAN_AGENT, Some(run))?;
        propose(&host, &approvals, "A").await?;
        answer(&host, 1, PLAN_AGENT, Some(run))?;
        let rejected = propose(&host, &approvals, "B").await;
        assert!(matches!(rejected, Err(error) if error.message.contains("rejected")));
        // What `PlanRunner::run` hands to the implementation turn.
        let handed = approvals.finish("lead-session");
        assert_eq!(handed, None, "a rejected proposal must not leave plan A");
        Ok(())
    }

    #[tokio::test]
    async fn only_the_runs_own_child_is_promised_an_implementation() -> Result<(), CallError> {
        let host = TestHost::new("hya/plan");
        let approvals = Arc::new(Approvals::default());
        let run = approvals.begin("lead-session");
        // Another `hya-plan` child of the same parent: none, or an earlier run's token.
        for foreign in [None, Some(run ^ 1)] {
            answer(&host, 0, PLAN_AGENT, foreign)?;
            let output = propose(&host, &approvals, "cache plan").await?;
            let output: serde_json::Value =
                serde_json::from_slice(&output.bytes).map_err(|_| STATUS_INTERNAL)?;
            let text = output["output"].as_str().unwrap_or_default();
            assert!(!text.contains("implements it next"), "{text}");
            assert!(text.contains("switch agents with `/agent`"), "{text}");
        }
        assert_eq!(approvals.finish("lead-session"), None);
        Ok(())
    }

    #[tokio::test]
    async fn a_session_that_can_implement_is_told_to_implement() -> Result<(), CallError> {
        let host = TestHost::new("hya/plan");
        let approvals = Arc::new(Approvals::default());
        // Outside a `/plan` run, the session's own agent receives the approval.
        answer(&host, 0, "hya-main", None)?;
        let output = propose(&host, &approvals, "1. add the retry loop").await?;
        let output: serde_json::Value =
            serde_json::from_slice(&output.bytes).map_err(|_| STATUS_INTERNAL)?;
        assert_eq!(
            output["output"],
            "The user approved the plan. Implement it now."
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_child_from_before_a_restart_never_matches_a_new_run() -> Result<(), CallError> {
        let host = TestHost::new("hya/plan");
        // Each bundle process has its own `Approvals`; the child's token persists.
        let stale = Approvals::default().begin("lead-session");
        let approvals = Arc::new(Approvals::default());
        approvals.begin("lead-session");
        answer(&host, 0, PLAN_AGENT, Some(stale))?;
        let output = propose(&host, &approvals, "stale plan").await?;
        let output: serde_json::Value =
            serde_json::from_slice(&output.bytes).map_err(|_| STATUS_INTERNAL)?;
        let text = output["output"].as_str().unwrap_or_default();
        assert!(!text.contains("implements it next"), "{text}");
        assert_eq!(approvals.finish("lead-session"), None);
        Ok(())
    }

    #[tokio::test]
    async fn hides_plan_exit_in_noninteractive_turns() -> Result<(), CallError> {
        let host = TestHost::new("hya/plan");
        let plan = Plan::new();
        for interactive in [true, false] {
            let reply = plan
                .intercept(
                    &host.context(),
                    Packet::new(b::InterceptRequest {
                        input: Some(b::intercept_request::Input::Visibility(
                            b::ToolVisibilityInput {
                                interactive,
                                ..Default::default()
                            },
                        )),
                        ..Default::default()
                    }),
                )
                .await?;
            if interactive {
                assert!(reply.message.outcome.is_none());
            } else {
                assert!(matches!(reply.message.outcome,
                    Some(b::intercept_response::Outcome::Visibility(outcome))
                    if outcome.tools == [NAME] && outcome.decision == b::VisibilityDecision::Hide as i32));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_stopped_or_failed_turn_reports_where_the_plan_stands() -> Result<(), CallError> {
        let cancel = CancellationToken::new();
        for reason in [w::FinishReason::Cancelled, w::FinishReason::Error] {
            let stopped = reason == w::FinishReason::Cancelled;
            let outcome = || {
                Ok(Packet::new(h::TurnOutcome {
                    finish_reason: reason as i32,
                    ..Default::default()
                }))
            };
            let host = TestHost::new("hya/plan");
            let context = host.context();
            for approved in [None, Some("Add a retry.".to_owned())] {
                host.script(turn_runner::SPAWN_SESSION_AND_RUN, outcome())?;
                let turn = plan_turn(&context, SessionId::new(), "Plan it.", 1, &cancel).await;
                let state = planned(turn, approved.clone());
                match (stopped, approved) {
                    // A stop is the user's choice: no failure, and nothing is implemented.
                    (true, None) => assert_eq!(
                        state?,
                        Planned::Report(
                            "planning was stopped before a plan was approved: nothing was changed"
                        )
                    ),
                    (true, Some(_)) => assert_eq!(
                        state?,
                        Planned::Report(
                            "plan approved, but planning was stopped: nothing was changed"
                        )
                    ),
                    (false, None) => assert!(
                        matches!(&state, Err(error) if error.message
                            == "planning did not finish (turn failed): nothing was changed"),
                        "{state:?}"
                    ),
                    (false, Some(plan)) => assert_eq!(state?, Planned::Implement(plan)),
                }
            }
            host.script(turn_runner::RUN_TURN, outcome())?;
            let run = implemented(
                implement_turn(&context, SessionId::new(), "Add a retry.", &cancel).await,
            );
            if stopped {
                assert_eq!(
                    run?,
                    "plan approved, but the implementation was stopped: changes may be partial"
                );
            } else {
                assert!(
                    matches!(&run, Err(error) if error.message
                        == "plan approved, but the implementation did not finish (turn failed): \
                            changes may be partial"),
                    "{run:?}"
                );
            }
        }
        Ok(())
    }
}
