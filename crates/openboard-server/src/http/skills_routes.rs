use std::collections::{BTreeMap, BTreeSet};

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use openboard_api::agents::{
    BoardSkills, SkillHolder, SkillInUse, VouchRequest, VouchedSkills, WantedSkill,
};
use openboard_api::codes;

use super::agents_routes::{agents_on, entry};
use super::tokens_routes::person_login;
use super::{bad_path, read_json, ApiResult, AppError, Identity, Shared};
use crate::authz::Action;
use crate::store::skills::{check_names, satisfied_by, written, VouchError};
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
    let client = identity.client;
    let (handle, vouched) = state
        .db(move |state| {
            state.store.vouch_agent(
                &caller,
                &id,
                &request.declared_at,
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
    let (name, board_id) = (board.name.clone(), board.id);
    let (agents, open) = state
        .db(move |state| {
            Ok((
                agents_on(state, &name, None)?,
                state.store.open_task_skills(board_id)?,
            ))
        })
        .await?;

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

    let mut tasks = BTreeMap::new();
    for open in open {
        if !state.allows(&caller, Action::Read, &board.name, Some(&open.channel))
            || held.contains(&written(&open.skill, open.level))
        {
            continue;
        }
        *tasks
            .entry((open.required, open.skill, open.level))
            .or_insert(0) += open.tasks;
    }
    let mut wanted: Vec<WantedSkill> = tasks
        .into_iter()
        .map(|((required, id, level), tasks)| WantedSkill {
            id,
            level,
            required,
            tasks,
        })
        .collect();
    wanted.sort_by(|a, b| {
        (b.required, b.tasks, &a.id, a.level).cmp(&(a.required, a.tasks, &b.id, b.level))
    });
    Ok(Json(BoardSkills { skills, wanted }))
}
