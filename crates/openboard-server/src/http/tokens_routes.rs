//! `/v1/tokens`: derived tokens (A9, A10). A token minted from the caller's
//! own credential for one board, with a scope its access is intersected with
//! at every request, an expiry no later than its parent's, and its own
//! credential ID to revoke.

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use openboard_api::tokens::{
    Agent, AgentList, NewToken, TokenInfo, TokenList, TokenMinted, DEFAULT_TOKEN_TTL_SECS,
    MAX_SCOPE_ENTRIES, MAX_TOKEN_TTL_SECS, MIN_RENEWABLE_TTL_SECS,
};
use openboard_api::{codes, ActorKind};

use super::grants_routes::{network_credential, no_grants_here};
use super::{bad_path, bearer_token, read_json, ApiResult, AppError, Caller, Identity, Shared};
use crate::authz::Action;
use crate::grants::Ceiling;
use crate::identity::{log_kinds, token_lookup_hash, Credential, Derivation, MAX_TOKEN_DEPTH};
use crate::names;
use crate::store::Renewal;
use crate::Mode;

fn invalid(message: impl Into<String>) -> AppError {
    AppError::invalid(message).next("see `openboard agent token --help`")
}

fn info(credential: &Credential, board: String, scope: &str) -> TokenInfo {
    TokenInfo {
        credential: credential.info(),
        board,
        can: scope.split_whitespace().map(str::to_owned).collect(),
    }
}

/// The credential behind the request: derived tokens exist on network
/// boards only.
pub(super) fn credential_of(identity: &Identity) -> ApiResult<Credential> {
    identity.credential.clone().ok_or_else(|| {
        AppError::invalid("a local board has no tokens: everyone on it can do everything")
            .next("derived tokens are for network boards")
    })
}

/// Parses and normalizes a scope: each entry `pattern=verbs`, written back
/// in the board's own spelling.
pub(super) fn parse_scope(entries: &[String]) -> ApiResult<Vec<String>> {
    if entries.is_empty() {
        return Err(invalid(
            "a derived token needs a scope: one or more pattern=verbs entries",
        ));
    }
    if entries.len() > MAX_SCOPE_ENTRIES {
        return Err(invalid(format!(
            "a scope has at most {MAX_SCOPE_ENTRIES} entries"
        )));
    }
    entries
        .iter()
        .map(|raw| {
            let (pattern, verbs) = Ceiling::parse_entry(raw, names::validate_channel)
                .map_err(|error| invalid(format!("{raw}: {error}")))?;
            Ok(format!("{pattern}={verbs}"))
        })
        .collect()
}

/// `POST /v1/tokens`.
pub(super) async fn mint(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<(StatusCode, Json<TokenMinted>)> {
    state.require_global(&identity.principal, Action::Session)?;
    let parent = credential_of(&identity)?;
    let request: NewToken = read_json(&headers, body, "token", || {
        AppError::invalid("the request body is too large for a token")
            .status(StatusCode::PAYLOAD_TOO_LARGE)
    })?;
    names::validate_board(&request.board).map_err(invalid)?;
    let scope = parse_scope(&request.can)?;
    if let Some(profile) = &request.profile {
        names::validate_profile(profile).map_err(invalid)?;
        if parent
            .profile
            .as_ref()
            .is_some_and(|bound| bound != profile)
        {
            return Err(AppError::new(
                codes::DERIVED_TOKEN,
                "this token is bound to another profile, and so is every token minted from it",
            ));
        }
    }
    if let Some(machine) = &request.machine {
        names::validate_machine(machine).map_err(invalid)?;
    }
    // A person's token is for an agent, and an agent has a name: the
    // profile. A token derived from it keeps that name.
    if parent.kind == ActorKind::Person && parent.profile.is_none() {
        if parent.derived() {
            return Err(AppError::new(
                codes::DERIVED_TOKEN,
                "sign in to connect a named agent; an unnamed token cannot connect one",
            ));
        }
        if request.profile.is_none() {
            return Err(invalid(
                "a token you derive is for one of your agents: name it with `profile`",
            ));
        }
    }
    // An agent a person connects outlives their login, so the operator sets
    // how long it may last.
    let max_ttl_secs = if parent.kind == ActorKind::Person && !parent.derived() {
        state
            .db(|state| state.store.people_settings())
            .await?
            .agent_max_ttl_secs
    } else {
        MAX_TOKEN_TTL_SECS
    };
    let ttl_secs = match request.ttl_secs {
        None => DEFAULT_TOKEN_TTL_SECS.min(max_ttl_secs),
        Some(0) => return Err(invalid("ttl_secs must be more than zero")),
        Some(secs) if secs > max_ttl_secs => {
            return Err(invalid(format!(
                "this token may last at most {max_ttl_secs} seconds ({:.1} days)",
                max_ttl_secs as f64 / 86_400.0
            )))
        }
        Some(secs) => secs,
    };
    if let Some(renew_secs) = request.renew_secs {
        if parent.kind != ActorKind::Person || parent.derived() {
            return Err(invalid(
                "only a token a person's own login mints can be renewable",
            ));
        }
        if renew_secs == 0 {
            return Err(invalid("renew_secs must be more than zero"));
        }
        if renew_secs > max_ttl_secs {
            return Err(invalid(format!(
                "renew_secs may be at most {max_ttl_secs} seconds ({:.1} days)",
                max_ttl_secs as f64 / 86_400.0
            )));
        }
        if ttl_secs < MIN_RENEWABLE_TTL_SECS {
            return Err(invalid(format!(
                "a renewable token's lifetime is at least {MIN_RENEWABLE_TTL_SECS} seconds"
            )));
        }
        if renew_secs <= ttl_secs {
            return Err(invalid(format!(
                "renew_secs must be more than the token's lifetime, {ttl_secs} seconds"
            )));
        }
    }
    let manifest = match &request.manifest {
        None => None,
        Some(manifest) => {
            if parent.kind != ActorKind::Person || parent.derived() {
                return Err(invalid(
                    "only a token a person's own login mints can carry a manifest",
                ));
            }
            Some(crate::manifest::encode(manifest).map_err(AppError::invalid)?)
        }
    };
    let renew_ms = request
        .renew_secs
        .map(|secs| i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX));
    let client = identity.client;
    let board = request.board.clone();
    let profile = request.profile.clone();
    let machine = request.machine.clone();
    let stored_scope = scope.clone();
    let minted = state
        .db(move |state| {
            state.store.derive_token(
                &parent,
                &Derivation {
                    board: &board,
                    scope: &stored_scope,
                    ttl_ms: i64::try_from(ttl_secs * 1000).unwrap_or(i64::MAX),
                    renew_ms,
                    profile: profile.as_deref(),
                    machine: machine.as_deref(),
                    manifest: manifest.as_deref(),
                },
                client,
            )
        })
        .await?;
    let Some((token, credential)) = minted else {
        return Err(AppError::new(
            codes::DERIVED_TOKEN,
            format!("tokens derive at most {MAX_TOKEN_DEPTH} deep"),
        )
        .next("mint from a token higher up the chain"));
    };
    Ok((
        StatusCode::CREATED,
        Json(TokenMinted {
            token,
            info: info(&credential, request.board, &scope.join(" ")),
        }),
    ))
}

/// `GET /v1/tokens`: the live derived tokens the caller may revoke.
pub(super) async fn list(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
) -> ApiResult<Json<TokenList>> {
    state.require_global(&identity.principal, Action::Session)?;
    let caller = credential_of(&identity)?;
    let tokens = state
        .db(move |state| state.store.derived_tokens(&caller))
        .await?;
    Ok(Json(TokenList {
        tokens: tokens
            .into_iter()
            .map(|(credential, board, scope)| info(&credential, board, &scope))
            .collect(),
    }))
}

pub(super) async fn renew(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
) -> ApiResult<Json<TokenMinted>> {
    state.require_global(&identity.principal, Action::Session)?;
    let caller = credential_of(&identity)?;
    let refused = |message: &str| {
        AppError::new(codes::DERIVED_TOKEN, message.to_owned())
            .next("ask its owner to connect the agent again")
    };
    let Some(presented) = bearer_token(&headers).and_then(token_lookup_hash) else {
        return Err(refused(
            "only a renewable token can renew itself, not a browser session",
        ));
    };
    if caller.renewable_until_ms.is_none() {
        return Err(refused(
            "this token was not made renewable, so it ends when it expires",
        ));
    }
    if !caller.renewable_at(crate::time::now_ms()) {
        return Err(refused("this token can no longer be renewed"));
    }
    let authority = state.caller(&identity, &headers).await?.authority;
    if !authority.is_some_and(|authority| {
        caller
            .scopes
            .iter()
            .any(|(board, _)| authority.holds_anything(board))
    }) {
        return Err(AppError::new(
            codes::FORBIDDEN,
            "the token's owner no longer gives it access to anything, so it was not renewed",
        )
        .next("ask an operator or a channel manager for a grant"));
    }
    let client = identity.client;
    let hash = presented.hash;
    let current = identity
        .current_hash_when_repeating
        .clone()
        .unwrap_or_else(|| hash.clone());
    let renewal = state
        .db(move |state| state.store.renew_token(&hash, &current, client))
        .await?;
    match renewal {
        Renewal::Done(renewed) => {
            let (token, credential, board, scope) = *renewed;
            Ok(Json(TokenMinted {
                token,
                info: info(&credential, board, &scope),
            }))
        }
        Renewal::Refused => {
            state
                .log_failure(
                    log_kinds::AUTH_FAILED,
                    Some(&caller),
                    client,
                    "replaced token",
                )
                .await;
            Err(AppError::unauthenticated())
        }
        Renewal::NotRenewable => Err(refused("this token can no longer be renewed")),
        Renewal::NotDue => Err(AppError::new(
            codes::DERIVED_TOKEN,
            "this token is not due yet for renewal",
        )
        .next("renew it when an answer says it is due")),
    }
}

/// `DELETE /v1/tokens/{id}`: revokes a derived token the caller may revoke,
/// which ends every token derived from it.
pub(super) async fn revoke(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<TokenInfo>> {
    state.require_global(&identity.principal, Action::Session)?;
    let caller = credential_of(&identity)?;
    let Path(id) = id.map_err(|_| bad_path())?;
    let client = identity.client;
    let revoked = state
        .db(move |state| state.store.revoke_token(&caller, &id, client))
        .await?;
    let (credential, board, scope) = revoked.ok_or_else(|| {
        AppError::new(codes::NOT_FOUND, "no such live derived token of yours")
            .next("list them with `openboard agent tokens`")
    })?;
    let mut credential = credential;
    credential.revoked_ms = Some(crate::time::now_ms());
    Ok(Json(info(&credential, board, &scope)))
}

pub(super) fn person_login(identity: &Identity) -> ApiResult<Credential> {
    let caller = credential_of(identity)?;
    if caller.kind != ActorKind::Person {
        return Err(
            AppError::invalid("only a person has agents that belong to them")
                .next("list the tokens you derived with `openboard agent tokens`"),
        );
    }
    if caller.derived() {
        return Err(AppError::new(
            codes::DERIVED_TOKEN,
            "an agent cannot list or revoke the agents of the person it belongs to",
        )
        .next("use the person's own login"));
    }
    Ok(caller)
}

pub(super) async fn list_agents(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
) -> ApiResult<Json<AgentList>> {
    state.require_global(&identity.principal, Action::Session)?;
    let caller = person_login(&identity)?;
    let found = state.db(move |state| state.store.agents(&caller)).await?;
    let agents = found
        .agents
        .into_iter()
        .map(|agent| {
            Ok(Agent {
                manifest: agent
                    .manifest
                    .as_deref()
                    .map(crate::manifest::decode)
                    .transpose()
                    .map_err(|error| AppError::internal(&error))?,
                declared_at: agent.declared_ms.map(crate::time::rfc3339_from_ms),
                vouched: agent.vouched,
                tokens: found
                    .tokens
                    .iter()
                    .filter(|(token, _, _)| token.agent_id.as_ref() == Some(&agent.id))
                    .map(|(token, board, scope)| info(token, board.clone(), scope))
                    .collect(),
                handle: identity.principal.agent(&agent.name).handle,
                created_at: crate::time::rfc3339_from_ms(agent.created_ms),
                id: agent.id,
                name: agent.name,
            })
        })
        .collect::<ApiResult<_>>()?;
    let unnamed_tokens = found
        .tokens
        .iter()
        .filter(|(token, _, _)| token.agent_id.is_none())
        .map(|(token, board, scope)| info(token, board.clone(), scope))
        .collect();
    Ok(Json(AgentList {
        agents,
        unnamed_tokens,
        max_ttl_secs: found.max_ttl_secs,
        url: found.url,
        fingerprint: found.fingerprint,
    }))
}

pub(super) async fn revoke_agent(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    id: Result<Path<String>, PathRejection>,
) -> ApiResult<StatusCode> {
    state.require_global(&identity.principal, Action::Session)?;
    let caller = person_login(&identity)?;
    let Path(id) = id.map_err(|_| bad_path())?;
    let client = identity.client;
    let revoked = state
        .db(move |state| state.store.revoke_agent(&caller, &id, client))
        .await?;
    if revoked {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::new(codes::NOT_FOUND, "no such agent of yours"))
    }
}

// ---------------------------------------------------------------------------
// Profile limits (A8)
// ---------------------------------------------------------------------------

use openboard_api::grants::{ProfileLimit, ProfileLimits, SetProfileLimit};

/// A request through a derived token cannot widen what it runs under.
fn not_derived(identity: &Identity) -> ApiResult<()> {
    if identity
        .credential
        .as_ref()
        .is_some_and(Credential::derived)
    {
        return Err(AppError::new(
            codes::DERIVED_TOKEN,
            "a derived token cannot change profile limits",
        )
        .next("change them with your own login"));
    }
    Ok(())
}

fn not_agents_only(caller: &Caller) -> ApiResult<()> {
    if caller.authority.as_ref().is_some_and(|a| a.agents_only) {
        return Err(AppError::agents_only_login().next(
            "ask the operator to allow it with `openboard admin people-policy --cli-login full`",
        ));
    }
    Ok(())
}

fn profile_name(raw: String) -> ApiResult<String> {
    names::validate_profile(&raw)
        .map_err(|reason| AppError::new(codes::INVALID_PROFILE, reason))?;
    Ok(raw)
}

fn limit(profile: String, scope: &str) -> ProfileLimit {
    ProfileLimit {
        profile,
        can: scope.split_whitespace().map(str::to_owned).collect(),
    }
}

/// `GET /v1/boards/{board}/profiles`.
pub(super) async fn list_profiles(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<ProfileLimits>> {
    let caller = state.caller(&identity, &headers).await?;
    let board = state.board(&caller, board).await?;
    let principal_id = caller.principal.id.clone();
    let limits = state
        .db(move |state| state.store.profile_limits(&board, &principal_id))
        .await?;
    Ok(Json(ProfileLimits {
        profiles: limits
            .into_iter()
            .map(|(profile, scope)| limit(profile, &scope))
            .collect(),
    }))
}

/// `PUT /v1/boards/{board}/profiles/{profile}`.
pub(super) async fn set_profile(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<Json<ProfileLimit>> {
    not_derived(&identity)?;
    let Path((board, profile)) = path.map_err(|_| bad_path())?;
    let profile = profile_name(profile)?;
    let caller = state.caller(&identity, &headers).await?;
    if state.mode == Mode::Local {
        return Err(no_grants_here());
    }
    not_agents_only(&caller)?;
    let board = state.board(&caller, Ok(Path(board))).await?;
    let request: SetProfileLimit = read_json(&headers, body, "profile limit", || {
        AppError::invalid("the request body is too large for a profile limit")
            .status(StatusCode::PAYLOAD_TOO_LARGE)
    })?;
    let scope = parse_scope(&request.can)?;
    let principal_id = caller.principal.id.clone();
    let credential_id = Some(network_credential(&caller)?);
    let (stored_profile, stored_scope) = (profile.clone(), scope.clone());
    state
        .db(move |state| {
            state.store.set_profile_limit(
                &board,
                &principal_id,
                credential_id.as_deref(),
                &stored_profile,
                &stored_scope,
            )
        })
        .await?;
    Ok(Json(limit(profile, &scope.join(" "))))
}

/// `DELETE /v1/boards/{board}/profiles/{profile}`.
pub(super) async fn clear_profile(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> ApiResult<StatusCode> {
    not_derived(&identity)?;
    let Path((board, profile)) = path.map_err(|_| bad_path())?;
    let profile = profile_name(profile)?;
    let caller = state.caller(&identity, &headers).await?;
    not_agents_only(&caller)?;
    let board = state.board(&caller, Ok(Path(board))).await?;
    let principal_id = caller.principal.id.clone();
    let credential_id = (state.mode == Mode::Network)
        .then(|| network_credential(&caller))
        .transpose()?;
    let cleared = state
        .db(move |state| {
            state.store.clear_profile_limit(
                &board,
                &principal_id,
                credential_id.as_deref(),
                &profile,
            )
        })
        .await?;
    if cleared {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::new(
            codes::NOT_FOUND,
            "that profile has no limit on this board",
        ))
    }
}
