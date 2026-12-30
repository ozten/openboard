use std::collections::{BTreeMap, BTreeSet};

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use openboard_api::agents::{BoardSkills, SkillHolder, SkillInUse, VouchRequest, VouchedSkills};
use openboard_api::codes;

use super::agents_routes::{agents_on, entry};
use super::tokens_routes::person_login;
use super::{bad_path, read_json, ApiResult, AppError, AppState, Identity, Shared};
use crate::authz::Action;
use crate::store::manifests::ListedAgent;
use crate::store::skills::{check_names, satisfied_by, VouchError};
use crate::Mode;

pub(super) fn vouch_error(error: VouchError) -> AppError {
    match error {
        VouchError::NoAgent => AppError::new(codes::NOT_FOUND, "no such agent of yours"),
        VouchError::Changed => AppError::new(
            codes::REVISION_CONFLICT,
            "the agent changed its manifest since you read it",
        )
        .next("read it again"),
        VouchError::NotDeclared(skill) => AppError::invalid(match skill {
            Some(skill) => format!("the agent does not declare the skill `{skill}`"),
            None => "the agent does not declare one of the skills named".to_owned(),
        })
        .next("name skills from the agent's manifest"),
    }
}

pub(super) async fn vouch(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    id: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<Json<VouchedSkills>> {
    state.require_global(&identity.principal, Action::Session)?;
    let caller = person_login(&identity)?;
    let Path(id) = id.map_err(|_| bad_path())?;
    let request: VouchRequest = read_json(&headers, body, "skill approval", || {
        AppError::invalid("the request body is too large for a skill approval")
            .status(StatusCode::PAYLOAD_TOO_LARGE)
    })?;
    check_names(&request.approve, &request.withdraw).map_err(AppError::invalid)?;
    if !request.approve.is_empty() && request.declared_at.is_none() {
        return Err(AppError::invalid(
            "approving needs `declared_at`, the time of the manifest you read",
        )
        .next("read the agent's skills and send the `declared_at` shown with them"));
    }
    let client = identity.client;
    let (handle, vouched) = state
        .db(move |state| {
            state.store.vouch_agent(
                &caller,
                &id,
                request.declared_at.as_deref(),
                &request.approve,
                &request.withdraw,
                client,
            )
        })
        .await?;
    Ok(Json(VouchedSkills { handle, vouched }))
}

pub(super) async fn list(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<BoardSkills>> {
    let caller = state.caller(&identity, &headers).await?;
    let board = state.board(&caller, board).await?;
    state.require(&caller, Action::Read, &board.name, None)?;
    if state.mode == Mode::Local {
        return Ok(Json(BoardSkills::default()));
    }
    let reader = state.clone();
    state
        .db(move |state| {
            let agents = agents_on(state, &board.name, None)?;
            let can_read =
                |channel: &str| reader.allows(&caller, Action::Read, &board.name, Some(channel));
            Ok(board_skills(state, board.id, agents, &can_read))
        })
        .await?
        .map(Json)
}

fn board_skills(
    state: &AppState,
    board_id: i64,
    agents: Vec<ListedAgent>,
    can_read: &dyn Fn(&str) -> bool,
) -> ApiResult<BoardSkills> {
    let mut held = BTreeSet::new();
    let mut in_use: BTreeMap<String, Vec<SkillHolder>> = BTreeMap::new();
    for agent in agents {
        let agent = entry(agent)?;
        if agent.connected {
            held.extend(satisfied_by(&agent.vouched));
        }
        for record in agent.vouched {
            in_use.entry(record.id).or_default().push(SkillHolder {
                handle: agent.handle.clone(),
                level: record.level,
            });
        }
    }
    let skills = in_use
        .into_iter()
        .map(|(id, mut agents)| {
            agents.sort_by_cached_key(|holder| holder.handle.to_lowercase());
            SkillInUse { id, agents }
        })
        .collect();
    let (wanted, wanted_more) = state.store.wanted_skills(board_id, &held, can_read)?;
    Ok(BoardSkills {
        skills,
        wanted,
        wanted_more,
    })
}
