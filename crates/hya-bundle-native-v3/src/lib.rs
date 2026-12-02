//! Shared host calls and filesystem helpers for native ABI v3 bundles.

use hya_bundle_sdk::conversion::decode_body;
use hya_bundle_sdk::dispatch::host::{catalog_reader, tool_host};
use hya_bundle_sdk::status::*;
use hya_bundle_sdk::tools::{ToolOutput, ToolRequest};
use hya_bundle_sdk::wire::{self as w, host as h};
use hya_bundle_sdk::{Action, AttachmentData, CallContext, CallError, Packet, Resource, ToolError};
use hya_bundle_sdk::{ToolName, ToolSchema};
use serde_json::{Value, json};

/// Lexical workspace paths and LSP URI spelling.
pub mod path;
/// Recorded reducer tests for the native state handle protocol.
#[cfg(feature = "test-support")]
pub mod replay;
/// Scoped native session and model calls.
pub mod session;

mod patterns;
mod project_scope;

pub use patterns::{external_directory_grant_matches, glob_match};
pub use project_scope::ProjectScope;

/// Construct an object-input tool schema from property and required-key sets.
#[must_use]
pub fn obj_schema(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> ToolSchema {
    ToolSchema {
        name: ToolName::new(name),
        description: description.to_owned(),
        input_schema: json!({ "type": "object", "properties": properties, "required": required }),
        output_schema: None,
    }
}

/// Build a diagnostic with a native terminal status.
pub fn error(code: u32, message: impl Into<String>) -> CallError {
    CallError {
        code,
        message: message.into(),
        detail: Vec::new(),
    }
}

/// Map a bundle tool error to its native terminal status.
pub fn tool_error(err: ToolError) -> CallError {
    match err {
        ToolError::Input(message) => error(STATUS_INVALID_ARGUMENT, message),
        ToolError::Json(error_value) => error(STATUS_INVALID_ARGUMENT, error_value.to_string()),
        ToolError::Permission(error_value) => {
            error(STATUS_PERMISSION_DENIED, error_value.to_string())
        }
        ToolError::Cancelled => STATUS_CANCELLED.into(),
        ToolError::Overloaded(message) => error(STATUS_RESOURCE_EXHAUSTED, message),
        other => error(STATUS_FAILED_PRECONDITION, other.to_string()),
    }
}

/// Read the JSON input for a submitted tool call.
pub fn arguments(request: &ToolRequest<'_>) -> Result<Value, CallError> {
    let reference = request
        .message
        .call
        .as_ref()
        .and_then(|call| call.arguments)
        .ok_or(STATUS_INVALID_ARGUMENT)?;
    decode_arguments(request.attachments, &reference)
}

/// Read a record-local JSON argument attachment.
pub fn decode_arguments(
    attachments: &[AttachmentData],
    reference: &w::AttachmentRef,
) -> Result<Value, CallError> {
    let data = attachments
        .get(reference.index as usize)
        .ok_or(STATUS_INVALID_ARGUMENT)?;
    serde_json::from_slice(&data.bytes)
        .map_err(|err| error(STATUS_INVALID_ARGUMENT, err.to_string()))
}

/// Return a JSON tool result using the registration's notices policy.
pub fn output(value: Value) -> Result<ToolOutput, CallError> {
    Ok(ToolOutput {
        bytes: serde_json::to_vec(&value).map_err(|err| error(STATUS_INTERNAL, err.to_string()))?,
        opaque: false,
        notices: w::NoticesPolicy::Unspecified,
    })
}

/// Submit one effect and retain the response attachments for its outcome.
pub async fn apply_effect(
    context: &CallContext<'_>,
    request: Packet<h::ApplyEffectsRequest, AttachmentData>,
) -> Result<Packet<h::effect_completion::Outcome, AttachmentData>, CallError> {
    let mut response = context
        .host()
        .call(tool_host::APPLY_EFFECTS, request)
        .await?;
    let outcome = response
        .message
        .completions
        .pop()
        .and_then(|item| item.outcome)
        .ok_or(STATUS_INTERNAL)?;
    match outcome {
        h::effect_completion::Outcome::Error(failure) => Err(error(failure.code, failure.message)),
        message => Ok(Packet {
            message,
            attachments: response.attachments,
        }),
    }
}

/// Wrap a single effect in its request.
pub fn effect_request(
    effect: h::tool_effect::Effect,
) -> Packet<h::ApplyEffectsRequest, AttachmentData> {
    Packet::new(h::ApplyEffectsRequest {
        effects: vec![h::ToolEffect {
            effect_id: 1,
            effect: Some(effect),
        }],
    })
}

/// Check an interactive resource permission using the current tool authority.
pub async fn permission(
    context: &CallContext<'_>,
    action: Action,
    resource: Resource,
) -> Result<(), ToolError> {
    check_permission(context, action, resource, true).await
}

/// Ask the host to authorize one scoped tool action.
pub async fn check_permission(
    context: &CallContext<'_>,
    action: Action,
    resource: Resource,
    interactive: bool,
) -> Result<(), ToolError> {
    let kind = match resource {
        Resource::Tool(_) => "tool",
        Resource::Path(_) => "path",
        Resource::Glob(_) => "glob",
        Resource::Command(_) => "command",
        Resource::Agent(_) => "agent",
        Resource::Url(_) => "url",
        Resource::WebSearch(_) => "web_search",
        Resource::Skill(_) => "skill",
        Resource::Any => "any",
    };
    let reply = apply_effect(
        context,
        effect_request(h::tool_effect::Effect::Permission(h::CheckPermission {
            action: Some(w::PermissionAction {
                name: action.as_str().into(),
            }),
            resource: Some(w::PermissionResource {
                kind: kind.into(),
                identifier: (!matches!(resource, Resource::Path(_) | Resource::Any))
                    .then(|| resource.pattern()),
                path: match &resource {
                    Resource::Path(path) => Some(path.as_bytes().to_vec()),
                    _ => None,
                },
            }),
            interactive,
        })),
    )
    .await
    .map_err(|err| {
        if err.code == STATUS_CANCELLED {
            ToolError::Cancelled
        } else {
            ToolError::Other(err.message)
        }
    })?;
    match reply.message {
        h::effect_completion::Outcome::Permission(outcome) => {
            if matches!(
                outcome.decision(),
                w::PermissionDecision::AllowAlways | w::PermissionDecision::AllowOnce
            ) {
                Ok(())
            } else {
                Err(hya_bundle_sdk::PermissionError::Denied {
                    action,
                    resource,
                    feedback: outcome.feedback,
                }
                .into())
            }
        }
        _ => Err(ToolError::Other(
            "host returned an invalid permission outcome".into(),
        )),
    }
}

/// Fetch a bundle's effective configuration from the scoped catalog.
pub async fn bundle_config(context: &CallContext<'_>, bundle: &str) -> Result<Value, CallError> {
    let reply = context
        .host()
        .call(
            catalog_reader::BUNDLE_CONFIG,
            Packet::new(h::BundleConfigRequest {
                bundle: bundle.into(),
                field_mask: None,
            }),
        )
        .await?;
    Ok(decode_body(&reply, &reply.message.config)?.unwrap_or(Value::Null))
}

/// Filesystem and session data supplied with one authorized v3 tool item.
pub struct ToolContext<'a, 'host> {
    /// Scoped host RPC authority for the invocation.
    pub host: &'a CallContext<'host>,
    /// Working directory of the invocation.
    pub workdir: std::path::PathBuf,
    /// Project roots of the invocation.
    pub workspace_roots: Vec<std::path::PathBuf>,
    /// Session, when this tool was invoked in one.
    pub session: Option<hya_bundle_sdk::SessionId>,
    /// Cancellation tied to the invocation.
    pub cancel: tokio_util::sync::CancellationToken,
    #[cfg(feature = "test-support")]
    pub(crate) test: Option<&'a testing::TestToolContext>,
}

impl<'a, 'host> ToolContext<'a, 'host> {
    /// Decode host-supplied per-item context.
    pub fn new(
        host: &'a CallContext<'host>,
        item: &w::bundle::ToolBatchItem,
    ) -> Result<Self, CallError> {
        let context = item.context.as_ref().ok_or(STATUS_INVALID_ARGUMENT)?;
        let session = if context.session.is_empty() {
            None
        } else {
            Some(context.session.parse().map_err(
                |err: hya_bundle_sdk::ids::SessionIdParseError| {
                    error(STATUS_INVALID_ARGUMENT, err.to_string())
                },
            )?)
        };
        Ok(Self {
            host,
            workdir: decode_path(context.workdir.clone()),
            workspace_roots: context
                .workspace_roots
                .iter()
                .cloned()
                .map(decode_path)
                .collect(),
            session,
            cancel: host.cancellation().clone(),
            #[cfg(feature = "test-support")]
            test: None,
        })
    }

    /// Authorize an action against a resource with the invocation's authority.
    pub async fn permission(&self, action: Action, resource: Resource) -> Result<(), ToolError> {
        self.check_permission(action, resource, true).await
    }

    /// Evaluate a resource grant without opening an interaction for a
    /// recursively discovered file.
    pub async fn check_permission(
        &self,
        action: Action,
        resource: Resource,
        interactive: bool,
    ) -> Result<(), ToolError> {
        #[cfg(feature = "test-support")]
        if let Some(test) = self.test {
            test.script_permission(&action, &resource)?;
        }
        check_permission(self.host, action, resource, interactive).await
    }
}

/// Decode a path using the host's native path bytes on Unix.
pub fn decode_path(bytes: Vec<u8>) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    std::ffi::OsString::from_vec(bytes).into()
}

/// In-memory tool context fixtures shared by the native bundle contract suites.
#[cfg(feature = "test-support")]
pub mod testing {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use hya_bundle_sdk::SessionId;
    use hya_bundle_sdk::test_host::TestHost;
    use tokio_util::sync::CancellationToken;

    use super::*;

    /// A fixture permission decision for one action and resource pattern.
    #[derive(Clone)]
    pub struct Rule {
        action: Action,
        pattern: String,
        allowed: bool,
    }

    impl Rule {
        /// Allow matching requests.
        pub fn allow(action: Action, pattern: &str) -> Self {
            Self {
                action,
                pattern: pattern.into(),
                allowed: true,
            }
        }

        /// Reject matching requests.
        pub fn deny(action: Action, pattern: &str) -> Self {
            Self {
                action,
                pattern: pattern.into(),
                allowed: false,
            }
        }
    }

    /// A TestHost with a per-test permission policy.
    pub struct TestToolContext {
        /// Host used to script scoped native methods.
        pub host: TestHost,
        /// Working directory.
        pub workdir: PathBuf,
        /// Additional workspaces visible to this invocation.
        pub roots: Vec<PathBuf>,
        /// Session for existing session-isolation scenarios.
        pub session: Option<SessionId>,
        /// Cancellation for this invocation.
        pub cancel: CancellationToken,
        rules: Vec<Rule>,
        permission_requests: Mutex<Vec<(Action, String)>>,
    }

    impl TestToolContext {
        /// Create an isolated context with a default-deny tool policy.
        pub fn new(bundle: &str, workdir: PathBuf, rules: Vec<Rule>) -> Self {
            Self {
                host: TestHost::new(bundle),
                workdir,
                roots: Vec::new(),
                session: None,
                cancel: CancellationToken::new(),
                rules,
                permission_requests: Mutex::default(),
            }
        }

        /// Bind the fixture's filesystem and policy to one SDK call.
        pub fn bind<'a, 'host>(&'a self, host: &'a CallContext<'host>) -> ToolContext<'a, 'host> {
            ToolContext {
                host,
                workdir: self.workdir.clone(),
                workspace_roots: self.roots.clone(),
                session: self.session,
                cancel: self.cancel.clone(),
                test: Some(self),
            }
        }

        /// Take the action and resource spellings checked since the previous call.
        pub fn take_permission_requests(&self) -> Vec<(Action, String)> {
            std::mem::take(
                &mut *self
                    .permission_requests
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
        }

        pub(super) fn script_permission(
            &self,
            action: &Action,
            resource: &Resource,
        ) -> Result<(), ToolError> {
            let pattern = resource.pattern();
            let allowed = self
                .rules
                .iter()
                .rev()
                .find(|rule| rule.action == *action && glob_match(&rule.pattern, &pattern))
                .is_some_and(|rule| rule.allowed);
            self.permission_requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((action.clone(), pattern));
            let decision = if allowed {
                w::PermissionDecision::AllowOnce
            } else {
                w::PermissionDecision::Reject
            };
            self.host
                .script(
                    tool_host::APPLY_EFFECTS,
                    Ok(Packet::new(h::ApplyEffectsResponse {
                        completions: vec![h::EffectCompletion {
                            effect_id: 1,
                            outcome: Some(h::effect_completion::Outcome::Permission(
                                w::PermissionOutcome {
                                    decision: decision as i32,
                                    feedback: None,
                                },
                            )),
                        }],
                    })),
                )
                .map_err(|failure| ToolError::Other(failure.to_string()))
        }

        /// Retrieve this invocation's TestHost when a bundle needs to add file-operation replies.
        pub fn from_context<'a>(context: &ToolContext<'a, '_>) -> Option<&'a Self> {
            context.test
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn fixture_permissions_use_last_match_and_deny_unknown_requests()
        -> Result<(), ToolError> {
            let fixture = TestToolContext::new(
                "test/native-v3",
                PathBuf::from("."),
                vec![
                    Rule::allow(Action::Read, "*"),
                    Rule::deny(Action::Read, "private/*"),
                ],
            );
            let host = fixture.host.context();
            let ctx = fixture.bind(&host);
            let public = Resource::Path("public/file".into());
            ctx.permission(Action::Read, public.clone()).await?;
            assert!(matches!(
                ctx.permission(Action::Read, Resource::Path("private/file".into()))
                    .await,
                Err(ToolError::Permission(_))
            ));
            assert!(matches!(
                ctx.permission(Action::Edit, public).await,
                Err(ToolError::Permission(_))
            ));
            Ok(())
        }
    }
}
