use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::Json;
use openboard_api::codes;
use serde::Deserialize;
use serde_json::json;

use super::{
    client_key, host_port, is_json, own_cookie_name, read_code_request, session_cookie,
    session_cookie_header, signed_in_response, Action, ApiResult, AppError, Hit, Identity, Shared,
    SIGN_IN,
};
use crate::github_signin::{GithubSignIn, CHALLENGE_LIFETIME};
use crate::identity::{random_hex, session_lookup_hash, sha256_hex};
use crate::time::now_ms;

fn github<'a>(state: &'a Shared, headers: &HeaderMap) -> Option<&'a GithubSignIn> {
    let github = state.github_signin.as_ref()?;
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let expected = github.audience.strip_prefix("https://")?;
    (headers.get_all(header::HOST).iter().count() == 1 && host.eq_ignore_ascii_case(expected))
        .then_some(github)
}

fn unavailable() -> AppError {
    AppError::new(
        codes::NOT_FOUND,
        "GitHub sign-in is not enabled on this address",
    )
}

fn challenge_cookie_name(headers: &HeaderMap) -> ApiResult<String> {
    let port = host_port(headers).ok_or_else(unavailable)?;
    Ok(format!("__Host-openboard-github-{port}"))
}

pub(super) async fn enabled(State(state): State<Shared>, headers: HeaderMap) -> Response {
    Json(json!({ "enabled": github(&state, &headers).is_some() })).into_response()
}

pub(super) async fn start(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let github = github(&state, &headers).ok_or_else(unavailable)?;
    state.require_global(&identity.principal, Action::SignIn)?;
    if !is_json(&headers) {
        return Err(AppError::invalid("send the request as application/json"));
    }
    let limit = state
        .github_starts
        .hit(client_key(identity.client), state.limits.joins_per_minute);
    if let Hit::Limited { retry_after, .. } = limit {
        return Err(AppError::rate_limited(retry_after));
    }
    let browser = random_hex(32).map_err(|error| AppError::internal(&error))?;
    // The start URL contains only the digest of the browser's cookie.
    let nonce = sha256_hex(&browser);
    let url = format!("{}/start?nonce={nonce}", github.helper_url);
    let mut response = Json(json!({ "url": url })).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        session_cookie_header(
            &challenge_cookie_name(&headers)?,
            &browser,
            CHALLENGE_LIFETIME,
        )?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Deserialize)]
struct AssertionRequest {
    assertion: String,
}

pub(super) async fn redeem(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let github_config = github(&state, &headers).ok_or_else(unavailable)?;
    state.require_global(&identity.principal, Action::SignIn)?;
    let client = identity.client;
    let challenge = challenge_cookie_name(&headers)?;
    let session_name = own_cookie_name(&headers).ok_or_else(unavailable)?;
    let replaces = session_cookie(&headers, &session_name).and_then(session_lookup_hash);
    let request: AssertionRequest =
        match read_code_request(&state, &headers, body, "GitHub assertion").await {
            Ok(request) => request,
            Err(error) => return Err(state.join_failed(SIGN_IN, client, None, error).await),
        };
    let verified = session_cookie(&headers, &challenge)
        .and_then(|cookie| github_config.verify(&request.assertion, cookie, now_ms()));
    let signed_in = if let Some(verified) = verified {
        state
            .db(move |state| {
                let config = state
                    .github_signin
                    .as_ref()
                    .expect("sign-in configuration cannot change");
                state
                    .store
                    .github_login(&verified, &config.prelinks, client, replaces.as_deref())
            })
            .await?
    } else {
        None
    };
    let Some((secret, credential)) = signed_in else {
        return Err(state
            .join_failed(
                SIGN_IN,
                client,
                Some("unusable GitHub assertion"),
                AppError::unauthenticated(),
            )
            .await);
    };
    let mut response = signed_in_response(&state, &session_name, secret, credential, None)?;
    response.headers_mut().append(
        header::SET_COOKIE,
        session_cookie_header(&challenge, "", 0)?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}
