//! The one place that turns what a request presents into a credential.

use std::net::IpAddr;

use axum::http::{header, HeaderMap};

use super::{
    bearer_token, client_key, own_cookie_name, session_cookie, ApiResult, AppError, AppState,
    RenewNote, Shared, SIGN_IN,
};
use crate::identity::{
    self, log_kinds, session_lookup_hash, token_lookup_hash, AuthOutcome, Credential,
};
use crate::limits::Hit;
use crate::signin;
use crate::time::now_ms;

pub(super) trait Authenticator {
    type Proven;

    async fn authenticate(self, state: &Shared) -> ApiResult<Self::Proven>;
}

/// The credential of a request and, for a browser session, its anti-CSRF token.
type Authenticated = (Credential, Option<String>);

/// Authenticates a request by its `Authorization` header or, only when it
/// has none, by the session cookie: an unusable header never falls back to
/// the cookie. Every failure is the same `401`, except that a client address
/// with too many failures is told to slow down.
pub(super) async fn request(
    state: &Shared,
    headers: &HeaderMap,
    client: Option<IpAddr>,
    probe: bool,
    renewing: bool,
    note: &mut Option<RenewNote>,
) -> ApiResult<Authenticated> {
    if headers.contains_key(header::AUTHORIZATION) {
        let token = BearerToken {
            headers,
            client,
            renewing,
            note,
        };
        token.authenticate(state).await
    } else {
        let session = SessionCookie {
            headers,
            client,
            probe,
            renewing,
        };
        session.authenticate(state).await
    }
}

pub(super) struct BearerToken<'a> {
    headers: &'a HeaderMap,
    client: Option<IpAddr>,
    renewing: bool,
    note: &'a mut Option<RenewNote>,
}

impl Authenticator for BearerToken<'_> {
    type Proven = Authenticated;

    async fn authenticate(self, state: &Shared) -> ApiResult<Authenticated> {
        let Self {
            headers,
            client,
            renewing,
            note,
        } = self;
        // Text that cannot be a token is refused without a lookup. A
        // credential is found by its digest, never by comparing secrets.
        let presented = bearer_token(headers);
        let lookup = presented.and_then(token_lookup_hash);
        let hash = lookup.as_ref().map(|lookup| lookup.hash.clone());
        let outcome = match look_up(state, lookup, renewing).await? {
            Some(AuthOutcome::Valid(credential) | AuthOutcome::Expired(credential))
                if credential.renewable_at(now_ms()) =>
            {
                let expired = now_ms() >= credential.expires_ms;
                *note = hash.map(RenewNote::IfDue);
                Some(if expired && !renewing {
                    AuthOutcome::Expired(credential)
                } else {
                    AuthOutcome::Valid(credential)
                })
            }
            Some(AuthOutcome::Previous(credential, current)) => Some(if renewing {
                *note = Some(RenewNote::Repeating(current));
                AuthOutcome::Valid(credential)
            } else {
                *note = Some(RenewNote::Due);
                AuthOutcome::RefusedOnly(credential)
            }),
            other => other,
        };
        let (reason, known) = match outcome {
            // Stays ahead of the failure limiter, or a limited address replays unpunished.
            Some(AuthOutcome::Replaced(credential, replaced_ms)) => {
                replaced_used(state, &credential, replaced_ms, client).await?;
                ("replaced token", Some(credential))
            }
            Some(AuthOutcome::RefusedOnly(credential) | AuthOutcome::Previous(credential, _)) => {
                ("replaced token", Some(credential))
            }
            Some(AuthOutcome::Valid(credential)) => {
                within_request_limit(state, &credential, client).await?;
                return Ok((credential, None));
            }
            Some(AuthOutcome::Expired(credential)) => ("expired token", Some(credential)),
            Some(AuthOutcome::Revoked(credential)) => ("revoked token", Some(credential)),
            Some(AuthOutcome::OtherBoard(credential)) => ("token for another board", credential),
            Some(AuthOutcome::Unknown) => ("unknown token", None),
            None if presented.is_some() => ("malformed token", None),
            None => ("no token", None),
        };
        Err(refuse(state, reason, known.as_ref(), client).await)
    }
}

/// `probe` is true for `GET /v1/web/session` and for nothing else. The web
/// UI asks that route who is signed in every time the page loads, and when
/// nobody is, the request carries no credential at all. Such a request gets
/// the same `401` as any other, but it is not counted as a failed
/// authentication and not logged; otherwise people behind one address would
/// use up each other's budget by opening the sign-in page. It looks nothing
/// up and its answer never varies, so it cannot be used to learn anything.
pub(super) struct SessionCookie<'a> {
    headers: &'a HeaderMap,
    client: Option<IpAddr>,
    probe: bool,
    renewing: bool,
}

impl Authenticator for SessionCookie<'_> {
    type Proven = Authenticated;

    async fn authenticate(self, state: &Shared) -> ApiResult<Authenticated> {
        let Self {
            headers,
            client,
            probe,
            renewing,
        } = self;
        let own_cookie = own_cookie_name(headers);
        let presented = own_cookie
            .as_deref()
            .and_then(|own| session_cookie(headers, own));
        // A session and a token have different shapes, so a token in the
        // cookie is malformed.
        let lookup = presented
            .and_then(session_lookup_hash)
            .map(|hash| identity::Lookup {
                hash,
                audience: None,
            });
        if probe && presented.is_none() {
            return Err(AppError::unauthenticated());
        }
        let (reason, known) = match look_up(state, lookup, renewing).await? {
            Some(AuthOutcome::Replaced(credential, replaced_ms)) => {
                replaced_used(state, &credential, replaced_ms, client).await?;
                ("replaced token", Some(credential))
            }
            Some(AuthOutcome::RefusedOnly(credential) | AuthOutcome::Previous(credential, _)) => {
                ("replaced token", Some(credential))
            }
            Some(AuthOutcome::Valid(credential)) => {
                within_request_limit(state, &credential, client).await?;
                return Ok((credential, presented.map(identity::csrf_token)));
            }
            Some(AuthOutcome::Expired(credential)) => ("expired session", Some(credential)),
            Some(AuthOutcome::Revoked(credential)) => ("revoked session", Some(credential)),
            Some(AuthOutcome::OtherBoard(credential)) => ("token for another board", credential),
            Some(AuthOutcome::Unknown) => ("unknown session", None),
            None if presented.is_some() => ("malformed session", None),
            None => ("no token", None),
        };
        Err(refuse(state, reason, known.as_ref(), client).await)
    }
}

/// A provider's signed assertion, which becomes a new browser session.
pub(super) struct SignInAssertion {
    pub assertion: String,
    pub audience: String,
    /// The value of the browser's challenge cookie.
    pub challenge: Option<String>,
    /// The digest of the session the new one takes the place of.
    pub replaces: Option<String>,
    pub client: Option<IpAddr>,
}

impl Authenticator for SignInAssertion {
    type Proven = (String, Credential);

    async fn authenticate(self, state: &Shared) -> ApiResult<Self::Proven> {
        let client = self.client;
        let signed_in = state
            .db(move |state| {
                let Some(name) = signin::claimed_provider(&self.assertion) else {
                    return Ok(None);
                };
                let Some(provider) = state.store.signin_provider(&name)? else {
                    return Ok(None);
                };
                let verified = self.challenge.as_deref().and_then(|cookie| {
                    provider.verify(&self.assertion, &self.audience, cookie, now_ms())
                });
                match verified {
                    Some(verified) => {
                        state
                            .store
                            .provider_login(&verified, client, self.replaces.as_deref())
                    }
                    None => Ok(None),
                }
            })
            .await?;
        match signed_in {
            Some(signed_in) => Ok(signed_in),
            None => Err(state
                .join_failed(
                    SIGN_IN,
                    client,
                    Some("unusable sign-in assertion"),
                    AppError::unauthenticated(),
                )
                .await),
        }
    }
}

async fn look_up(
    state: &Shared,
    lookup: Option<identity::Lookup>,
    renewing: bool,
) -> ApiResult<Option<AuthOutcome>> {
    let Some(lookup) = lookup else {
        return Ok(None);
    };
    let outcome = state
        .db(move |state| {
            state
                .store
                .authenticate(&lookup, state.limits.last_used_interval, renewing)
        })
        .await?;
    Ok(Some(outcome))
}

async fn replaced_used(
    state: &Shared,
    credential: &Credential,
    replaced_ms: i64,
    client: Option<IpAddr>,
) -> ApiResult<()> {
    let id = credential.id.clone();
    state
        .db(move |state| state.store.replaced_secret_used(&id, replaced_ms, client))
        .await?;
    Ok(())
}

async fn within_request_limit(
    state: &Shared,
    credential: &Credential,
    client: Option<IpAddr>,
) -> ApiResult<()> {
    let limit = state.limits.requests_per_minute;
    match state.requests.hit(credential.id.clone(), limit) {
        Hit::Allowed => Ok(()),
        Hit::Limited { retry_after, first } => {
            if first {
                state
                    .log(
                        log_kinds::RATE_LIMITED,
                        Some(credential),
                        client,
                        Some("requests"),
                    )
                    .await;
            }
            Err(AppError::rate_limited(retry_after))
        }
    }
}

/// Counts and logs a failed authentication and returns the answer to it.
async fn refuse(
    state: &std::sync::Arc<AppState>,
    reason: &'static str,
    known: Option<&Credential>,
    client: Option<IpAddr>,
) -> AppError {
    let limit = state.limits.auth_failures_per_minute;
    match state.auth_failures.hit(client_key(client), limit) {
        Hit::Allowed => {
            state
                .log_failure(log_kinds::AUTH_FAILED, known, client, reason)
                .await;
            AppError::unauthenticated()
        }
        Hit::Limited { retry_after, first } => {
            if first {
                state
                    .log_capped(
                        log_kinds::RATE_LIMITED,
                        None,
                        client,
                        "failed authentication",
                    )
                    .await;
            }
            AppError::rate_limited(retry_after)
        }
    }
}
