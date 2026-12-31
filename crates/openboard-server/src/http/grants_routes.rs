//! The grant routes: list, add, change, remove and preview grants,
//! `explain`, and channel creation. See `openboard_api::grants` for the contract and
//! `docs/permissions.md` for the rules.
//!
//! Every change is checked by the store against the grants as they are in
//! the change's own transaction, not against the snapshot the request was
//! authenticated with, so two changes cannot authorize each other.

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection, QueryRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use openboard_api::codes;
use openboard_api::grants::{
    ChangeGrant, ChannelCreated, Explained, Grant as GrantView, GrantChanged, GrantEffect,
    GrantList, GrantPreview, HistoryAction, HistoryEntry, HistoryGrant, HistoryList, HistoryTerms,
    NewChannel, NewGrant, PreviewGrant,
};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

use super::{
    bad_path, bad_query, invalid_channel, page_size, read_json, ApiResult, AppError, AppState,
    Caller, Identity, Shared,
};
use crate::authz::Action;
use crate::grants::{self, Grant, GrantError, Pattern, Verbs};
use crate::names;
use crate::store::grants::{
    grantee_name, GrantFailure, GrantRequest, IssuerSpec, PastEntry, StoredGrant, Who,
};
use crate::store::BoardRef;
use crate::time::{ms_from_rfc3339, now_ms, rfc3339_from_ms};
use crate::Mode;

/// The error for a refused grant change or channel creation.
pub(super) fn grant_error(error: GrantFailure) -> AppError {
    match error {
        GrantFailure::Invalid(error) => AppError::new(codes::INVALID_GRANT, error.to_string())
            .next("see `openboard grant --help` for patterns, names and verbs"),
        GrantFailure::NoAuthority(error) => AppError::new(codes::NO_AUTHORITY, error.to_string())
            .next(
                "ask someone with grant.manage there to make the change; `openboard explain` \
                 shows what you hold",
            ),
        GrantFailure::NoSuchPrincipal(name) => AppError::new(
            codes::NOT_FOUND,
            format!("no agent or person is named {name}"),
        )
        .next("check the name; agents and people are enrolled by the board's operator"),
        GrantFailure::NoSuchGrant => AppError::new(codes::NOT_FOUND, "no such grant on this board")
            .next("list the grants you manage with `openboard grants`"),
        GrantFailure::LeavesUnmanaged => AppError::new(
            codes::LEAVES_UNMANAGED,
            "nobody would manage the whole board after this change, so it was not made",
        )
        .next("repeat the request without that condition to make it anyway"),
        GrantFailure::ChannelExists => AppError::new(
            codes::CHANNEL_EXISTS,
            "the channel or a channel under it exists, or a grant already reaches it",
        )
        .next("choose another path; a private channel must start empty and ungranted"),
    }
}

pub(super) fn no_grants_here() -> AppError {
    AppError::new(
        codes::INVALID_GRANT,
        "a local board has no grants: everyone on it can do everything",
    )
    .next("grants apply to network boards; start one with `openboard serve --network`")
}

pub(super) fn view(stored: &StoredGrant, now: i64) -> GrantView {
    let grant = &stored.grant;
    GrantView {
        id: grant.id.clone(),
        pattern: grant.pattern.to_string(),
        grantee: grantee_name(stored),
        verbs: grant.verbs.to_string(),
        expires_at: grant.expires_at.map(rfc3339_from_ms),
        expired: !grant.is_active(now),
        created_by: stored.created_by.clone(),
        created_at: rfc3339_from_ms(stored.created_ms),
    }
}

pub(super) fn network_credential(caller: &Caller) -> ApiResult<String> {
    caller
        .credential_id
        .clone()
        .ok_or_else(|| AppError::internal(&"a network caller without a credential"))
}

pub(super) fn network_issuer(
    state: &AppState,
    caller: &Caller,
    board: &str,
) -> ApiResult<Option<IssuerSpec>> {
    match state.mode {
        Mode::Local => Ok(None),
        Mode::Network => issuer(caller, board).map(Some),
    }
}

/// The caller as the store checks a grant change on `board`.
pub(super) fn issuer(caller: &Caller, board: &str) -> ApiResult<IssuerSpec> {
    let authority = caller
        .authority
        .as_ref()
        .ok_or_else(|| AppError::internal(&"a network caller without authority"))?;
    Ok(IssuerSpec {
        credential_id: Some(network_credential(caller)?),
        subject: authority.subject.clone(),
        ceilings: authority.ceilings_for(board),
        derived: authority.derived,
    })
}

/// A grant change through a derived token is refused before anything else
/// is looked at (A10).
pub(super) fn changing_issuer(caller: &Caller, board: &str) -> ApiResult<IssuerSpec> {
    let issuer = issuer(caller, board)?;
    if issuer.derived {
        return Err(
            AppError::new(codes::DERIVED_TOKEN, "a derived token cannot change grants")
                .next("change grants with your own login, not an agent token"),
        );
    }
    Ok(issuer)
}

fn parse_pattern(raw: &str) -> ApiResult<Pattern> {
    Pattern::parse(raw, names::validate_channel)
        .map_err(|error| grant_error(GrantFailure::Invalid(error)))
}

fn parse_verbs(raw: &str) -> ApiResult<Verbs> {
    Verbs::parse(raw).map_err(|error| grant_error(GrantFailure::Invalid(error)))
}

/// `GET /v1/boards/{board}/grants`: the grants the caller may manage.
pub(super) async fn list_grants(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<GrantList>> {
    let caller = state.caller(&identity, &headers).await?;
    if state.mode == Mode::Local {
        return Err(no_grants_here());
    }
    let board = state.board(&caller, board).await?;
    let issuer = issuer(&caller, &board.name)?;
    let listed = board.clone();
    let grants = state
        .db(move |state| state.store.manageable_grants(&listed, &issuer))
        .await?;
    // A caller who manages nothing here and can read nothing on the board
    // is refused as for a board that does not exist. One who manages grants
    // in channels it cannot read still sees those.
    if grants.is_empty() {
        state.require(&caller, Action::Read, &board.name, None)?;
    }
    let now = now_ms();
    Ok(Json(GrantList {
        grants: grants.iter().map(|stored| view(stored, now)).collect(),
    }))
}

const DEFAULT_HISTORY_PAGE: u32 = 50;
const MAX_HISTORY_PAGE: u32 = 200;

#[derive(Debug, Deserialize)]
pub(super) struct HistoryQuery {
    limit: Option<u32>,
    cursor: Option<String>,
}

/// `GET /v1/boards/{board}/grants/history`: what happened to the grants the
/// caller may manage, answered as [`list_grants`] answers.
pub(super) async fn grant_history(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
    query: Result<Query<HistoryQuery>, QueryRejection>,
) -> ApiResult<Json<HistoryList>> {
    let caller = state.caller(&identity, &headers).await?;
    if state.mode == Mode::Local {
        return Err(no_grants_here());
    }
    let board = state.board(&caller, board).await?;
    let Query(query) = query.map_err(bad_query)?;
    let limit = page_size(query.limit, DEFAULT_HISTORY_PAGE, MAX_HISTORY_PAGE)?;
    let issuer = issuer(&caller, &board.name)?;
    let prefix = format!("gh_{}_", board.tag);
    let unknown = || AppError::invalid_cursor().next("read the history again without a cursor");
    let after = query
        .cursor
        .map(|cursor| {
            let id = cursor.strip_prefix(&prefix).map(str::to_owned);
            id.ok_or_else(unknown)
        })
        .transpose()?;
    let listed = board.clone();
    let history = state
        .db(move |state| {
            state
                .store
                .grant_history(&listed, &issuer, after.as_deref(), limit)
        })
        .await?
        .ok_or_else(unknown)?;
    if history.entries.is_empty() && !history.manages_now {
        state.require(&caller, Action::Read, &board.name, None)?;
    }
    let next_cursor = match history.entries.last() {
        Some(last) if history.more => Some(format!("{prefix}{}", last.id)),
        _ => None,
    };
    Ok(Json(HistoryList {
        entries: history.entries.into_iter().map(past).collect(),
        next_cursor,
    }))
}

fn past(entry: PastEntry) -> HistoryEntry {
    let action = match (entry.removed, &entry.before) {
        (true, _) => HistoryAction::Removed,
        (false, Some(_)) => HistoryAction::Changed,
        (false, None) => HistoryAction::Added,
    };
    HistoryEntry {
        id: entry.id,
        at: rfc3339_from_ms(entry.at),
        by: entry.by,
        action,
        grant: HistoryGrant {
            pattern: entry.pattern.to_string(),
            grantee: entry.grantee,
            verbs: entry.terms.verbs.to_string(),
            expires_at: entry.terms.expires_ms.map(rfc3339_from_ms),
        },
        before: entry.before.map(|before| HistoryTerms {
            verbs: before.verbs.to_string(),
            expires_at: before.expires_ms.map(rfc3339_from_ms),
        }),
    }
}

fn invalid(why: &str) -> AppError {
    grant_error(GrantFailure::Invalid(GrantError::BadPattern(
        why.to_owned(),
    )))
}

fn end_in(secs: u64) -> ApiResult<i64> {
    if secs == 0 {
        return Err(invalid("expires_in_secs must be more than zero"));
    }
    Ok(now_ms().saturating_add(i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX)))
}

fn addition(request: NewGrant) -> ApiResult<GrantRequest> {
    let pattern = parse_pattern(&request.pattern)?;
    let verbs = parse_verbs(&request.verbs)?;
    let who = Who::parse(&request.grantee);
    if let Who::Handle(handle) = &who {
        names::validate_handle(handle)
            .or_else(|_| names::validate_email(handle).map(|_| ()))
            .map_err(|_| {
                invalid("the grantee is not an agent's name, an email address, a group or everyone")
            })?;
    }
    Ok(GrantRequest::Add {
        pattern,
        who,
        verbs,
        expires_at: request.expires_in_secs.map(end_in).transpose()?,
    })
}

fn alteration(id: String, change: ChangeGrant) -> ApiResult<GrantRequest> {
    let verbs = change.verbs.as_deref().map(parse_verbs).transpose()?;
    let expires_at = match (change.expires_in_secs, change.no_expiry) {
        (Some(_), true) => return Err(invalid("give expires_in_secs or no_expiry, not both")),
        (Some(secs), false) => Some(Some(end_in(secs)?)),
        (None, true) => Some(None),
        (None, false) => None,
    };
    Ok(GrantRequest::Change {
        id,
        verbs,
        expires_at,
    })
}

fn body_of<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<T> {
    read_json(headers, body, "grant", || {
        AppError::invalid("the request body is too large for a grant")
            .status(StatusCode::PAYLOAD_TOO_LARGE)
    })
}

/// Makes one change of grants and tells the streams about its notices.
async fn make_change(
    state: &Shared,
    identity: &Identity,
    caller: &Caller,
    board: BoardRef,
    request: GrantRequest,
    managed_until: Option<i64>,
) -> ApiResult<GrantChanged> {
    let issuer = changing_issuer(caller, &board.name)?;
    let writer = caller.writer();
    let made = state
        .db_naming(identity, caller, move |state, names| {
            let made = state.store.change_grants(
                &board,
                &writer,
                &issuer,
                &request,
                names,
                managed_until,
            )?;
            if let Some(seq) = made.seq {
                state.hub.publish(board.id, seq);
            }
            Ok(made)
        })
        .await?;
    Ok(GrantChanged {
        grant: view(&made.grant, now_ms()),
        authorized_by: made.authorized_by,
        notices: made.notices,
    })
}

/// `POST /v1/boards/{board}/grants`.
pub(super) async fn add_grant(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<(StatusCode, Json<GrantChanged>)> {
    let caller = state.caller(&identity, &headers).await?;
    if state.mode == Mode::Local {
        return Err(no_grants_here());
    }
    let board = state.board(&caller, board).await?;
    let request = addition(body_of(&headers, body)?)?;
    let made = make_change(&state, &identity, &caller, board, request, None).await?;
    Ok((StatusCode::CREATED, Json(made)))
}

#[derive(Debug, Deserialize)]
pub(super) struct Condition {
    #[serde(default)]
    keep_managed: bool,
    #[serde(default, deserialize_with = "moment")]
    keep_managed_until: Option<i64>,
}

impl Condition {
    /// The moment before which the board must not become unmanaged.
    fn managed_until(&self) -> Option<i64> {
        self.keep_managed
            .then_some(i64::MAX)
            .or(self.keep_managed_until)
    }
}

fn moment<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
    let text = String::deserialize(deserializer)?;
    ms_from_rfc3339(&text).map(Some).ok_or_else(|| {
        D::Error::custom("keep_managed_until is a time such as 2027-01-06T12:00:00.000Z")
    })
}

/// `PUT /v1/boards/{board}/grants/{id}[?keep_managed=true|keep_managed_until=]`.
pub(super) async fn change_grant(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
    condition: Result<Query<Condition>, QueryRejection>,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<Json<GrantChanged>> {
    let caller = state.caller(&identity, &headers).await?;
    if state.mode == Mode::Local {
        return Err(no_grants_here());
    }
    let Path((board_name, id)) = path.map_err(|_| bad_path())?;
    let board = state.board_named(&caller, &board_name).await?;
    let Query(condition) = condition.map_err(bad_query)?;
    let request = alteration(id, body_of(&headers, body)?)?;
    Ok(Json(
        make_change(
            &state,
            &identity,
            &caller,
            board,
            request,
            condition.managed_until(),
        )
        .await?,
    ))
}

/// `DELETE /v1/boards/{board}/grants/{id}[?keep_managed=true|keep_managed_until=]`.
pub(super) async fn remove_grant(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
    condition: Result<Query<Condition>, QueryRejection>,
) -> ApiResult<Json<GrantChanged>> {
    let caller = state.caller(&identity, &headers).await?;
    if state.mode == Mode::Local {
        return Err(no_grants_here());
    }
    let Path((board_name, id)) = path.map_err(|_| bad_path())?;
    let board = state.board_named(&caller, &board_name).await?;
    let Query(condition) = condition.map_err(bad_query)?;
    let request = GrantRequest::Remove { id };
    Ok(Json(
        make_change(
            &state,
            &identity,
            &caller,
            board,
            request,
            condition.managed_until(),
        )
        .await?,
    ))
}

/// `POST /v1/boards/{board}/grants/preview`: what a change would do, refused
/// as the change itself would be.
pub(super) async fn preview_grant(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<Json<GrantPreview>> {
    let caller = state.caller(&identity, &headers).await?;
    if state.mode == Mode::Local {
        return Err(no_grants_here());
    }
    let board = state.board(&caller, board).await?;
    let request = match body_of(&headers, body)? {
        PreviewGrant::Add(new) => addition(new)?,
        PreviewGrant::Change { id, change } => alteration(id, change)?,
        PreviewGrant::Remove { id } => GrantRequest::Remove { id },
    };
    let issuer = changing_issuer(&caller, &board.name)?;
    let writer = caller.writer();
    let forecast = state
        .db_naming(&identity, &caller, move |state, names| {
            state
                .store
                .preview_grants(&board, &writer, &issuer, &request, names)
        })
        .await?;
    let pattern = forecast.pattern.to_string();
    let listed = |who: String, effect: grants::Effect| GrantEffect {
        who,
        pattern: pattern.clone(),
        before: effect.before.to_string(),
        after: effect.after.to_string(),
        varies: effect.varies,
        at: None,
        until: None,
    };
    Ok(Json(GrantPreview {
        effects: forecast
            .effects
            .into_iter()
            .map(|entry| GrantEffect {
                at: entry.at.map(rfc3339_from_ms),
                until: entry.until.map(rfc3339_from_ms),
                ..listed(entry.who, entry.effect)
            })
            .collect(),
        ending: forecast
            .ending
            .into_iter()
            .map(|(who, effect)| listed(who, effect))
            .collect(),
        more_later: forecast.more_later,
        others_affected: forecast.others_affected,
        loses_read: forecast.loses_read,
        opens_reading: forecast.opens_reading,
        loses_manage: forecast.loses_manage,
        leaves_unmanaged: forecast.unmanaged.is_some(),
        unmanaged_from: forecast
            .unmanaged
            .and_then(|(from, at_once)| (!at_once).then(|| rfc3339_from_ms(from))),
    }))
}

#[derive(Debug, Deserialize)]
pub(super) struct ExplainQuery {
    channel: String,
    #[serde(rename = "for")]
    for_: Option<String>,
}

/// `GET /v1/boards/{board}/explain?channel=<path>[&for=<handle>]`. Anyone may
/// explain their own access. Explaining someone else's needs `grant.manage`
/// in the channel, and names only the deciding grants the caller may manage.
pub(super) async fn explain(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
    query: Result<Query<ExplainQuery>, QueryRejection>,
) -> ApiResult<Json<Explained>> {
    let caller = state.caller(&identity, &headers).await?;
    let Query(query) = query.map_err(bad_query)?;
    names::validate_channel(&query.channel)
        .map_err(|reason| invalid_channel(&query.channel, reason))?;
    let (board_name, board) = state.board_or_unreadable(&caller, board).await?;
    let Some(authority) = caller.authority.clone() else {
        return Ok(Json(Explained {
            channel: query.channel,
            principal: caller.actor().handle,
            verbs: Verbs::all().to_string(),
            deciding: Vec::new(),
            narrowed: false,
            wider: false,
        }));
    };
    // A board that does not exist and that the caller could not read has no
    // grants, which is what an existing board nobody granted it looks like.
    let stored = match board.as_ref().map(|board| board.id) {
        Some(board_id) => {
            state
                .db(move |state| state.store.board_grants(board_id))
                .await?
        }
        None => Vec::new(),
    };
    let now = now_ms();
    let held: Vec<Grant> = stored.iter().map(|stored| stored.grant.clone()).collect();
    let decided = |access: &grants::Access| -> Vec<GrantView> {
        stored
            .iter()
            .filter(|stored| access.deciding.contains(&stored.grant.id))
            .map(|stored| view(stored, now))
            .collect()
    };
    match &query.for_ {
        None => {
            let access = authority.access(&board_name, &query.channel);
            Ok(Json(Explained {
                deciding: decided(&access),
                channel: query.channel,
                principal: caller.actor().handle,
                verbs: access.verbs.to_string(),
                narrowed: access.narrowed,
                wider: false,
            }))
        }
        Some(handle) => {
            let issuer = issuer(&caller, &board_name)?;
            let ceilings: Vec<&grants::Ceiling> = issuer.ceilings.iter().collect();
            let asking = grants::Issuer {
                subject: &issuer.subject,
                ceilings: &ceilings,
                derived: issuer.derived,
            };
            let manages = |pattern: &Pattern| {
                grants::authority(&held, &asking, pattern, Verbs::NONE, now).is_ok()
            };
            if !manages(&Pattern::Channel(query.channel.clone())) {
                return Err(AppError::new(
                    codes::NO_AUTHORITY,
                    "explaining someone else's access needs grant.manage in that channel",
                )
                .next("explain your own access by leaving out `for`"));
            }
            let target = handle.clone();
            let found = state
                .db_naming(&identity, &caller, move |state, names| {
                    state.store.principal_named(&target, names)
                })
                .await?
                .ok_or_else(|| grant_error(GrantFailure::NoSuchPrincipal(handle.clone())))?;
            let access = grants::evaluate(&held, &found.0, &query.channel, now);
            let mut deciding = decided(&access);
            let all = deciding.len();
            deciding.retain(|grant| {
                parse_pattern(&grant.pattern).is_ok_and(|pattern| manages(&pattern))
            });
            Ok(Json(Explained {
                wider: deciding.len() < all,
                deciding,
                channel: query.channel,
                principal: found.1,
                verbs: access.verbs.to_string(),
                narrowed: false,
            }))
        }
    }
}

/// `POST /v1/boards/{board}/channels`.
pub(super) async fn create_channel(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<(StatusCode, Json<ChannelCreated>)> {
    let caller = state.caller(&identity, &headers).await?;
    let board: BoardRef = state.board(&caller, board).await?;
    let request: NewChannel = read_json(&headers, body, "channel", || {
        AppError::invalid("the request body is too large for a channel")
            .status(StatusCode::PAYLOAD_TOO_LARGE)
    })?;
    names::validate_channel(&request.path)
        .map_err(|reason| invalid_channel(&request.path, reason))?;
    if request.private && state.mode == Mode::Local {
        return Err(no_grants_here());
    }
    if !request.private {
        state.require(
            &caller,
            Action::CreateChannel,
            &board.name,
            Some(&request.path),
        )?;
    }
    let issuer = match state.mode {
        Mode::Local => IssuerSpec {
            subject: grants::Subject {
                id: caller.principal.id.clone(),
                kind: caller.principal.kind,
            },
            ceilings: Vec::new(),
            derived: false,
            credential_id: None,
        },
        Mode::Network => issuer(&caller, &board.name)?,
    };
    let writer = caller.writer();
    let (path, private, intake) = (request.path.clone(), request.private, request.intake);
    let made = state
        .db(move |state| {
            state
                .store
                .create_channel(&board, &writer, &issuer, &path, private, intake)
        })
        .await?;
    let now = now_ms();
    Ok((
        StatusCode::CREATED,
        Json(ChannelCreated {
            path: request.path,
            private: request.private,
            intake: request.intake,
            grants: made.grants.iter().map(|stored| view(stored, now)).collect(),
        }),
    ))
}

/// `POST /v1/boards/{board}/channels/mode`: makes a channel a work or an
/// intake channel (S4). It takes `grant.manage` there, as it changes what
/// may be done in it.
pub(super) async fn set_channel_mode(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<Json<openboard_api::grants::ChannelMode>> {
    let caller = state.caller(&identity, &headers).await?;
    let board: BoardRef = state.board(&caller, board).await?;
    let request: openboard_api::grants::ChannelMode =
        read_json(&headers, body, "channel mode", || {
            AppError::invalid("the request body is too large for a channel mode")
                .status(StatusCode::PAYLOAD_TOO_LARGE)
        })?;
    names::validate_channel(&request.path)
        .map_err(|reason| invalid_channel(&request.path, reason))?;
    state.require(&caller, Action::Read, &board.name, Some(&request.path))?;
    if let Some(authority) = &caller.authority {
        if authority.derived {
            return Err(AppError::new(
                codes::DERIVED_TOKEN,
                "a derived token cannot change a channel's mode",
            ));
        }
        if !state.allows(
            &caller,
            Action::ChangeChannelMode,
            &board.name,
            Some(&request.path),
        ) {
            return Err(AppError::new(
                codes::NO_AUTHORITY,
                "changing a channel's mode takes grant.manage there",
            )
            .next("`openboard explain <channel>` shows what you hold"));
        }
    }
    let issuer = network_issuer(&state, &caller, &board.name)?;
    let (board_id, path, intake) = (board.id, request.path.clone(), request.intake);
    let found = state
        .db(move |state| {
            state
                .store
                .set_channel_intake(board_id, issuer.as_ref(), &path, intake)
        })
        .await?;
    if !found {
        return Err(
            AppError::new(codes::NOT_FOUND, "no such channel on this board")
                .next("create it with `openboard channels create <path> --intake`"),
        );
    }
    Ok(Json(request))
}
