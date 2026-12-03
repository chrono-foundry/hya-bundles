//! Codex OAuth over the host-owned control plane.
use std::collections::BTreeMap;

use hya_bundle_sdk::wire::provider::{self as p, OAuthOperation, o_auth_step_response::Outcome};
use hya_bundle_sdk::{CallContext, CallError, status::STATUS_INVALID_ARGUMENT};
use hya_provider_openai_core::{
    codec::abi::Auth,
    oauth_support::{json_str, missing, post, save, secret, text},
};
use serde_json::json;

use pkce::{generate_pkce_pair, generate_state};
mod pkce;

const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// Codex OAuth issuer (`auth.openai.com`).
const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
/// Official device-auth API base (Codex CLI uses `{issuer}/api/accounts`).
const DEVICE_API_BASE: &str = "https://auth.openai.com/api/accounts";
const SCOPE: &str = "openid profile email offline_access";

/// Codex CLI: `{issuer}/api/accounts/deviceauth/usercode`.
#[must_use]
fn device_code_url() -> String {
    format!("{DEVICE_API_BASE}/deviceauth/usercode")
}

/// Codex CLI: `{issuer}/api/accounts/deviceauth/token`.
#[must_use]
fn device_token_url() -> String {
    format!("{DEVICE_API_BASE}/deviceauth/token")
}

/// Codex CLI: `{issuer}/deviceauth/callback`.
#[must_use]
fn device_redirect_uri() -> String {
    format!("{ISSUER}/deviceauth/callback")
}

/// Codex CLI: `{issuer}/codex/device`.
#[must_use]
fn device_verification_url() -> String {
    format!("{ISSUER}/codex/device")
}

/// Pending Codex login, awaiting the host's prompt or poll.
pub struct CodexAuthFlow(State);

enum State {
    Loopback {
        redirect_uri: String,
        verifier: String,
    },
    Device {
        id: String,
        code: String,
        interval: u64,
    },
}

impl Auth for CodexAuthFlow {
    fn registration() -> Option<p::OAuthRegistration> {
        Some(p::OAuthRegistration {
            oauth_type: "openai-codex".into(),
            default_base_url: "https://chatgpt.com/backend-api/codex".into(),
            default_model: "gpt-5.3-codex".into(),
            supports_loopback: true,
            protocol_handle: 2,
            http_origins: vec![ISSUER.into()],
            ..Default::default()
        })
    }

    async fn start(
        context: &CallContext<'_>,
        flow: u64,
        input: p::StartRequest,
    ) -> Result<(Option<Self>, Outcome), CallError> {
        match input.operation() {
            OAuthOperation::OauthOperationRefresh => {
                let token = input.credential_token.ok_or(STATUS_INVALID_ARGUMENT)?;
                let response = post(
                    context,
                    flow,
                    TOKEN_URL,
                    vec![
                        text("grant_type", "refresh_token"),
                        secret("refresh_token", token),
                        text("client_id", CLIENT_ID),
                    ],
                    None,
                    &[],
                )
                .await?;
                Ok((None, save(context, flow, response, Some(token)).await?))
            }
            OAuthOperation::OauthOperationLogin if input.loopback => {
                let redirect_uri = input.redirect_uri.ok_or(STATUS_INVALID_ARGUMENT)?;
                let state = generate_state()?;
                let (verifier, challenge) = generate_pkce_pair()?;
                let prompt = p::OAuthPrompt {
                    url: build_authorize_url(&redirect_uri, &state, &challenge),
                    loopback: true,
                    callback_state: Some(state),
                    verification_code: None,
                };
                Ok((
                    Some(Self(State::Loopback {
                        redirect_uri,
                        verifier,
                    })),
                    Outcome::Prompt(prompt),
                ))
            }
            OAuthOperation::OauthOperationLogin => {
                let response = post(
                    context,
                    flow,
                    &device_code_url(),
                    Vec::new(),
                    Some(json!({"client_id": CLIENT_ID})),
                    &[],
                )
                .await?
                .success()?;
                let (id, code, interval) = parse_device_usercode_response(&response.body)?;
                Ok((
                    Some(Self(State::Device {
                        id,
                        code: code.clone(),
                        interval,
                    })),
                    Outcome::Prompt(p::OAuthPrompt {
                        url: device_verification_url(),
                        verification_code: Some(code),
                        ..Default::default()
                    }),
                ))
            }
            _ => Err(STATUS_INVALID_ARGUMENT.into()),
        }
    }

    async fn advance(
        &mut self,
        context: &CallContext<'_>,
        input: p::AdvanceRequest,
    ) -> Result<Outcome, CallError> {
        let (redirect, code, verifier) = match &self.0 {
            State::Loopback {
                redirect_uri,
                verifier,
            } => (
                redirect_uri.clone(),
                input.redirect_token.ok_or(STATUS_INVALID_ARGUMENT)?,
                text("code_verifier", verifier),
            ),
            State::Device { id, code, interval } => {
                let response = post(
                    context,
                    input.flow,
                    &device_token_url(),
                    Vec::new(),
                    Some(json!({"device_auth_id": id, "user_code": code})),
                    &["authorization_code", "code_verifier"],
                )
                .await?;
                if matches!(response.status, 403 | 404) {
                    let error = response
                        .body
                        .pointer("/error/code")
                        .and_then(serde_json::Value::as_str)
                        .or_else(|| json_str(&response.body, "error"));
                    if !matches!(
                        error,
                        Some("access_denied" | "authorization_denied" | "deviceauth_denied")
                    ) {
                        return Ok(Outcome::PollAfterMillis(interval.saturating_mul(1000)));
                    }
                }
                let response = response.success()?;
                let (code, verifier) = parse_device_token_success(&response.tokens)?;
                (
                    device_redirect_uri(),
                    code,
                    secret("code_verifier", verifier),
                )
            }
        };
        let response = post(
            context,
            input.flow,
            TOKEN_URL,
            vec![
                text("grant_type", "authorization_code"),
                secret("code", code),
                text("redirect_uri", &redirect),
                text("client_id", CLIENT_ID),
                verifier,
            ],
            None,
            &[],
        )
        .await?;
        save(context, input.flow, response, None).await
    }
}

fn build_authorize_url(redirect_uri: &str, state: &str, code_challenge: &str) -> String {
    format!(
        "{AUTHORIZE_URL}?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        urlencoding(CLIENT_ID),
        urlencoding(redirect_uri),
        urlencoding(SCOPE),
        urlencoding(code_challenge),
        urlencoding(state),
    )
}

/// Parse Codex device `interval` which is a JSON string (`"5"`), not an int.
fn parse_interval(payload: &serde_json::Value) -> Option<u64> {
    if let Some(n) = payload.get("interval").and_then(|v| v.as_u64()) {
        return Some(n);
    }
    payload
        .get("interval")
        .and_then(|v| v.as_str())
        .and_then(|s| s.trim().parse().ok())
}

fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn parse_device_usercode_response(
    payload: &serde_json::Value,
) -> Result<(String, String, u64), CallError> {
    let device_auth_id = json_str(payload, "device_auth_id")
        .ok_or_else(|| missing("device_auth_id"))?
        .to_string();
    let user_code = json_str(payload, "user_code")
        .or_else(|| json_str(payload, "usercode"))
        .ok_or_else(|| missing("user_code"))?
        .to_string();
    let interval = parse_interval(payload).unwrap_or(5).max(1);
    Ok((device_auth_id, user_code, interval))
}

fn parse_device_token_success(tokens: &BTreeMap<String, u64>) -> Result<(u64, u64), CallError> {
    Ok((
        *tokens
            .get("authorization_code")
            .ok_or_else(|| missing("authorization_code"))?,
        *tokens
            .get("code_verifier")
            .ok_or_else(|| missing("code_verifier"))?,
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn authorize_url_contains_pkce_fields() {
        let url = build_authorize_url(
            "http://localhost:1455/auth/callback",
            "state123",
            "challenge456",
        );
        assert!(url.contains("code_challenge=challenge456"));
        assert!(url.contains("state=state123"));
        assert!(url.contains("client_id=app_EMoamEEZ73f0CkXaXp7hrann"));
        assert!(url.contains("code_challenge_method=S256"));
    }

    #[test]
    fn parses_codex_device_usercode_json_shape() {
        // Live shape from auth.openai.com (interval is a string).
        let payload = serde_json::json!({
            "device_auth_id": "deviceauth_abc",
            "user_code": "ABCD-EFGH",
            "interval": "5",
            "expires_at": "2026-07-22T10:32:41.091782+00:00"
        });
        let (id, code, interval) = parse_device_usercode_response(&payload).unwrap();
        assert_eq!(id, "deviceauth_abc");
        assert_eq!(code, "ABCD-EFGH");
        assert_eq!(interval, 5);
        // Must not look for RFC 8628 device_code / verification_uri.
        assert!(payload.get("device_code").is_none());
        assert!(payload.get("verification_uri").is_none());
    }

    #[test]
    fn parses_codex_device_token_success_with_server_pkce() {
        let (code, verifier) = parse_device_token_success(
            &[
                ("authorization_code".into(), 21),
                ("code_verifier".into(), 22),
            ]
            .into(),
        )
        .unwrap();
        assert_eq!(code, 21);
        assert_eq!(verifier, 22);
    }

    #[test]
    fn verification_url_matches_codex_cli() {
        assert_eq!(device_verification_url(), format!("{ISSUER}/codex/device"));
        assert_eq!(
            device_redirect_uri(),
            format!("{ISSUER}/deviceauth/callback")
        );
        assert_eq!(DEVICE_API_BASE, format!("{ISSUER}/api/accounts"));
        assert_eq!(
            device_code_url(),
            format!("{DEVICE_API_BASE}/deviceauth/usercode")
        );
        assert_eq!(
            device_token_url(),
            format!("{DEVICE_API_BASE}/deviceauth/token")
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod flow_tests {
    use super::*;
    use hya_bundle_sdk::{
        BundleAuthor, Packet, dispatch::provider::oauth::Handler, test_host::TestHost,
    };

    mod auth_host {
        include!("../../core/tests/support/auth_host.rs");
    }

    fn login(loopback: bool) -> p::StartRequest {
        p::StartRequest {
            handle: u64::MAX,
            operation: OAuthOperation::OauthOperationLogin as i32,
            loopback,
            redirect_uri: loopback.then(|| "http://localhost:1455/auth/callback".into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn parses_token_response_and_account_id() {
        let host = TestHost::new("hya/provider-openai");
        auth_host::post(
            &host,
            200,
            json!({"expires_in":3600, "chatgpt_account_id":"acct-99"}),
            &[("access_token", 44), ("id_token", 46)],
        );
        auth_host::receipt(&host, Some("acct-99"));
        let (_, outcome) = CodexAuthFlow::start(
            &host.context(),
            4,
            p::StartRequest {
                operation: OAuthOperation::OauthOperationRefresh as i32,
                credential_token: Some(43),
                ..login(false)
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(outcome, Outcome::Credential(receipt) if receipt.account_id.as_deref() == Some("acct-99"))
        );
    }

    #[tokio::test]
    async fn loopback_uses_the_host_callback_token() {
        let host = TestHost::new("hya/provider-openai");
        let bundle = crate::Bundle::new();
        let context = host.context();
        let reply = bundle
            .start(&context, Packet::new(login(true)))
            .await
            .unwrap()
            .message;
        let Some(Outcome::Prompt(prompt)) = reply.outcome else {
            panic!("expected loopback prompt");
        };
        assert!(prompt.loopback);
        let state = prompt.callback_state.unwrap();
        assert!(prompt.url.contains(&format!("state={state}")));
        assert!(
            prompt
                .url
                .contains("redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback")
        );
        auth_host::post(
            &host,
            200,
            json!({"expires_in": 3600}),
            &[("access_token", 44), ("refresh_token", 45)],
        );
        auth_host::receipt(&host, None);
        let response = bundle
            .advance(
                &context,
                Packet::new(p::AdvanceRequest {
                    flow: reply.flow,
                    redirect_token: Some(28),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .message;
        assert!(matches!(response.outcome, Some(Outcome::Credential(_))));
    }

    #[tokio::test]
    async fn releasing_loopback_cancels_the_pending_exchange() {
        let host = TestHost::new("hya/provider-openai");
        let bundle = crate::Bundle::new();
        let context = host.context();
        let flow = bundle
            .start(&context, Packet::new(login(true)))
            .await
            .unwrap()
            .message
            .flow;
        bundle
            .release(&context, Packet::new(p::ReleaseRequest { flow }))
            .await
            .unwrap();
        let error = bundle
            .advance(
                &context,
                Packet::new(p::AdvanceRequest {
                    flow,
                    redirect_token: Some(28),
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, hya_bundle_sdk::status::STATUS_NOT_FOUND);
    }

    #[tokio::test]
    async fn codex_refresh_refuses_another_auth_handle_without_network_call() {
        let host = TestHost::new("hya/provider-openai");
        let bundle = crate::Bundle::new();
        let error = bundle
            .start(
                &host.context(),
                Packet::new(p::StartRequest {
                    handle: 1,
                    operation: OAuthOperation::OauthOperationRefresh as i32,
                    credential_token: Some(22),
                    ..login(false)
                }),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, hya_bundle_sdk::status::STATUS_NOT_FOUND);
    }

    #[tokio::test]
    async fn codex_refresh_bounds_and_sanitizes_upstream_errors() {
        let host = TestHost::new("hya/provider-openai");
        auth_host::post(
            &host,
            500,
            json!({
                "error":"server_error", "error_description":"X".repeat(500), "request":"secret-body-echo",
            }),
            &[],
        );
        let result = CodexAuthFlow::start(
            &host.context(),
            4,
            p::StartRequest {
                operation: OAuthOperation::OauthOperationRefresh as i32,
                credential_token: Some(43),
                ..login(false)
            },
        )
        .await;
        let message = result.err().unwrap().to_string();
        assert!(message.contains("server_error"));
        assert!(!message.contains("secret-body-echo"));
        assert!(message.len() < 240);
    }
}
