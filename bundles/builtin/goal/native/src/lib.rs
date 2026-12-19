//! Native ABI v3 implementation of `hya/goal`.

use std::sync::Arc;

use hya_bundle_iteration_driver::session_runs::SessionRuns;
use hya_bundle_native_v3::error;
use hya_bus::dispatch::bundle::{
    bundle_api, driver as driver_api, service as service_api, tool as tool_api,
};
use hya_bus::status::{STATUS_CANCELLED, STATUS_DATA_LOSS, STATUS_INTERNAL};
use hya_bus::tools::Tools;
use hya_bus::wire::handshake::{
    Concurrency, DescribeResponse, Export, Registration, registration::Descriptor,
};
use hya_bus::wire::host as h;
use hya_bus::wire::{self as w, bundle as b};
use hya_bus::{AttachmentData, BundleAuthor, CallError, Packet, Router};
/// Goal-mode iteration driver, safety caps, contract validation, and [`NativeGoalDriver`].
pub mod driver;
/// The worker's completion report and the independent review it starts.
pub mod review;
/// Managed service for `hya/goal`.
pub mod service;

pub use driver::{
    DEFAULT_MAX_ITERATIONS, GOAL_DRIVER_ID, GoalRunner, NativeGoalDriver, validate_goal_condition,
};
pub use review::{ActiveGoals, GoalComplete, REVIEWER_AGENT};
pub use service::{BUNDLE_ID, GOAL_SERVICE_ID, GoalDriverService};

/// Extract only this turn's output, taking ownership of out-of-line text.
fn turn_text(reply: Packet<h::TurnOutcome, AttachmentData>) -> Result<String, CallError> {
    use hya_bus::wire::FinishReason;
    if reply.message.finish_reason() == FinishReason::Cancelled {
        return Err(STATUS_CANCELLED.into());
    }
    if let Some(message) = reply.message.error {
        return Err(error(STATUS_INTERNAL, message));
    }
    if reply.message.finish_reason() == FinishReason::Error {
        return Err(error(STATUS_INTERNAL, "turn failed"));
    }
    let Some(reference) = reply.message.output_body else {
        return Ok(reply.message.output_text);
    };
    let data = reply
        .attachments
        .into_iter()
        .nth(reference.index as usize)
        .ok_or(STATUS_DATA_LOSS)?;
    String::from_utf8(data.bytes).map_err(|_| STATUS_DATA_LOSS.into())
}

const DRIVER_HANDLE: u64 = 1;
const TOOL_HANDLE: u64 = 3;
const API_HANDLE: u64 = 4;

struct Goal {
    service: GoalDriverService,
    driver: NativeGoalDriver,
    tools: Tools<GoalComplete>,
    /// Goals started by `/goal` in an open session.
    runs: Arc<SessionRuns<GoalRunner>>,
}

impl BundleAuthor for Goal {
    fn new() -> Self {
        let goals = Arc::new(ActiveGoals::default());
        let runs = Arc::new(SessionRuns::new(GoalRunner {
            goals: Arc::clone(&goals),
        }));
        Self {
            tools: Tools::new(GoalComplete(Arc::clone(&goals))),
            driver: NativeGoalDriver { goals },
            service: GoalDriverService::with_runs(Arc::clone(&runs)),
            runs,
        }
    }

    fn describe(&self) -> DescribeResponse {
        DescribeResponse {
            concurrency: Concurrency::Concurrent as i32,
            requires: vec![hya_bus::wire::handshake::InterfaceRequirement {
                interface: "hya.native.v3.host.TurnRunner".into(),
                min_revision: 1,
                min_host_release: None,
            }],
            exports: vec![
                Export {
                    interface: "hya.native.v3.bundle.Driver".into(),
                    interface_id: driver_api::ID,
                    revision: driver_api::REVISION,
                    handle: DRIVER_HANDLE,
                    name: driver::GOAL_DRIVER_ID.into(),
                    ..Default::default()
                },
                Export {
                    interface: "hya.native.v3.bundle.Service".into(),
                    interface_id: service_api::ID,
                    revision: service_api::REVISION,
                    handle: 2,
                    name: "goal".into(),
                    ..Default::default()
                },
            ],
            registrations: vec![
                Registration {
                    handle: API_HANDLE,
                    interface_id: bundle_api::ID,
                    descriptor: Some(Descriptor::Api(b::ApiRegistration {
                        endpoints: SessionRuns::<GoalRunner>::endpoints("goal"),
                    })),
                },
                Registration {
                    handle: TOOL_HANDLE,
                    interface_id: tool_api::ID,
                    descriptor: Some(Descriptor::Tool(b::ToolRegistration {
                        schema: Some(w::ToolSchema {
                            name: review::TOOL.into(),
                            description: "Report that the active goal is complete. After the \
                                      turn ends, an independent reviewer verifies it."
                                .into(),
                            ..Default::default()
                        }),
                        conduit_completions: true,
                        ..Default::default()
                    })),
                },
            ],
            ..Default::default()
        }
    }

    fn route(router: &mut Router<Self>) {
        router.register(driver_api::ID, |bundle, ctx, req, packet| {
            Box::pin(driver_api::dispatch(
                &bundle.driver,
                ctx,
                driver_api::REVISION,
                req.method,
                req.context.encoding,
                packet,
            ))
        });
        Tools::register(router, |bundle| &bundle.tools);
        router.register(bundle_api::ID, |bundle, ctx, req, packet| {
            Box::pin(bundle_api::dispatch(
                bundle.runs.as_ref(),
                ctx,
                bundle_api::REVISION,
                req.method,
                req.context.encoding,
                packet,
            ))
        });
        router.register(service_api::ID, |bundle, ctx, req, packet| {
            Box::pin(service_api::dispatch(
                &bundle.service,
                ctx,
                service_api::REVISION,
                req.method,
                req.context.encoding,
                packet,
            ))
        });
    }
}

hya_bus::export_native_bundle_v3!(Goal, id = "hya/goal", version = "0.2.6");

#[cfg(test)]
mod tests;
