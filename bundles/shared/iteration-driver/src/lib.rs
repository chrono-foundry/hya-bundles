//! Shared iteration-driver primitives used by iterative native bundles
//! (`hya/goal` and `hya/loop`).

use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hya_bus::CallError;
use hya_bus::status::STATUS_CANCELLED;
use tokio_util::sync::CancellationToken;

/// Runs started inside an open session, behind a bundle's slash command.
pub mod session_runs;

/// Terminal outcome of a goal or loop run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriverRunOutcome {
    /// Target or goal condition was satisfied.
    Achieved {
        /// Iterations completed.
        iterations: u32,
        /// Reason reported by evaluator/verifier.
        reason: String,
    },
    /// Hit a safety cap before satisfaction.
    Capped {
        /// Iterations completed.
        iterations: u32,
        /// Name of the triggered cap (`max_iterations`, `max_wall_clock`, etc.).
        which: String,
    },
    /// Hit a safety cap and finished one wrap-up pass.
    BudgetLimited {
        /// Iterations completed before wrap-up.
        iterations: u32,
        /// Name of the triggered cap.
        which: String,
    },
    /// Progress stalled before budget exhaustion.
    Stalled {
        /// Iterations completed.
        iterations: u32,
    },
    /// Deterministic condition could not be evaluated.
    InvalidCondition {
        /// Iterations completed.
        iterations: u32,
        /// Condition failure diagnostic.
        reason: String,
    },
    /// Cooperative cancellation was triggered.
    Cancelled,
}

impl DriverRunOutcome {
    /// The outcome in one line, for a person reading a status message.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Achieved { iterations, reason } => {
                format!("achieved after {iterations} iteration(s): {reason}")
            }
            Self::Capped { iterations, which } | Self::BudgetLimited { iterations, which } => {
                format!("not achieved: {which} reached after {iterations} iteration(s)")
            }
            Self::Stalled { iterations } => {
                format!("not achieved: no progress after {iterations} iteration(s)")
            }
            Self::InvalidCondition { reason, .. } => {
                format!("not achieved: the condition is broken: {reason}")
            }
            Self::Cancelled => "stopped".to_owned(),
        }
    }
}

/// Default wall-clock safety cap in seconds (30 minutes).
pub const DEFAULT_MAX_WALL_CLOCK_SECS: u64 = 1800;

/// Hard stops for iteration drivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SafetyCaps {
    /// Maximum worker iterations before capping / budget-limited wrap-up.
    pub max_iterations: u32,
    /// Wall-clock budget for the whole run.
    pub max_wall_clock: Duration,
}

impl Default for SafetyCaps {
    fn default() -> Self {
        Self {
            max_iterations: 50,
            max_wall_clock: Duration::from_secs(DEFAULT_MAX_WALL_CLOCK_SECS),
        }
    }
}

/// Decision from an [`IterationGate`] after one worker iteration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateOutcome {
    /// Stop the driver successfully.
    Stop {
        /// Reason recorded on [`DriverRunOutcome::Achieved`].
        reason: String,
    },
    /// Stop without achieving the target.
    Stalled,
    /// Stop because a deterministic condition is unusable.
    InvalidCondition {
        /// Condition failure description.
        reason: String,
    },
    /// Run another worker iteration with this directive.
    Continue {
        /// Next prompt/directive for the executor.
        directive: String,
    },
}

/// Independent stop authority for iterative runs.
#[async_trait]
pub trait IterationGate: Send + Sync {
    /// Judge whether to stop or continue.
    ///
    /// # Errors
    /// Return [`CallError`] to fail the run.
    async fn judge(
        &self,
        activity: &str,
        cancel: &CancellationToken,
    ) -> Result<GateOutcome, CallError>;
}

/// Runs one worker iteration given a directive string.
#[async_trait]
pub trait IterationExecutor: Send + Sync {
    /// Return the activity of this iteration. The driver never needs earlier rounds.
    ///
    /// # Errors
    /// Propagates turn/store failures.
    async fn run_iteration(
        &self,
        directive: &str,
        cancel: &CancellationToken,
    ) -> Result<String, CallError>;
}

/// Drives executor/gate pairs under [`SafetyCaps`].
pub struct IterationDriver {
    /// Caps applied each iteration.
    pub caps: SafetyCaps,
    /// Behavioral stall guard: stop as [`DriverRunOutcome::Stalled`] when two
    /// consecutive iterations produce the same activity and continuation.
    stall_guard: bool,
}

impl IterationDriver {
    /// Create a driver with the given caps.
    #[must_use]
    pub fn new(caps: SafetyCaps) -> Self {
        Self {
            caps,
            stall_guard: false,
        }
    }

    /// Enable the behavioral stall guard (goal mode).
    #[must_use]
    pub fn with_stall_guard(mut self) -> Self {
        self.stall_guard = true;
        self
    }

    /// Run until the gate stops, a cap trips, or cancel fires.
    ///
    /// # Errors
    /// Propagates non-cancellation executor/gate errors.
    pub async fn run(
        &self,
        executor: &dyn IterationExecutor,
        gate: &dyn IterationGate,
        initial_directive: String,
        cancel: CancellationToken,
    ) -> Result<DriverRunOutcome, CallError> {
        let start = Instant::now();
        let mut directive = initial_directive;
        let mut iterations = 0u32;
        let mut previous_activity: Option<u64> = None;
        loop {
            if cancel.is_cancelled() {
                return Ok(DriverRunOutcome::Cancelled);
            }
            let which = if iterations >= self.caps.max_iterations {
                Some("max_iterations")
            } else if start.elapsed() >= self.caps.max_wall_clock {
                Some("max_wall_clock")
            } else {
                None
            };
            if let Some(which) = which {
                if iterations == 0 {
                    return Ok(DriverRunOutcome::Capped {
                        iterations,
                        which: which.to_string(),
                    });
                }
                // Budget exhaustion is not completion: run exactly one wrap-up
                // pass that demands a handoff summary, then report
                // `BudgetLimited` instead of forging an `Achieved`.
                match executor
                    .run_iteration(&wrap_up_directive(which), &cancel)
                    .await
                {
                    Err(err) if err.code == STATUS_CANCELLED => {
                        return Ok(DriverRunOutcome::Cancelled);
                    }
                    result => {
                        result?;
                    }
                }
                if cancel.is_cancelled() {
                    return Ok(DriverRunOutcome::Cancelled);
                }
                return Ok(DriverRunOutcome::BudgetLimited {
                    iterations,
                    which: which.to_string(),
                });
            }
            iterations += 1;
            let activity = match executor.run_iteration(&directive, &cancel).await {
                Err(err) if err.code == STATUS_CANCELLED => return Ok(DriverRunOutcome::Cancelled),
                result => result?,
            };
            if cancel.is_cancelled() {
                return Ok(DriverRunOutcome::Cancelled);
            }
            let judgment = match gate.judge(&activity, &cancel).await {
                Err(err) if err.code == STATUS_CANCELLED => return Ok(DriverRunOutcome::Cancelled),
                result => result?,
            };
            if cancel.is_cancelled() {
                return Ok(DriverRunOutcome::Cancelled);
            }
            match judgment {
                GateOutcome::Stop { reason } => {
                    return Ok(DriverRunOutcome::Achieved { iterations, reason });
                }
                GateOutcome::Stalled => return Ok(DriverRunOutcome::Stalled { iterations }),
                GateOutcome::InvalidCondition { reason } => {
                    return Ok(DriverRunOutcome::InvalidCondition { iterations, reason });
                }
                GateOutcome::Continue { directive: next } => {
                    // A new verdict or directive is progress even if the worker
                    // repeats its final line. Keep only one round's fingerprint.
                    if self.stall_guard {
                        let mut hasher = std::collections::hash_map::DefaultHasher::new();
                        (&activity, &next).hash(&mut hasher);
                        let fingerprint = hasher.finish();
                        if previous_activity == Some(fingerprint) {
                            return Ok(DriverRunOutcome::Stalled { iterations });
                        }
                        previous_activity = Some(fingerprint);
                    }
                    directive = next;
                }
            }
        }
    }
}

/// Wrap-up directive for the [`DriverRunOutcome::BudgetLimited`] pass: no new
/// substantive work, hand off verifiable state instead.
#[must_use]
pub fn wrap_up_directive(which: &str) -> String {
    format!(
        "BUDGET LIMIT REACHED ({which}). Do not start any new substantive work. \
         Wrap up now: report what was completed, the current verifiable state, \
         and the remaining work as a handoff. Budget exhaustion is not completion."
    )
}

/// Strip YAML frontmatter (`---\n...\n---\n`) from a `SKILL.md` document,
/// returning its trimmed body.
#[must_use]
pub fn skill_prompt_body(content: &str) -> &str {
    content
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n").map(|(_, body)| body.trim()))
        .unwrap_or(content)
}
