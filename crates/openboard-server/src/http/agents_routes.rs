use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use openboard_api::agents::{
    AgentCapabilities, AgentCard, AgentOrigin, BoardAgent, BoardAgents, DeclaredManifest, Manifest,
};
use openboard_api::{codes, ActorKind};

use super::access::Authority;
use super::{bad_path, read_json, ApiResult, AppError, AppState, Identity, Shared};
use crate::authz::{Action, Principal};
use crate::grants::Subject;
use crate::manifest;
use crate::store::manifests::{ListedAgent, ManifestOwner, NoManifest};
use crate::store::{Snapshot, StoreError};
use crate::time::rfc3339_from_ms;
use crate::Mode;

fn no_manifest(reason: &NoManifest) -> AppError {
    let (message, next) = match reason {
        NoManifest::Minted => (
            "a token an agent minted does not declare a manifest",
            "the agent that started this one declares its own manifest",
        ),
        NoManifest::PersonLogin => (
            "a person's login has no manifest",
            "run it with the agent's token, or paste the manifest when you connect the agent",
        ),
        NoManifest::Unnamed => (
            "this token names no agent, so it has no manifest",
            "ask its owner to connect a named agent",
        ),
    };
    AppError::new(codes::DERIVED_TOKEN, message).next(next)
}

fn stored(json: &str) -> ApiResult<Manifest> {
    manifest::decode(json).map_err(|error| AppError::internal(&error))
}

pub(super) async fn declare(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<Json<DeclaredManifest>> {
    state.require_global(&identity.principal, Action::Session)?;
    let credential = super::tokens_routes::credential_of(&identity)?;
    let asking = credential.clone();
    state
        .db(move |state| state.store.manifest_owner(&asking))
        .await?
        .map_err(|reason| no_manifest(&reason))?;
    let authority = state.caller(&identity, &headers).await?.authority;
    if !authority.is_some_and(|authority| authority.holds_more_than_read()) {
        return Err(AppError::new(
            codes::FORBIDDEN,
            "a token that can only read cannot publish a manifest",
        )
        .next(
            "ask its owner to paste the manifest when connecting it, or for a token that can \
             do more than read",
        ));
    }
    let request: Manifest = read_json(&headers, body, "manifest", || {
        AppError::invalid("the request body is too large for a manifest")
            .status(StatusCode::PAYLOAD_TOO_LARGE)
    })?;
    let encoded = manifest::encode(&request).map_err(AppError::invalid)?;
    let principal = credential.principal();
    let declared = state
        .db(move |state| state.store.declare_manifest(&credential, &encoded))
        .await?;
    let Some((owner, declared_ms)) = declared else {
        return Err(no_manifest(&NoManifest::Unnamed));
    };
    let handle = match owner {
        ManifestOwner::Agent { name, .. } => principal.agent(&name).handle,
        ManifestOwner::Standalone => principal.handle,
    };
    Ok(Json(DeclaredManifest {
        handle,
        declared_at: rfc3339_from_ms(declared_ms),
        manifest: request,
    }))
}

async fn listed_on(
    state: &Shared,
    identity: &Identity,
    headers: &HeaderMap,
    board: String,
    only: Option<String>,
) -> ApiResult<Vec<ListedAgent>> {
    let caller = state.caller(identity, headers).await?;
    let board = state.board(&caller, Ok(Path(board))).await?;
    state.require(&caller, Action::Read, &board.name, None)?;
    if state.mode == Mode::Local {
        return Ok(Vec::new());
    }
    let name = board.name;
    state
        .db(move |state| agents_on(state, &name, only.as_deref()))
        .await
}

pub(super) fn agents_on(
    state: &AppState,
    board: &str,
    only: Option<&str>,
) -> Result<Vec<ListedAgent>, StoreError> {
    let (snapshot, mut agents) = state.store.board_agents(board)?;
    if let Some(only) = only {
        agents.retain(|agent| agent.id == only);
    }
    keep_with_access(snapshot, board, &mut agents);
    state.store.with_manifests(agents)
}

fn keep_with_access(snapshot: Snapshot, board: &str, agents: &mut Vec<ListedAgent>) {
    let mut authority = Authority::new(
        snapshot,
        Subject {
            id: String::new(),
            kind: ActorKind::Agent,
        },
    );
    let mut holds: HashMap<String, bool> = HashMap::new();
    agents.retain(|agent| {
        *holds.entry(agent.principal_id.clone()).or_insert_with(|| {
            authority.subject = Subject {
                id: agent.principal_id.clone(),
                kind: if agent.personal {
                    ActorKind::Person
                } else {
                    ActorKind::Agent
                },
            };
            authority.holds_anything(board)
        })
    });
}

pub(super) fn entry(agent: ListedAgent) -> ApiResult<BoardAgent> {
    let manifest = agent.manifest.as_deref().map(stored).transpose()?;
    let (kind, handle, owner) = if agent.personal {
        let owner = Principal {
            id: agent.principal_id,
            kind: ActorKind::Person,
            handle: agent.principal_handle,
        };
        (
            AgentOrigin::Personal,
            owner.agent(&agent.name).handle,
            Some(owner.handle),
        )
    } else {
        (AgentOrigin::Standalone, agent.principal_handle, None)
    };
    Ok(BoardAgent {
        id: agent.id,
        name: agent.name,
        handle,
        kind,
        owner,
        contact: agent.contact,
        connected: agent.connected,
        declared_at: agent.declared_ms.map(rfc3339_from_ms),
        manifest,
        vouched: agent.vouched,
    })
}

pub(super) async fn list(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    board: Result<Path<String>, PathRejection>,
) -> ApiResult<Json<BoardAgents>> {
    let Path(board) = board.map_err(|_| bad_path())?;
    let mut agents = listed_on(&state, &identity, &headers, board, None)
        .await?
        .into_iter()
        .map(entry)
        .collect::<ApiResult<Vec<_>>>()?;
    agents.sort_by_cached_key(|agent| (agent.handle.to_lowercase(), agent.id.clone()));
    Ok(Json(BoardAgents { agents }))
}

pub(super) async fn card(
    State(state): State<Shared>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
) -> ApiResult<Json<AgentCard>> {
    let Path((board, id)) = path.map_err(|_| bad_path())?;
    let json = listed_on(&state, &identity, &headers, board, Some(id))
        .await?
        .into_iter()
        .next()
        .and_then(|agent| agent.manifest)
        .ok_or_else(|| AppError::new(codes::NOT_FOUND, "no such agent card on this board"))?;
    let manifest = stored(&json)?;
    let modes = vec!["text/plain".to_owned(), "text/markdown".to_owned()];
    Ok(Json(AgentCard {
        name: manifest.name,
        description: manifest.description,
        version: manifest.version,
        provider: manifest.provider,
        capabilities: AgentCapabilities {},
        default_input_modes: modes.clone(),
        default_output_modes: modes,
        skills: manifest.skills,
    }))
}
