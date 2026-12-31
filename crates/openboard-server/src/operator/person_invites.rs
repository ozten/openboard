//! The operator's setting for the invites managers make.

use std::path::Path;

use rusqlite::{Connection, TransactionBehavior};

use super::signin::open_current;
use super::{grant_info, GrantInfo, OperatorError, Result};
use crate::grants::{Grantee, Group, Pattern, Verb};
use crate::names::{board_key, validate_email};
use crate::store::person_invites::{self as invites, Setting};
use crate::store::{grants, signin as providers};
use crate::time::now_ms;

/// The value that turns invites off, or allows every domain.
const OFF: &str = "off";
const ANY: &str = "any";

fn refused(reason: impl Into<String>) -> OperatorError {
    OperatorError::ManagerInvites(reason.into())
}

/// What [`set_manager_invites`] changes; `None` keeps what is there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagerInvitesChange {
    /// A provider's name, or `off`.
    pub provider: Option<String>,
    /// Email domains, or `any` alone.
    pub domains: Option<Vec<String>>,
    /// Board names. A value that is no board's name is split at commas.
    pub boards: Option<Vec<String>>,
}

/// Who may be invited, and from where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerInvites {
    pub provider: String,
    pub issuer: String,
    /// `None` is any domain.
    pub domains: Option<Vec<String>>,
    pub boards: Vec<String>,
}

/// Who can invite on one of the boards named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inviters {
    pub board: String,
    pub people: Vec<String>,
    /// All people can manage access there, so nobody can invite.
    pub blocked: bool,
}

/// An open invite that a change ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndedPersonInvite {
    pub id: String,
    pub email: String,
    pub board: String,
}

impl From<invites::Ended> for EndedPersonInvite {
    fn from(ended: invites::Ended) -> Self {
        Self {
            id: ended.id,
            email: ended.email,
            board: ended.board,
        }
    }
}

/// What [`set_manager_invites`] did, or would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerInvitesReport {
    pub saved: bool,
    /// The setting after the change; `None` when off.
    pub setting: Option<ManagerInvites>,
    pub inviters: Vec<Inviters>,
    /// Every grant in force to all people, on any board.
    pub people_grants: Vec<GrantInfo>,
    /// The invites saving ended, or without saving would end.
    pub ended: Vec<EndedPersonInvite>,
}

fn boards(conn: &Connection) -> rusqlite::Result<Vec<(i64, String)>> {
    conn.prepare("SELECT id, name FROM boards ORDER BY name_key")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

fn view(conn: &Connection, setting: Setting) -> Result<ManagerInvites> {
    Ok(ManagerInvites {
        boards: boards(conn)?
            .into_iter()
            .filter(|(id, _)| setting.boards.contains(id))
            .map(|(_, name)| name)
            .collect(),
        provider: setting.provider,
        issuer: setting.issuer,
        domains: setting.domains,
    })
}

/// The setting, or `None` when managers cannot invite.
pub fn manager_invites(data_dir: &Path) -> Result<Option<ManagerInvites>> {
    let conn = open_current(data_dir, false)?;
    invites::setting(&conn)?
        .map(|setting| view(&conn, setting))
        .transpose()
}

fn domains(given: &[String]) -> Result<Option<Vec<String>>> {
    if given.len() == 1 && given[0].eq_ignore_ascii_case(ANY) {
        return Ok(None);
    }
    let mut domains = Vec::new();
    for domain in given {
        let domain = domain.to_ascii_lowercase();
        if domain == ANY || validate_email(&format!("a@{domain}")).is_err() {
            return Err(refused(format!(
                "not an email domain: {domain:?}; name domains such as example.com, without `@` \
                 or wildcards, or `any` alone"
            )));
        }
        domains.push(domain);
    }
    domains.sort();
    domains.dedup();
    if domains.is_empty() {
        return Err(refused("name at least one domain"));
    }
    Ok(Some(domains))
}

fn changed(conn: &Connection, change: &ManagerInvitesChange) -> Result<Option<Setting>> {
    if change.provider.as_deref() == Some(OFF) {
        if change.domains.is_some() || change.boards.is_some() {
            return Err(refused("`off` takes no domains or boards"));
        }
        return Ok(None);
    }
    let current = invites::setting(conn)?;
    let Some(name) = change
        .provider
        .clone()
        .or_else(|| current.as_ref().map(|current| current.provider.clone()))
    else {
        return Err(refused(
            "invites by managers are off: name the provider with --manager-invites",
        ));
    };
    let provider = providers::find_provider(conn, &name)?
        .ok_or_else(|| OperatorError::NoSuchSignInProvider(name.clone()))?;
    let domains = match (&change.domains, &current) {
        (Some(given), _) => domains(given)?,
        (None, Some(current)) => current.domains.clone(),
        (None, None) => return Err(refused("name the email domains with --invite-domains")),
    };
    let boards = match (&change.boards, current) {
        (Some(given), _) => {
            let known = boards(conn)?;
            let mut ids = Vec::new();
            let find = |name: &str| {
                known
                    .iter()
                    .find(|(_, board)| board_key(board) == board_key(name))
                    .map(|(id, _)| *id)
            };
            for value in given {
                if let Some(id) = find(value) {
                    ids.push(id);
                    continue;
                }
                for name in value.split(',') {
                    ids.push(
                        find(name).ok_or_else(|| refused(format!("no board is named {name}")))?,
                    );
                }
            }
            ids.sort_unstable();
            ids.dedup();
            ids
        }
        (None, Some(current)) => current.boards,
        (None, None) => return Err(refused("name the boards with --invite-boards")),
    };
    if boards.is_empty() {
        return Err(refused("name at least one board"));
    }
    Ok(Some(Setting {
        provider: provider.name,
        issuer: provider.issuer,
        domains,
        boards,
    }))
}

fn inviters(conn: &Connection, setting: &Setting, now: i64) -> Result<Vec<Inviters>> {
    let mut found = Vec::new();
    for (id, board) in boards(conn)? {
        if !setting.boards.contains(&id) {
            continue;
        }
        let held = grants::list(conn, Some(id))?;
        let mut people = Vec::new();
        for stored in &held {
            let grant = &stored.grant;
            let manages = grant.pattern == Pattern::Board
                && grant.verbs.contains(Verb::GrantManage)
                && grant.is_active(now);
            let Grantee::Principal(principal) = &grant.grantee else {
                continue;
            };
            let person: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM principals WHERE id = ?1 AND kind = 'person')",
                [principal],
                |row| row.get(0),
            )?;
            if manages && person {
                people.extend(stored.grantee_handle.clone());
            }
        }
        people.sort();
        people.dedup();
        found.push(Inviters {
            board,
            people,
            blocked: invites::people_manage(&held, now),
        });
    }
    Ok(found)
}

/// Changes who managers may invite. Without `save` nothing is written, and
/// the report says what saving would allow; turning invites off is always
/// saved. Saving ends the open invites that no longer fit.
pub fn set_manager_invites(
    data_dir: &Path,
    change: &ManagerInvitesChange,
    save: bool,
) -> Result<ManagerInvitesReport> {
    let save = save || change.provider.as_deref() == Some(OFF);
    let mut conn = open_current(data_dir, save)?;
    let tx = conn.transaction_with_behavior(if save {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let now = now_ms();
    let new = changed(&tx, change)?;
    let inviters = match &new {
        Some(new) => inviters(&tx, new, now)?,
        None => Vec::new(),
    };
    let people_grants = grants::list(&tx, None)?
        .iter()
        .filter(|stored| {
            new.is_some()
                && stored.grant.grantee == Grantee::Group(Group::People)
                && stored.grant.is_active(now)
        })
        .map(|stored| grant_info(stored, now))
        .collect();
    let ended: Vec<EndedPersonInvite> = if save {
        invites::save_setting(&tx, new.as_ref(), now)?
            .into_iter()
            .map(Into::into)
            .collect()
    } else {
        invites::open(&tx, now)?
            .into_iter()
            .filter(|invite| invites::outside(new.as_ref(), invite))
            .map(|invite| EndedPersonInvite {
                id: invite.id,
                email: invite.email,
                board: invite.board,
            })
            .collect()
    };
    let setting = new.map(|new| view(&tx, new)).transpose()?;
    if save {
        tx.commit()?;
    }
    Ok(ManagerInvitesReport {
        saved: save,
        setting,
        inviters,
        people_grants,
        ended,
    })
}
