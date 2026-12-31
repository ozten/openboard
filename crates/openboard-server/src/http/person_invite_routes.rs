//! The invites a board's manager makes. See `openboard_api::person_invites`
//! for the contract.

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use openboard_api::codes;
use openboard_api::person_invites::{
    NewPersonInvite, PersonInvite, PersonInviteCreated, PersonInviteList,
};
use openboard_api::ActorKind;

use super::grants_routes::{changing_issuer, issuer, no_grants_here};
use super::{bad_path, read_json, ApiResult, AppError, Caller, Identity, Shared};
use crate::authz::Action;
use crate::identity::log_kinds;
use crate::limits::Hit;
use crate::store::person_invites::{InviteFailure, Open, Request};
use crate::store::BoardRef;
use crate::time::rfc3339_from_ms;
use crate::Mode;

pub(super) fn invite_error(error: InviteFailure) -> AppError {
    let off = |why: &str| {
        AppError::new(codes::INVITES_OFF, why).next("ask the board's operator to invite them")
    };
    let invalid = |why: &str| AppError::new(codes::INVALID_GRANT, why);
    match error {
        InviteFailure::Off => off("invites are not on for this board"),
        InviteFailure::PeopleManage => off(
            "all people can manage access on this board, so it cannot invite: whoever was \
             invited could manage it too",
        ),
        InviteFailure::NotManager => AppError::new(
            codes::NO_AUTHORITY,
            "inviting takes a grant of your own to manage the whole board",
        )
        .next("ask someone who has one"),
        InviteFailure::NoVerbs => invalid("an invite gives at least one verb"),
        InviteFailure::Manages => invalid("an invite cannot give grant.manage")
            .next("give it once the person has signed in"),
        InviteFailure::PastEnd => invalid("expires_in_secs must be more than zero"),
        InviteFailure::NotInvitable => {
            AppError::new(codes::NOT_INVITABLE, "this address cannot be invited here")
                .next("ask the board's operator")
        }
        InviteFailure::AlreadyInvited => AppError::new(
            codes::ALREADY_INVITED,
            "this address has an open invite on this board",
        )
        .next("cancel it to make another"),
        InviteFailure::TooMany => AppError::new(
            codes::TOO_MANY_INVITES,
            "there are as many open invites as there may be",
        )
        .next("cancel one, or wait until one is used or ends"),
        InviteFailure::NoSuchInvite => {
            AppError::new(codes::NOT_FOUND, "no such open invite on this board")
        }
    }
}

fn view(invite: Open) -> PersonInvite {
    PersonInvite {
        id: invite.id,
        email: invite.email,
        pattern: invite.pattern,
        verbs: invite.verbs,
        grant_expires_at: invite.grant_expires_ms.map(rfc3339_from_ms),
        invited_by: invite.inviter,
        created_at: rfc3339_from_ms(invite.created_ms),
        expires_at: rfc3339_from_ms(invite.expires_ms),
    }
}

/// A person's browser session, as `cli_invite` asks for one.
fn in_browser(identity: &Identity) -> bool {
    identity.csrf.is_some()
        && identity
            .credential
            .as_ref()
            .is_some_and(|c| c.kind == ActorKind::Person && !c.derived())
}

async fn open_board(
    state: &Shared,
    identity: &Identity,
    headers: &HeaderMap,
    name: &str,
) -> ApiResult<(Caller, BoardRef)> {
    let caller = state.caller(identity, headers).await?;
    if state.mode == Mode::Local {
        return Err(no_grants_here());
    }
    let board = state.board_named(&caller, name).await?;
    Ok((caller, board))
}

async fn count_try(state: &Shared, identity: &Identity, caller: &Caller) -> ApiResult<()> {
    let limit = state.limits.person_invite_tries_per_hour;
    match state
        .person_invite_tries
        .hit(caller.principal.id.clone(), limit)
    {
        Hit::Allowed => Ok(()),
        Hit::Limited { retry_after, first } => {
            if first {
                state
                    .log_capped(
                        log_kinds::RATE_LIMITED,
                        identity.credential.as_ref(),
                        identity.client,
                        "invites",
                    )
                    .await;
            }
            Err(AppError::rate_limited(retry_after))
        }
    }
}

/// `POST /v1/boards/{board}/person-invites`.
pub(super) async fn create(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<(StatusCode, Json<PersonInviteCreated>)> {
    let Path(name) = board.map_err(|_| bad_path())?;
    let (caller, board) = open_board(&state, &identity, &headers, &name).await?;
    if !in_browser(&identity) {
        return Err(AppError::new(
            codes::FORBIDDEN,
            "only a person signed in from a browser can invite",
        ));
    }
    count_try(&state, &identity, &caller).await?;
    let new: NewPersonInvite = read_json(&headers, body, "invite", || {
        AppError::invalid("the request body is too large for an invite")
            .status(StatusCode::PAYLOAD_TOO_LARGE)
    })?;
    let issuer = changing_issuer(&caller, &board.name)?;
    let by = caller.writer().actor.handle;
    let request = Request {
        email: new.email,
        pattern: new.pattern,
        verbs: new.verbs,
        expires_in_secs: new.expires_in_secs,
    };
    let (made, provider) = state
        .db(move |state| {
            state
                .store
                .create_person_invite(&board, &by, &issuer, &request)
        })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(PersonInviteCreated {
            invite: view(made),
            provider,
            url: state.signin_audience.clone(),
        }),
    ))
}

/// `GET /v1/boards/{board}/person-invites`, answered to the callers
/// `list_grants` answers.
pub(super) async fn list(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<PersonInviteList>> {
    let Path(name) = board.map_err(|_| bad_path())?;
    let (caller, board) = open_board(&state, &identity, &headers, &name).await?;
    let issuer = issuer(&caller, &board.name)?;
    let in_browser = in_browser(&identity);
    let listed = board.clone();
    let found = state
        .db(move |state| state.store.person_invites(&listed, &issuer, in_browser))
        .await?;
    let Some(found) = found else {
        state.require(&caller, Action::Read, &board.name, None)?;
        return Ok(Json(PersonInviteList {
            may_invite: false,
            provider: None,
            url: None,
            invites: Vec::new(),
        }));
    };
    let url = found.provider.as_ref().and(state.signin_audience.clone());
    Ok(Json(PersonInviteList {
        url,
        may_invite: found.may_invite,
        provider: found.provider,
        invites: found.invites.into_iter().map(view).collect(),
    }))
}

/// `DELETE /v1/boards/{board}/person-invites/{id}`.
pub(super) async fn cancel(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> ApiResult<StatusCode> {
    let Path((name, id)) = path.map_err(|_| bad_path())?;
    let (caller, board) = open_board(&state, &identity, &headers, &name).await?;
    let issuer = changing_issuer(&caller, &board.name)?;
    let by = caller.writer().actor.handle;
    state
        .db(move |state| state.store.cancel_person_invite(&board, &by, &issuer, &id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
