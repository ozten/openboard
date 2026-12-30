use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::Json;
use openboard_api::codes;
use openboard_api::web::{
    SignInAssertionRequest, SignInProvider, SignInProviders, SignInStart, SignInStarted,
};

use super::authenticate::{Authenticator, SignInAssertion};
use super::{
    client_key, host_port, is_json, own_cookie_name, read_code_request, session_cookie,
    session_cookie_header, signed_in_response, Action, ApiResult, AppError, Hit, Identity, Shared,
    SIGN_IN,
};
use crate::identity::{random_hex, session_lookup_hash, sha256_hex};
use crate::signin::CHALLENGE_LIFETIME;
use crate::Mode;

/// The board's origin, when the request is addressed to it.
fn audience<'a>(state: &'a Shared, headers: &HeaderMap) -> Option<&'a str> {
    if state.mode == Mode::Local {
        return None;
    }
    let audience = state.signin_audience.as_deref()?;
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let expected = audience.strip_prefix("https://")?;
    (headers.get_all(header::HOST).iter().count() == 1 && host.eq_ignore_ascii_case(expected))
        .then_some(audience)
}

fn unavailable() -> AppError {
    AppError::new(codes::NOT_FOUND, "sign-in is not enabled on this address")
}

fn challenge_cookie_name(headers: &HeaderMap) -> ApiResult<String> {
    let port = host_port(headers).ok_or_else(unavailable)?;
    Ok(format!("__Host-openboard-signin-{port}"))
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) async fn list(State(state): State<Shared>, headers: HeaderMap) -> ApiResult<Response> {
    let providers = if audience(&state, &headers).is_some() {
        state.db(|state| state.store.signin_providers()).await?
    } else {
        Vec::new()
    };
    let providers = providers
        .into_iter()
        .map(|provider| SignInProvider {
            name: provider.name,
            label: provider.label,
        })
        .collect();
    Ok(Json(SignInProviders { providers }).into_response())
}

pub(super) async fn start(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    audience(&state, &headers).ok_or_else(unavailable)?;
    state.require_global(&identity.principal, Action::SignIn)?;
    if !is_json(&headers) {
        return Err(AppError::invalid("send the request as application/json"));
    }
    let limit = state
        .signin_starts
        .hit(client_key(identity.client), state.limits.joins_per_minute);
    if let Hit::Limited { retry_after, .. } = limit {
        return Err(AppError::rate_limited(retry_after));
    }
    let request: SignInStart = read_code_request(&state, &headers, body, "sign-in request").await?;
    let provider = state
        .db(move |state| state.store.signin_provider(&request.provider))
        .await?
        .ok_or_else(|| AppError::new(codes::NOT_FOUND, "no such sign-in provider"))?;
    let browser = random_hex(32).map_err(|error| AppError::internal(&error))?;
    // The start URL contains only the digest of the browser's cookie.
    let nonce = sha256_hex(&browser);
    let url = format!("{}/start?nonce={nonce}", provider.helper_url);
    let mut response = Json(SignInStarted { url }).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        session_cookie_header(
            &challenge_cookie_name(&headers)?,
            &browser,
            CHALLENGE_LIFETIME,
        )?,
    );
    Ok(no_store(response))
}

pub(super) async fn redeem(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let audience = audience(&state, &headers)
        .ok_or_else(unavailable)?
        .to_owned();
    state.require_global(&identity.principal, Action::SignIn)?;
    let client = identity.client;
    let challenge = challenge_cookie_name(&headers)?;
    let session_name = own_cookie_name(&headers).ok_or_else(unavailable)?;
    let request: SignInAssertionRequest =
        match read_code_request(&state, &headers, body, "sign-in assertion").await {
            Ok(request) => request,
            Err(error) => return Err(state.join_failed(SIGN_IN, client, None, error).await),
        };
    let presented = SignInAssertion {
        assertion: request.assertion,
        audience,
        challenge: session_cookie(&headers, &challenge).map(str::to_owned),
        replaces: session_cookie(&headers, &session_name).and_then(session_lookup_hash),
        client,
    };
    let (secret, credential) = presented.authenticate(&state).await?;
    let mut response = signed_in_response(&state, &session_name, secret, credential, None)?;
    response.headers_mut().append(
        header::SET_COOKIE,
        session_cookie_header(&challenge, "", 0)?,
    );
    Ok(no_store(response))
}
