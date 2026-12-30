use openboard_api::agents::SkillRecord;
use openboard_api::ActorKind;
use rusqlite::{params, Connection, OptionalExtension};

use super::{grants, skills, Result, Snapshot, Store, StoreError};
use crate::identity::{self, Credential};
use crate::names::board_key;
use crate::time::now_ms;

const MANIFESTS_KEPT: i64 = 50;

pub(crate) enum Of<'a> {
    Agent(&'a str),
    Principal(&'a str),
}

impl<'a> Of<'a> {
    pub(super) fn key(&self) -> (&'static str, &'a str) {
        match *self {
            Of::Agent(id) => ("agent_id", id),
            Of::Principal(id) => ("principal_id", id),
        }
    }
}

pub(crate) fn latest(conn: &Connection, of: &Of<'_>) -> rusqlite::Result<Option<(String, i64)>> {
    let (column, id) = of.key();
    conn.query_row(
        &format!(
            "SELECT manifest, declared_ms FROM agent_manifests
              WHERE {column} = ?1 ORDER BY id DESC LIMIT 1"
        ),
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

pub(super) fn declare(
    conn: &Connection,
    of: &Of<'_>,
    manifest: &str,
    credential_id: &str,
    now_ms: i64,
) -> rusqlite::Result<i64> {
    let (column, id) = of.key();
    let previous = latest(conn, of)?;
    if let Some((_, declared_ms)) = previous.as_ref().filter(|(latest, _)| latest == manifest) {
        return Ok(*declared_ms);
    }
    let now_ms = previous
        .as_ref()
        .map_or(now_ms, |(_, before)| now_ms.max(before + 1));
    let previous = previous.as_ref().map(|(manifest, _)| manifest.as_str());
    skills::sync(conn, of, previous, manifest, now_ms)?;
    conn.execute(
        &format!(
            "INSERT INTO agent_manifests ({column}, manifest, declared_ms, credential_id)
             VALUES (?1, ?2, ?3, ?4)"
        ),
        params![id, manifest, now_ms, credential_id],
    )?;
    conn.execute(
        &format!(
            "DELETE FROM agent_manifests WHERE {column} = ?1 AND id NOT IN
                 (SELECT id FROM agent_manifests WHERE {column} = ?1 ORDER BY id DESC LIMIT ?2)"
        ),
        params![id, MANIFESTS_KEPT],
    )?;
    Ok(now_ms)
}

pub(crate) enum ManifestOwner {
    Agent { id: String, name: String },
    Standalone,
}

pub(crate) enum NoManifest {
    Minted,
    PersonLogin,
    Unnamed,
}

fn owner_of(
    conn: &Connection,
    caller: &Credential,
) -> Result<std::result::Result<ManifestOwner, NoManifest>> {
    match (caller.kind, caller.derived()) {
        (ActorKind::Agent, false) => return Ok(Ok(ManifestOwner::Standalone)),
        (ActorKind::Agent, true) => return Ok(Err(NoManifest::Minted)),
        (ActorKind::Person, false) => return Ok(Err(NoManifest::PersonLogin)),
        (ActorKind::Person, true) => {}
        _ => return Ok(Err(NoManifest::Unnamed)),
    }
    let (owned, agent): (bool, Option<(String, String, Option<i64>)>) = conn.query_row(
        "SELECT c.owned OR up.parent_id IS NULL, a.id, a.name, a.revoked_ms
           FROM credentials c
           JOIN credentials up ON up.id = c.parent_id
           LEFT JOIN agents a ON a.id = c.agent_id
          WHERE c.id = ?1",
        [&caller.id],
        |row| {
            let agent = match row.get::<_, Option<String>>(1)? {
                Some(id) => Some((id, row.get(2)?, row.get(3)?)),
                None => None,
            };
            Ok((row.get(0)?, agent))
        },
    )?;
    match agent {
        None => Ok(Err(NoManifest::Unnamed)),
        Some(_) if !owned => Ok(Err(NoManifest::Minted)),
        Some((_, _, Some(_))) => Err(StoreError::CredentialNotUsable),
        Some((id, name, None)) => Ok(Ok(ManifestOwner::Agent { id, name })),
    }
}

pub(crate) struct ListedAgent {
    pub id: String,
    pub name: String,
    pub principal_id: String,
    pub principal_handle: String,
    pub personal: bool,
    pub contact: Option<String>,
    pub connected: bool,
    pub manifest: Option<String>,
    pub declared_ms: Option<i64>,
    pub vouched: Vec<SkillRecord>,
}

fn listed(conn: &Connection, board: &str, now_ms: i64) -> rusqlite::Result<Vec<ListedAgent>> {
    let alive = |expires_ms: i64, renewable_until_ms: Option<i64>| {
        now_ms < expires_ms || renewable_until_ms.is_some_and(|until| now_ms < until)
    };
    let mut agents: std::collections::HashMap<String, ListedAgent> = Default::default();
    let key = board_key(board);
    let mut personal = conn.prepare(
        "SELECT a.id, a.name, o.id, o.handle, c.board, c.expires_ms, c.renewable_until_ms,
                c.owned, up.expires_ms
           FROM credentials c
           JOIN credentials up ON up.id = c.parent_id
           JOIN agents a ON a.id = c.agent_id
           JOIN principals o ON o.id = a.owner_id
          WHERE c.revoked_ms IS NULL AND a.revoked_ms IS NULL
            AND (c.owned OR (up.parent_id IS NULL AND up.revoked_ms IS NULL))",
    )?;
    let mut rows = personal.query([])?;
    while let Some(row) = rows.next()? {
        let on: Option<String> = row.get(4)?;
        if on.is_none_or(|on| board_key(&on) != key) {
            continue;
        }
        let id: String = row.get(0)?;
        let owned: bool = row.get(7)?;
        let connected = alive(row.get(5)?, row.get(6)?) && (owned || now_ms < row.get(8)?);
        if let Some(agent) = agents.get_mut(&id) {
            agent.connected |= connected;
            continue;
        }
        let agent = ListedAgent {
            id: id.clone(),
            name: row.get(1)?,
            principal_id: row.get(2)?,
            principal_handle: row.get(3)?,
            personal: true,
            contact: None,
            connected,
            manifest: None,
            declared_ms: None,
            vouched: Vec::new(),
        };
        agents.insert(id, agent);
    }
    let mut standalone = conn.prepare(
        "SELECT p.id, p.handle, p.contact, c.expires_ms, c.renewable_until_ms
           FROM principals p
           JOIN credentials c ON c.principal_id = p.id
          WHERE p.kind = 'agent' AND c.parent_id IS NULL AND c.revoked_ms IS NULL",
    )?;
    let mut rows = standalone.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let connected = alive(row.get(3)?, row.get(4)?);
        if let Some(agent) = agents.get_mut(&id) {
            agent.connected |= connected;
            continue;
        }
        let handle: String = row.get(1)?;
        let agent = ListedAgent {
            id: id.clone(),
            name: handle.clone(),
            principal_id: id.clone(),
            principal_handle: handle,
            personal: false,
            contact: row.get(2)?,
            connected,
            manifest: None,
            declared_ms: None,
            vouched: Vec::new(),
        };
        agents.insert(id, agent);
    }
    Ok(agents.into_values().collect())
}

fn drop_revoked(conn: &Connection, agents: &mut Vec<ListedAgent>) -> rusqlite::Result<()> {
    let mut personal =
        conn.prepare("SELECT EXISTS (SELECT 1 FROM agents WHERE id = ?1 AND revoked_ms IS NULL)")?;
    let mut standalone = conn.prepare(
        "SELECT EXISTS (SELECT 1 FROM credentials
                         WHERE principal_id = ?1 AND parent_id IS NULL AND revoked_ms IS NULL)",
    )?;
    let mut kept = Vec::with_capacity(agents.len());
    for agent in agents.drain(..) {
        let statement = if agent.personal {
            &mut personal
        } else {
            &mut standalone
        };
        if statement.query_row([&agent.id], |row| row.get(0))? {
            kept.push(agent);
        }
    }
    *agents = kept;
    Ok(())
}

fn load_manifests(conn: &Connection, agents: &mut [ListedAgent]) -> rusqlite::Result<()> {
    let current = |column: &str| {
        conn.prepare(&format!(
            "SELECT manifest, declared_ms FROM agent_manifests
              WHERE {column} = ?1 ORDER BY id DESC LIMIT 1"
        ))
    };
    let mut personal = current("agent_id")?;
    let mut standalone = current("principal_id")?;
    for agent in agents {
        let statement = if agent.personal {
            &mut personal
        } else {
            &mut standalone
        };
        let found = statement
            .query_row([&agent.id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        (agent.manifest, agent.declared_ms) = found.unzip();
        let of = if agent.personal {
            Of::Agent(&agent.id)
        } else {
            Of::Principal(&agent.id)
        };
        agent.vouched = skills::records(conn, &of, agent.manifest.as_deref())?;
    }
    Ok(())
}

impl Store {
    pub(crate) fn manifest_owner(
        &self,
        caller: &Credential,
    ) -> Result<std::result::Result<ManifestOwner, NoManifest>> {
        owner_of(&self.conn(), caller)
    }

    pub(crate) fn missing_manifest(&self, caller: &Credential) -> Result<Option<bool>> {
        let of = match (caller.kind, caller.derived(), &caller.agent_id) {
            (ActorKind::Agent, _, _) => Of::Principal(&caller.principal_id),
            (ActorKind::Person, true, Some(id)) => Of::Agent(id),
            _ => return Ok(None),
        };
        let conn = self.conn();
        if latest(&conn, &of)?.is_some() {
            return Ok(None);
        }
        Ok(Some(owner_of(&conn, caller)?.is_ok()))
    }

    pub(crate) fn declare_manifest(
        &self,
        caller: &Credential,
        manifest: &str,
    ) -> Result<Option<(ManifestOwner, i64)>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = now_ms();
        if !identity::credential_usable(&tx, &caller.id, now)? {
            return Err(StoreError::CredentialNotUsable);
        }
        let Ok(owner) = owner_of(&tx, caller)? else {
            return Ok(None);
        };
        let of = match &owner {
            ManifestOwner::Agent { id, .. } => Of::Agent(id),
            ManifestOwner::Standalone => Of::Principal(&caller.principal_id),
        };
        let declared_ms = declare(&tx, &of, manifest, &caller.id, now)?;
        tx.commit()?;
        Ok(Some((owner, declared_ms)))
    }

    pub(crate) fn board_agents(&self, board: &str) -> Result<(Snapshot, Vec<ListedAgent>)> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Ok((grants::snapshot(&tx)?, listed(&tx, board, now_ms())?))
    }

    pub(crate) fn with_manifests(&self, mut agents: Vec<ListedAgent>) -> Result<Vec<ListedAgent>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        drop_revoked(&tx, &mut agents)?;
        load_manifests(&tx, &mut agents)?;
        Ok(agents)
    }
}
