use hya_bundle_sdk::{
    CallContext, CallError, now_millis,
    status::{STATUS_FAILED_PRECONDITION, STATUS_INVALID_ARGUMENT, STATUS_PERMISSION_DENIED},
    wire::provider::{self as p, OAuthOperation, o_auth_step_response::Outcome},
};
use hya_provider_openai_core::{
    codec::abi::Auth,
    oauth_support::{json_str, missing, post, save, secret, text},
};
use url::Url;

mod pkce;

const AUTH_ORIGIN: &str = "https://auth.openai.com";
const AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
const RESOURCE: &str = "https://api.openai.com/v1";
const DYNAMIC_CLIENT: &str = "dynamic_agent_client";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

/// Pending loopback sign-in with ChatGPT.
pub struct ChatGptAuthFlow {
    redirect_uri: Url,
    client_id: Option<String>,
    verifier: String,
    nonce: String,
}

impl Auth for ChatGptAuthFlow {
    const HOST_REVISION: u32 = 2;

    fn registration() -> Option<p::OAuthRegistration> {
        Some(p::OAuthRegistration {
            oauth_type: "chatgpt-plan".into(),
            default_base_url: RESOURCE.into(),
            default_model: "gpt-6.2-sol".into(),
            supports_loopback: true,
            loopback_only: true,
            protocol_handle: 1,
            http_origins: vec![AUTH_ORIGIN.into()],
        })
    }

    async fn start(
        context: &CallContext<'_>,
        flow: u64,
        input: p::StartRequest,
    ) -> Result<(Option<Self>, Outcome), CallError> {
        match input.operation() {
            OAuthOperation::OauthOperationLogin => {
                let host_id = input.host_id.filter(|id| !id.is_empty()).ok_or_else(|| {
                    call_error(
                        STATUS_FAILED_PRECONDITION,
                        "This Hya host is too old for Sign in with ChatGPT (missing OAuth host ID)",
                    )
                })?;
                if !input.loopback {
                    return Err(STATUS_INVALID_ARGUMENT.into());
                }
                let uri = input.redirect_uri.ok_or(STATUS_INVALID_ARGUMENT)?;
                let mut redirect_uri = Url::parse(&uri).map_err(|_| STATUS_INVALID_ARGUMENT)?;
                if redirect_uri.host_str() == Some("localhost") {
                    redirect_uri
                        .set_host(Some("127.0.0.1"))
                        .map_err(|_| STATUS_INVALID_ARGUMENT)?;
                }
                if redirect_uri.scheme() != "http"
                    || redirect_uri.host_str() != Some("127.0.0.1")
                    || redirect_uri.path() != "/auth/callback"
                    || !redirect_uri.username().is_empty()
                    || redirect_uri.password().is_some()
                    || redirect_uri.query().is_some()
                    || redirect_uri.fragment().is_some()
                {
                    return Err(call_error(
                        STATUS_INVALID_ARGUMENT,
                        "Sign in with ChatGPT requires an HTTP loopback URI at /auth/callback",
                    ));
                }

                let state = pkce::generate_state()?;
                let nonce = pkce::generate_state()?;
                let (verifier, challenge) = pkce::generate_pkce_pair()?;
                let mut authorize =
                    Url::parse(AUTHORIZE_URL).map_err(|_| STATUS_INVALID_ARGUMENT)?;
                let mut query = authorize.query_pairs_mut();
                query.append_pair(
                    "client_id",
                    input.client_id.as_deref().unwrap_or(DYNAMIC_CLIENT),
                );
                if input.client_id.is_none() {
                    query.append_pair("agent_name_hint", "Hya");
                }
                query.extend_pairs([
                    ("ext_agent_host_id", host_id.as_str()),
                    ("response_type", "code"),
                    ("redirect_uri", redirect_uri.as_str()),
                    ("scope", SCOPE),
                    ("resource", RESOURCE),
                    ("state", &state),
                    ("nonce", &nonce),
                    ("code_challenge_method", "S256"),
                    ("code_challenge", &challenge),
                ]);
                drop(query);

                Ok((
                    Some(Self {
                        redirect_uri,
                        client_id: input.client_id,
                        verifier,
                        nonce,
                    }),
                    Outcome::Prompt(p::OAuthPrompt {
                        url: authorize.into(),
                        verification_code: None,
                        loopback: true,
                        callback_state: Some(state),
                    }),
                ))
            }
            OAuthOperation::OauthOperationRefresh => {
                let client_id = input
                    .client_id
                    .filter(|id| !id.is_empty() && id != DYNAMIC_CLIENT)
                    .ok_or_else(|| {
                        call_error(
                            STATUS_FAILED_PRECONDITION,
                            "The ChatGPT credential has no issued client ID. Sign in with ChatGPT again.",
                        )
                    })?;
                let token = input.credential_token.ok_or(STATUS_INVALID_ARGUMENT)?;
                let response = post(
                    context,
                    flow,
                    TOKEN_URL,
                    refresh_form(&client_id, token),
                    None,
                    &["access_token", "refresh_token", "id_token"],
                )
                .await?;
                Ok((
                    None,
                    save(context, flow, response, Some(token), Some(client_id)).await?,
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
        if input.redirect_params.contains_key("error") {
            return Err(call_error(
                STATUS_PERMISSION_DENIED,
                "ChatGPT authorization failed",
            ));
        }
        let code = input.redirect_token.ok_or(STATUS_INVALID_ARGUMENT)?;
        let issued_id = input.redirect_params.get("client_id").map(String::as_str);
        let client_id = match (self.client_id.as_deref(), issued_id) {
            (Some(saved), Some(issued)) if saved != issued => {
                return Err(call_error(
                    STATUS_INVALID_ARGUMENT,
                    "ChatGPT callback client ID does not match the pending sign-in",
                ));
            }
            (Some(saved), _) => saved,
            (None, Some(issued)) if !issued.is_empty() && issued != DYNAMIC_CLIENT => issued,
            (None, _) => {
                return Err(call_error(
                    STATUS_INVALID_ARGUMENT,
                    "ChatGPT registration is incomplete: callback missing an issued client ID",
                ));
            }
        };
        let mut response = post(
            context,
            input.flow,
            TOKEN_URL,
            self.exchange_form(client_id, code),
            None,
            &["access_token", "refresh_token", "id_token"],
        )
        .await?
        .success()?;
        if !json_str(&response.body, "scope").is_some_and(|scope| {
            scope
                .split_ascii_whitespace()
                .any(|item| item == PLAN_SCOPE)
        }) {
            return Err(call_error(
                STATUS_PERMISSION_DENIED,
                "ChatGPT plan usage was not granted. Sign in again and allow ChatGPT plan usage.",
            ));
        }

        let claims = &response.body["id_token_claims"];
        let audience = &claims["aud"];
        if !response.tokens.contains_key("id_token") {
            return Err(missing("id_token"));
        }
        if json_str(claims, "iss") != Some(AUTH_ORIGIN) {
            return Err(missing("ID token issuer"));
        }
        if audience.as_str() != Some(client_id)
            && !audience
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(client_id)))
        {
            return Err(missing("ID token audience"));
        }
        if !claims["exp"]
            .as_i64()
            .is_some_and(|exp| exp > now_millis() / 1000)
        {
            return Err(missing("unexpired ID token"));
        }
        if json_str(claims, "nonce") != Some(&self.nonce) {
            return Err(missing("matching ID token nonce"));
        }
        let subject = json_str(claims, "sub")
            .filter(|subject| !subject.is_empty())
            .ok_or_else(|| missing("ID token subject"))?;
        response.body["account_id"] = subject.into();

        // OpenID Connect Core 1.0 §3.1.3.7(6) allows TLS server validation in place
        // of signature verification for an ID token received directly from the token endpoint.
        save(
            context,
            input.flow,
            response,
            None,
            Some(client_id.to_owned()),
        )
        .await
    }
}

impl ChatGptAuthFlow {
    fn exchange_form(&self, client_id: &str, code: u64) -> Vec<p::FormField> {
        vec![
            text("grant_type", "authorization_code"),
            text("client_id", client_id),
            secret("code", code),
            text("code_verifier", &self.verifier),
            text("redirect_uri", self.redirect_uri.as_str()),
            text("resource", RESOURCE),
        ]
    }
}

fn refresh_form(client_id: &str, token: u64) -> Vec<p::FormField> {
    vec![
        text("grant_type", "refresh_token"),
        text("client_id", client_id),
        secret("refresh_token", token),
        text("resource", RESOURCE),
    ]
}

fn call_error(code: u32, message: &str) -> CallError {
    CallError {
        code,
        message: message.into(),
        detail: Vec::new(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
