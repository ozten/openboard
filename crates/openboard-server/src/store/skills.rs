use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;

use openboard_api::agents::{Skill, SkillLevel, SkillRecord, WantedSkill, MAX_WANTED_SKILLS};
use openboard_api::tasks::states;
use openboard_api::ActorKind;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::manifests::{latest, Of};
use super::{Result, Store, StoreError};
use crate::authz::Principal;
use crate::identity::{self, log_kinds, Credential, LogEntry};
use crate::manifest;
use crate::time::{now_ms, rfc3339_from_ms};

pub(crate) const BY_OPERATOR: &str = "the operator";
pub(crate) const MAX_SKILLS_PER_VOUCH: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TaskSkills {
    pub requires: Vec<(String, SkillLevel)>,
    pub prefers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VouchError {
    NoAgent,
    Changed,
    NotDeclared(Option<String>),
}

pub(crate) struct Vouched {
    pub approved: Vec<String>,
    pub withdrawn: Vec<String>,
}

const WANTED_FROM_NEWEST: usize = 2_000;

pub(crate) fn written(skill: &str, level: SkillLevel) -> String {
    format!("{skill}:{level}")
}

pub(crate) fn satisfied<'a>(
    held: impl IntoIterator<Item = (&'a str, SkillLevel)>,
) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    for (skill, level) in held {
        let ends = skill
            .match_indices('/')
            .map(|(at, _)| at)
            .chain([skill.len()]);
        for end in ends {
            for lower in SkillLevel::ALL.into_iter().filter(|lower| *lower <= level) {
                tokens.insert(written(&skill[..end], lower));
            }
        }
    }
    tokens
}

pub(crate) fn satisfied_by(records: &[SkillRecord]) -> BTreeSet<String> {
    satisfied(
        records
            .iter()
            .map(|record| (record.id.as_str(), record.level)),
    )
}

pub(crate) fn level_at(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<SkillLevel> {
    row.get::<_, String>(at)?.parse().map_err(|error: String| {
        rusqlite::Error::FromSqlConversionFailure(at, rusqlite::types::Type::Text, error.into())
    })
}

fn declared_skills(json: &str) -> rusqlite::Result<Vec<Skill>> {
    manifest::decode(json)
        .map(|manifest| manifest.skills)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

fn own_handle(conn: &Connection, of: &Of<'_>) -> rusqlite::Result<String> {
    match of {
        Of::Agent(id) => conn.query_row(
            "SELECT p.id, p.handle, a.name FROM agents a JOIN principals p ON p.id = a.owner_id
              WHERE a.id = ?1",
            [id],
            |row| {
                let owner = Principal {
                    id: row.get(0)?,
                    kind: ActorKind::Person,
                    handle: row.get(1)?,
                };
                Ok(owner.agent(&row.get::<_, String>(2)?).handle)
            },
        ),
        Of::Principal(id) => {
            conn.query_row("SELECT handle FROM principals WHERE id = ?1", [id], |row| {
                row.get(0)
            })
        }
    }
}

pub(super) fn sync(
    conn: &Connection,
    of: &Of<'_>,
    previous: Option<&str>,
    manifest: &str,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let (column, id) = of.key();
    let before: HashMap<String, Skill> = previous
        .map(declared_skills)
        .transpose()?
        .unwrap_or_default()
        .into_iter()
        .map(|skill| (skill.id.clone(), skill))
        .collect();
    let handle = own_handle(conn, of)?;
    let mut gone: BTreeSet<String> = conn
        .prepare(&format!(
            "SELECT skill FROM agent_skills WHERE {column} = ?1"
        ))?
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for skill in declared_skills(manifest)? {
        let recorded = gone.remove(&skill.id);
        let unchanged = before.get(&skill.id) == Some(&skill);
        if recorded && unchanged {
            continue;
        }
        conn.execute(
            &format!("DELETE FROM agent_skills WHERE {column} = ?1 AND skill = ?2"),
            [id, &skill.id],
        )?;
        conn.execute(
            &format!(
                "INSERT INTO agent_skills ({column}, skill, level, vouched_by, vouched_ms)
                 VALUES (?1, ?2, 'self', ?3, ?4)"
            ),
            params![id, skill.id, handle, now_ms],
        )?;
    }
    for skill in gone {
        conn.execute(
            &format!("DELETE FROM agent_skills WHERE {column} = ?1 AND skill = ?2"),
            [id, &skill],
        )?;
    }
    Ok(())
}

fn all_records(conn: &Connection, of: &Of<'_>) -> rusqlite::Result<Vec<SkillRecord>> {
    let (column, id) = of.key();
    conn.prepare_cached(&format!(
        "SELECT skill, level, vouched_by, vouched_ms FROM agent_skills
          WHERE {column} = ?1 ORDER BY skill"
    ))?
    .query_map([id], |row| {
        Ok(SkillRecord {
            id: row.get(0)?,
            level: level_at(row, 1)?,
            vouched_by: row.get(2)?,
            vouched_at: rfc3339_from_ms(row.get(3)?),
        })
    })?
    .collect()
}

pub(crate) fn records(
    conn: &Connection,
    of: &Of<'_>,
    manifest: Option<&str>,
) -> rusqlite::Result<Vec<SkillRecord>> {
    let Some(manifest) = manifest else {
        return Ok(Vec::new());
    };
    let mut records = all_records(conn, of)?;
    let order: HashMap<String, usize> = declared_skills(manifest)?
        .into_iter()
        .enumerate()
        .map(|(at, skill)| (skill.id, at))
        .collect();
    records.sort_by_key(|record| order.get(&record.id).copied());
    Ok(records)
}

pub(super) fn held(
    conn: &Connection,
    credential_id: Option<&str>,
) -> rusqlite::Result<Option<BTreeSet<String>>> {
    let Some(credential_id) = credential_id else {
        return Ok(None);
    };
    let found: Option<(String, String, bool, Option<String>)> = conn
        .query_row(
            "SELECT p.id, p.kind, c.parent_id IS NOT NULL, c.agent_id
               FROM credentials c JOIN principals p ON p.id = c.principal_id
              WHERE c.id = ?1",
            [credential_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((principal_id, kind, derived, agent_id)) = found else {
        return Ok(Some(BTreeSet::new()));
    };
    let of = match (identity::parse_actor_kind(&kind), derived, &agent_id) {
        (Some(ActorKind::Person), false, _) => return Ok(None),
        (Some(ActorKind::Person), true, Some(agent)) => Of::Agent(agent),
        (Some(ActorKind::Person), true, None) => return Ok(Some(BTreeSet::new())),
        _ => Of::Principal(&principal_id),
    };
    Ok(Some(satisfied_by(&all_records(conn, &of)?)))
}

pub(super) fn insert_task_skills(
    conn: &Connection,
    task_id: &str,
    skills: &TaskSkills,
) -> rusqlite::Result<()> {
    let mut insert = conn.prepare_cached(
        "INSERT INTO task_skills (task_id, required, skill, level) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (skill, level) in &skills.requires {
        insert.execute(params![task_id, true, skill, level.as_str()])?;
    }
    for skill in &skills.prefers {
        insert.execute(params![
            task_id,
            false,
            skill,
            SkillLevel::SelfDeclared.as_str()
        ])?;
    }
    Ok(())
}

pub(super) fn missing(
    conn: &Connection,
    task_id: &str,
    held: &BTreeSet<String>,
) -> rusqlite::Result<Vec<String>> {
    let required: Vec<String> = conn
        .prepare_cached(
            "SELECT skill || ':' || level FROM task_skills
              WHERE task_id = ?1 AND required ORDER BY skill",
        )?
        .query_map([task_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(required
        .into_iter()
        .filter(|wanted| !held.contains(wanted))
        .collect())
}

pub(crate) fn check_names(
    approve: &[String],
    withdraw: &[String],
) -> std::result::Result<(), String> {
    if approve.is_empty() && withdraw.is_empty() {
        return Err("name at least one skill to approve or withdraw".to_owned());
    }
    if approve.len() > MAX_SKILLS_PER_VOUCH || withdraw.len() > MAX_SKILLS_PER_VOUCH {
        return Err(format!(
            "a list holds at most {MAX_SKILLS_PER_VOUCH} skills"
        ));
    }
    let approved: BTreeSet<&String> = approve.iter().collect();
    if withdraw.iter().any(|skill| approved.contains(skill)) {
        return Err("a skill cannot be approved and withdrawn at once".to_owned());
    }
    Ok(())
}

/// An approval must name declared skills. A withdrawal may name any skill,
/// so that it never fails because the manifest changed.
pub(crate) fn undeclared(
    manifest_json: Option<&str>,
    approve: &[String],
    withdraw: &[String],
) -> rusqlite::Result<Option<VouchError>> {
    let declared: BTreeSet<String> = manifest_json
        .map(declared_skills)
        .transpose()?
        .unwrap_or_default()
        .into_iter()
        .map(|skill| skill.id)
        .collect();
    let unapprovable = approve.iter().find(|skill| !declared.contains(*skill));
    let unnameable = withdraw.iter().find(|skill| !manifest::is_skill_id(skill));
    Ok(unapprovable.or(unnameable).map(|skill| {
        VouchError::NotDeclared(manifest::is_skill_id(skill).then(|| skill.to_owned()))
    }))
}

/// Whether `declared_at` names the manifest declared at `declared_ms`.
pub(crate) fn read_current(declared_at: Option<&str>, declared_ms: Option<i64>) -> bool {
    declared_at.is_some() && declared_at.map(str::to_owned) == declared_ms.map(rfc3339_from_ms)
}

pub(crate) fn vouch(
    conn: &Connection,
    of: &Of<'_>,
    approve: &[String],
    withdraw: &[String],
    voucher: &str,
    now_ms: i64,
) -> rusqlite::Result<Vouched> {
    let (column, id) = of.key();
    let change = |skills: &[String], from: SkillLevel, to: SkillLevel, by: &str| {
        let mut statement = conn.prepare(&format!(
            "UPDATE agent_skills SET level = ?1, vouched_by = ?2, vouched_ms = ?3
              WHERE {column} = ?4 AND skill = ?5 AND level = ?6"
        ))?;
        let mut changed = Vec::new();
        for skill in skills {
            if statement.execute(params![to.as_str(), by, now_ms, id, skill, from.as_str()])? > 0 {
                changed.push(skill.clone());
            }
        }
        Ok::<_, rusqlite::Error>(changed)
    };
    Ok(Vouched {
        approved: change(
            approve,
            SkillLevel::SelfDeclared,
            SkillLevel::Owner,
            voucher,
        )?,
        withdrawn: change(
            withdraw,
            SkillLevel::Owner,
            SkillLevel::SelfDeclared,
            &own_handle(conn, of)?,
        )?,
    })
}

pub(crate) struct VouchLog<'a> {
    pub agent_id: &'a str,
    pub principal: &'a str,
    pub credential_id: Option<&'a str>,
    pub client: Option<IpAddr>,
    pub suffix: &'a str,
}

pub(crate) fn log_vouch(
    conn: &Connection,
    vouched: &Vouched,
    entry: &VouchLog<'_>,
) -> rusqlite::Result<()> {
    for (kind, skills) in [
        (log_kinds::SKILLS_APPROVED, &vouched.approved),
        (log_kinds::SKILLS_WITHDRAWN, &vouched.withdrawn),
    ] {
        if skills.is_empty() {
            continue;
        }
        let detail = format!("{}: {}{}", entry.agent_id, skills.join(", "), entry.suffix);
        identity::log(
            conn,
            &LogEntry {
                kind,
                principal: Some(entry.principal),
                credential_id: entry.credential_id,
                client: entry.client,
                detail: Some(&detail),
            },
        )?;
    }
    Ok(())
}

impl Store {
    pub(crate) fn vouch_agent(
        &self,
        caller: &Credential,
        agent_id: &str,
        declared_at: Option<&str>,
        approve: &[String],
        withdraw: &[String],
        client: Option<IpAddr>,
    ) -> Result<(String, Vec<SkillRecord>)> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        if !identity::credential_usable(&tx, &caller.id, now)? {
            return Err(StoreError::CredentialNotUsable);
        }
        let name: String = tx
            .query_row(
                "SELECT name FROM agents WHERE id = ?1 AND owner_id = ?2 AND revoked_ms IS NULL",
                [agent_id, &caller.principal_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StoreError::Vouch(VouchError::NoAgent))?;
        let of = Of::Agent(agent_id);
        let (manifest, declared_ms) = latest(&tx, &of)?.unzip();
        if !approve.is_empty() && !read_current(declared_at, declared_ms) {
            return Err(StoreError::Vouch(VouchError::Changed));
        }
        if let Some(error) = undeclared(manifest.as_deref(), approve, withdraw)? {
            return Err(StoreError::Vouch(error));
        }
        let vouched = vouch(&tx, &of, approve, withdraw, &caller.handle, now)?;
        log_vouch(
            &tx,
            &vouched,
            &VouchLog {
                agent_id,
                principal: &caller.handle,
                credential_id: Some(&caller.id),
                client,
                suffix: "",
            },
        )?;
        let records = records(&tx, &of, manifest.as_deref())?;
        tx.commit()?;
        Ok((caller.principal().agent(&name).handle, records))
    }

    /// The skills that open tasks in channels `can_read` allows ask for and
    /// `held` does not satisfy, and whether there are more than are given.
    pub(crate) fn wanted_skills(
        &self,
        board_id: i64,
        held: &BTreeSet<String>,
        can_read: &dyn Fn(&str) -> bool,
    ) -> Result<(Vec<WantedSkill>, bool)> {
        let json = |values: &[&str]| {
            serde_json::to_string(values).map_err(|error| StoreError::Other(error.to_string()))
        };
        let open = json(&states::OPEN)?;
        let held: Vec<&str> = held.iter().map(String::as_str).collect();
        let held = json(&held)?;
        let conn = self.conn();
        let channels: Vec<String> = conn
            .prepare(
                "SELECT DISTINCT t.channel FROM tasks t
                  WHERE t.board_id = ?1 AND t.state IN (SELECT value FROM json_each(?2))
                    AND EXISTS (SELECT 1 FROM task_skills s WHERE s.task_id = t.id)",
            )?
            .query_map(params![board_id, open], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let readable: Vec<&str> = channels
            .iter()
            .map(String::as_str)
            .filter(|channel| can_read(channel))
            .collect();
        let mut newest: Vec<String> = conn
            .prepare(
                "SELECT t.id FROM tasks t
                  WHERE t.board_id = ?1 AND t.state IN (SELECT value FROM json_each(?2))
                    AND t.channel IN (SELECT value FROM json_each(?3))
                    AND EXISTS (SELECT 1 FROM task_skills s WHERE s.task_id = t.id
                                  AND (s.skill || ':' || s.level)
                                      NOT IN (SELECT value FROM json_each(?4)))
                  ORDER BY t.created_seq DESC LIMIT ?5",
            )?
            .query_map(
                params![
                    board_id,
                    open,
                    json(&readable)?,
                    held,
                    WANTED_FROM_NEWEST as i64 + 1
                ],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?;
        let cut = newest.len() > WANTED_FROM_NEWEST;
        newest.truncate(WANTED_FROM_NEWEST);
        let newest: Vec<&str> = newest.iter().map(String::as_str).collect();
        let mut wanted: Vec<WantedSkill> = conn
            .prepare(
                "SELECT s.required, s.skill, s.level, count(*) AS tasks
                   FROM json_each(?1) n JOIN task_skills s ON s.task_id = n.value
                  WHERE (s.skill || ':' || s.level) NOT IN (SELECT value FROM json_each(?2))
                  GROUP BY s.required, s.skill, s.level
                  ORDER BY s.required DESC, tasks DESC, s.skill,
                           CASE s.level WHEN 'self' THEN 0 WHEN 'owner' THEN 1 ELSE 2 END
                  LIMIT ?3",
            )?
            .query_map(
                params![json(&newest)?, held, MAX_WANTED_SKILLS as i64 + 1],
                |row| {
                    Ok(WantedSkill {
                        required: row.get(0)?,
                        id: row.get(1)?,
                        level: level_at(row, 2)?,
                        tasks: row.get::<_, i64>(3)?.max(0) as u64,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        let more = cut || wanted.len() > MAX_WANTED_SKILLS;
        wanted.truncate(MAX_WANTED_SKILLS);
        Ok((wanted, more))
    }
}
