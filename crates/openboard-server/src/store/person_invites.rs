//! Invites a board's manager makes: notes that become a person and a grant
//! at the first sign-in. `docs/permissions.md`, "Inviting people", has the
//! rules.

use std::collections::{BTreeSet, HashMap, HashSet};

use openboard_api::ActorKind;
use rusqlite::{params, Connection, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::grants::{self, IssuerSpec, StoredGrant};
use super::{require_usable, signin, BoardRef, Result, Store, StoreError};
use crate::grants::{Grant, Grantee, Group, Issuer, Pattern, Subject, Verb, Verbs};
use crate::identity::{self, log_kinds, LogEntry};
use crate::names::{self, handle_key, validate_email};
use crate::signin::Provider;
use crate::time::now_ms;

pub(super) const MIGRATE_V14_TO_V15: &str = "
CREATE TABLE person_invites (
    id               TEXT PRIMARY KEY,
    board_id         INTEGER NOT NULL REFERENCES boards(id),
    email            TEXT NOT NULL,
    email_key        TEXT NOT NULL,
    issuer           TEXT NOT NULL,
    pattern          TEXT NOT NULL,
    verbs            TEXT NOT NULL,
    grant_expires_ms INTEGER,
    inviter_id       TEXT NOT NULL REFERENCES principals(id),
    created_ms       INTEGER NOT NULL,
    expires_ms       INTEGER NOT NULL,
    ended_ms         INTEGER,
    end_reason       TEXT,
    ended_by         TEXT,
    person_id        TEXT REFERENCES principals(id),
    grant_id         TEXT REFERENCES grants(id)
);
CREATE UNIQUE INDEX person_invites_open ON person_invites(board_id, email_key)
    WHERE ended_ms IS NULL;
CREATE INDEX person_invites_by_email ON person_invites(email_key);
CREATE INDEX person_invites_by_inviter ON person_invites(inviter_id);
CREATE INDEX person_invites_by_person ON person_invites(person_id);
CREATE TABLE signin_linked_addresses (
    address TEXT PRIMARY KEY
);
INSERT INTO signin_linked_addresses
    SELECT DISTINCT account FROM signin_prelinks WHERE account LIKE '%@%';
";

const LIFETIME_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_OPEN_PER_BOARD: usize = 20;
const MAX_OPEN: usize = 200;
const META_SETTING: &str = "manager_invites";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    Used,
    Cancelled,
    Expired,
    InviterRemoved,
    InviterLostAccess,
    AddressTaken,
    AddressRemoved,
    SettingChanged,
    PrivateChannel,
    NotAllowed,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Reason::Used => "used",
            Reason::Cancelled => "cancelled",
            Reason::Expired => "expired",
            Reason::InviterRemoved => "inviter_removed",
            Reason::InviterLostAccess => "inviter_lost_access",
            Reason::AddressTaken => "address_taken",
            Reason::AddressRemoved => "address_removed",
            Reason::SettingChanged => "setting_changed",
            Reason::PrivateChannel => "private_channel",
            Reason::NotAllowed => "not_allowed",
        }
    }
}

/// Which provider confirms addresses, which addresses, and which boards may
/// invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Setting {
    pub provider: String,
    pub issuer: String,
    /// `None` is any domain.
    pub domains: Option<Vec<String>>,
    pub boards: Vec<i64>,
}

impl Setting {
    fn allows(&self, email: &str) -> bool {
        match &self.domains {
            None => true,
            Some(domains) => email
                .rsplit_once('@')
                .is_some_and(|(_, domain)| domains.iter().any(|allowed| allowed == domain)),
        }
    }

    fn fits(&self, invite: &Open) -> bool {
        self.issuer == invite.issuer
            && self.boards.contains(&invite.board_id)
            && self.allows(&invite.email)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Open {
    pub id: String,
    pub board_id: i64,
    pub board: String,
    pub email: String,
    pub issuer: String,
    pub pattern: String,
    pub verbs: String,
    pub grant_expires_ms: Option<i64>,
    pub inviter_id: String,
    pub inviter: String,
    pub created_ms: i64,
    pub expires_ms: i64,
}

/// An invite this call ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ended {
    pub id: String,
    pub email: String,
    pub board: String,
}

/// Why an invite was not made or cancelled.
#[derive(Debug)]
pub(crate) enum InviteFailure {
    Off,
    PeopleManage,
    NotManager,
    NoVerbs,
    Manages,
    PastEnd,
    NotInvitable,
    AlreadyInvited,
    TooMany,
    NoSuchInvite,
}

impl From<InviteFailure> for StoreError {
    fn from(failure: InviteFailure) -> Self {
        StoreError::Invite(failure)
    }
}

/// An invite as a request asks for it.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub email: String,
    pub pattern: String,
    pub verbs: String,
    pub expires_in_secs: Option<u64>,
}

pub(crate) struct Listing {
    pub may_invite: bool,
    pub provider: Option<String>,
    pub invites: Vec<Open>,
}

/// Commands that work offline can meet a database from before invites.
fn recorded(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'person_invites')",
        [],
        |row| row.get(0),
    )
}

const SELECT: &str = "
SELECT i.id, i.board_id, b.name, i.email, i.issuer, i.pattern, i.verbs, i.grant_expires_ms,
       i.inviter_id, p.handle, i.created_ms, i.expires_ms
  FROM person_invites i
  JOIN boards b ON b.id = i.board_id
  JOIN principals p ON p.id = i.inviter_id
 WHERE i.ended_ms IS NULL";

fn open_from_row(row: &Row<'_>) -> rusqlite::Result<Open> {
    Ok(Open {
        id: row.get(0)?,
        board_id: row.get(1)?,
        board: row.get(2)?,
        email: row.get(3)?,
        issuer: row.get(4)?,
        pattern: row.get(5)?,
        verbs: row.get(6)?,
        grant_expires_ms: row.get(7)?,
        inviter_id: row.get(8)?,
        inviter: row.get(9)?,
        created_ms: row.get(10)?,
        expires_ms: row.get(11)?,
    })
}

fn unended(conn: &Connection) -> rusqlite::Result<Vec<Open>> {
    if !recorded(conn)? {
        return Ok(Vec::new());
    }
    conn.prepare(&format!("{SELECT} ORDER BY i.created_ms, i.rowid"))?
        .query_map([], open_from_row)?
        .collect()
}

/// The open invites, for a reader.
pub(crate) fn open(conn: &Connection, now: i64) -> rusqlite::Result<Vec<Open>> {
    let mut invites = unended(conn)?;
    invites.retain(|invite| invite.expires_ms > now);
    Ok(invites)
}

/// The open invites, for a writer: those past their time are ended first.
fn sweep(conn: &Connection, now: i64) -> rusqlite::Result<Vec<Open>> {
    let (live, expired): (Vec<Open>, Vec<Open>) = unended(conn)?
        .into_iter()
        .partition(|invite| invite.expires_ms > now);
    for invite in &expired {
        end(conn, invite, Reason::Expired, None, invite.expires_ms)?;
    }
    Ok(live)
}

fn end(
    conn: &Connection,
    invite: &Open,
    reason: Reason,
    by: Option<&str>,
    at: i64,
) -> rusqlite::Result<Ended> {
    conn.execute(
        "UPDATE person_invites SET ended_ms = ?1, end_reason = ?2, ended_by = ?3
          WHERE id = ?4 AND ended_ms IS NULL",
        params![at, reason.as_str(), by, invite.id],
    )?;
    let by = by.map(|by| format!(", by {by}")).unwrap_or_default();
    log(
        conn,
        log_kinds::PERSON_INVITE_ENDED,
        invite,
        &format!(": {}{by}", reason.as_str()),
    )?;
    Ok(Ended {
        id: invite.id.clone(),
        email: invite.email.clone(),
        board: invite.board.clone(),
    })
}

fn log(conn: &Connection, kind: &str, invite: &Open, rest: &str) -> rusqlite::Result<()> {
    identity::log(
        conn,
        &LogEntry {
            kind,
            principal: Some(&invite.email),
            detail: Some(&format!(
                "{} on board {}, invited by {}{rest}",
                invite.id, invite.board, invite.inviter
            )),
            ..LogEntry::default()
        },
    )
}

fn end_where(
    conn: &Connection,
    reason: Reason,
    by: Option<&str>,
    now: i64,
    which: impl Fn(&Open) -> bool,
) -> rusqlite::Result<Vec<Ended>> {
    sweep(conn, now)?
        .iter()
        .filter(|invite| which(invite))
        .map(|invite| end(conn, invite, reason, by, now))
        .collect()
}

pub(crate) fn end_address(
    conn: &Connection,
    email: &str,
    reason: Reason,
    by: &str,
    now: i64,
) -> rusqlite::Result<Vec<Ended>> {
    let key = handle_key(email);
    end_where(conn, reason, Some(by), now, |invite| invite.email == key)
}

pub(crate) fn end_by_inviter(
    conn: &Connection,
    inviter_id: &str,
    now: i64,
) -> rusqlite::Result<Vec<Ended>> {
    end_where(
        conn,
        Reason::InviterRemoved,
        Some(grants::OPERATOR),
        now,
        |invite| invite.inviter_id == inviter_id,
    )
}

/// Ends the invites into the private channel `path`, just created.
pub(super) fn end_reached(
    conn: &Connection,
    board_id: i64,
    path: &str,
    by: &str,
    now: i64,
) -> rusqlite::Result<Vec<Ended>> {
    end_where(conn, Reason::PrivateChannel, Some(by), now, |invite| {
        invite.board_id == board_id
            && Pattern::parse(&invite.pattern, names::validate_channel)
                .is_ok_and(|pattern| crate::grants::reaches_private(path, &pattern))
    })
}

/// Whether `person_id` holds a grant of their own to manage the whole board.
fn holds_board<'a>(
    grants: impl IntoIterator<Item = &'a StoredGrant>,
    person_id: &str,
    now: i64,
) -> bool {
    grants.into_iter().any(|stored| {
        let grant = &stored.grant;
        grant.pattern == Pattern::Board
            && matches!(&grant.grantee, Grantee::Principal(id) if id == person_id)
            && grant.verbs.contains(Verb::GrantManage)
            && grant.is_active(now)
    })
}

pub(crate) fn people_manage(grants: &[StoredGrant], now: i64) -> bool {
    grants.iter().any(|stored| {
        stored.grant.grantee == Grantee::Group(Group::People)
            && stored.grant.verbs.contains(Verb::GrantManage)
            && stored.grant.is_active(now)
    })
}

/// Ends the invites of anyone who no longer manages the whole board. Called
/// before and after every write of the board's grants: before, so that a
/// right that lapsed and is given again brings no invite back.
pub(crate) fn end_lapsed(
    conn: &Connection,
    board_id: i64,
    by: &str,
    now: i64,
) -> rusqlite::Result<()> {
    if sweep(conn, now)?.is_empty() {
        return Ok(());
    }
    let held = grants::list(conn, Some(board_id))?;
    end_where(conn, Reason::InviterLostAccess, Some(by), now, |invite| {
        invite.board_id == board_id && !holds_board(&held, &invite.inviter_id, now)
    })?;
    Ok(())
}

/// The open invites whose inviter still manages the board, for a reader.
pub(crate) fn standing(conn: &Connection, now: i64) -> rusqlite::Result<Vec<Open>> {
    let mut invites = open(conn, now)?;
    let held = if invites.is_empty() {
        Vec::new()
    } else {
        grants::list(conn, None)?
    };
    invites.retain(|invite| {
        holds_board(
            held.iter().filter(|stored| stored.board == invite.board),
            &invite.inviter_id,
            now,
        )
    });
    Ok(invites)
}

pub(crate) fn setting(conn: &Connection) -> rusqlite::Result<Option<Setting>> {
    Ok(identity::meta_get(conn, META_SETTING)?.and_then(|text| serde_json::from_str(&text).ok()))
}

/// Whether an open invite has no place under `setting`.
pub(crate) fn outside(setting: Option<&Setting>, invite: &Open) -> bool {
    !setting.is_some_and(|setting| setting.fits(invite))
}

/// Records the setting and ends the open invites that no longer fit it.
pub(crate) fn save_setting(
    conn: &Connection,
    new: Option<&Setting>,
    now: i64,
) -> rusqlite::Result<Vec<Ended>> {
    match new {
        Some(new) => {
            let text = serde_json::to_string(new).expect("the setting is plain data");
            identity::meta_set(conn, META_SETTING, &text)?;
        }
        None => identity::meta_delete(conn, META_SETTING)?,
    }
    end_where(
        conn,
        Reason::SettingChanged,
        Some(grants::OPERATOR),
        now,
        |invite| outside(new, invite),
    )
}

pub(crate) fn provider_removed(conn: &Connection, issuer: &str, now: i64) -> rusqlite::Result<()> {
    if setting(conn)?.is_some_and(|setting| setting.issuer == issuer) {
        save_setting(conn, None, now)?;
    }
    Ok(())
}

/// The setting, when it is on for the board and its provider is still there.
fn offered(conn: &Connection, board_id: i64) -> rusqlite::Result<Option<(Setting, Provider)>> {
    let Some(setting) = setting(conn)? else {
        return Ok(None);
    };
    let provider = signin::find_provider(conn, &setting.provider)?
        .filter(|provider| provider.issuer == setting.issuer);
    Ok(provider
        .filter(|_| setting.boards.contains(&board_id))
        .map(|provider| (setting, provider)))
}

/// The checks of the board and the inviter, before any about the address.
fn may_invite(
    conn: &Connection,
    board_id: i64,
    inviter_id: &str,
    held: &[StoredGrant],
    now: i64,
) -> Result<(Setting, Provider)> {
    let offered = offered(conn, board_id)?.ok_or(InviteFailure::Off)?;
    if !holds_board(held, inviter_id, now) {
        return Err(InviteFailure::NotManager.into());
    }
    if people_manage(held, now) {
        return Err(InviteFailure::PeopleManage.into());
    }
    Ok(offered)
}

fn check_grant(
    held: &[StoredGrant],
    issuer: &Issuer<'_>,
    pattern: &Pattern,
    verbs: Verbs,
    expires_ms: Option<i64>,
    now: i64,
) -> Result<()> {
    if verbs.is_empty() {
        return Err(InviteFailure::NoVerbs.into());
    }
    if verbs.contains(Verb::GrantManage) {
        return Err(InviteFailure::Manages.into());
    }
    if expires_ms.is_some_and(|end| end <= now) {
        return Err(InviteFailure::PastEnd.into());
    }
    let held: Vec<Grant> = held.iter().map(|stored| stored.grant.clone()).collect();
    let grant = Grant {
        id: String::new(),
        pattern: pattern.clone(),
        grantee: Grantee::Principal(String::new()),
        verbs,
        expires_at: expires_ms,
    };
    crate::grants::check_add(&held, issuer, &grant, now)
        .map(drop)
        .map_err(grants::refused)
}

/// Whether the board has never had this address, nor the operator linked it.
fn unknown_address(conn: &Connection, email: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM principals WHERE handle_key = ?1)
            AND NOT EXISTS (SELECT 1 FROM signin_prelinks WHERE account = ?1 OR person_key = ?1)
            AND NOT EXISTS (SELECT 1 FROM signin_linked_addresses WHERE address = ?1)",
        [email],
        |row| row.get(0),
    )
}

/// The grant an invite would make now, or why it may not be made.
fn judge(
    conn: &Connection,
    invite: &Open,
    setting: Option<&Setting>,
    now: i64,
) -> Result<std::result::Result<(Pattern, Verbs), Reason>> {
    if !setting.is_some_and(|setting| setting.fits(invite)) {
        return Ok(Err(Reason::NotAllowed));
    }
    let held = grants::list(conn, Some(invite.board_id))?;
    if !holds_board(&held, &invite.inviter_id, now) {
        return Ok(Err(Reason::InviterLostAccess));
    }
    let (Ok(pattern), Ok(verbs)) = (
        Pattern::parse(&invite.pattern, names::validate_channel),
        Verbs::parse(&invite.verbs),
    ) else {
        return Ok(Err(Reason::NotAllowed));
    };
    let subject = Subject {
        id: invite.inviter_id.clone(),
        kind: ActorKind::Person,
    };
    let issuer = Issuer {
        subject: &subject,
        ceilings: &[],
        derived: false,
    };
    if people_manage(&held, now)
        || check_grant(
            &held,
            &issuer,
            &pattern,
            verbs,
            invite.grant_expires_ms,
            now,
        )
        .is_err()
    {
        return Ok(Err(Reason::NotAllowed));
    }
    Ok(Ok((pattern, verbs)))
}

/// For the first sign-in of `email`, which no principal has: judges each open
/// invite for it from this provider, and if any passes, makes the person and
/// their grants. Returns the person's ID.
pub(super) fn accept(
    conn: &Connection,
    provider: &Provider,
    email: &str,
    now: i64,
) -> Result<Option<String>> {
    let setting = setting(conn)?.filter(|setting| setting.issuer == provider.issuer);
    let mut passing = Vec::new();
    for invite in sweep(conn, now)? {
        if invite.email != email || invite.issuer != provider.issuer {
            continue;
        }
        match judge(conn, &invite, setting.as_ref(), now)? {
            Ok(grant) => passing.push((invite, grant)),
            Err(reason) => {
                end(conn, &invite, reason, None, now)?;
            }
        }
    }
    if passing.is_empty() {
        return Ok(None);
    }
    let person = identity::create_principal(conn, email, ActorKind::Person, now)
        .map_err(StoreError::Other)?;
    for (invite, (pattern, verbs)) in passing {
        let grant = grants::insert(
            conn,
            invite.board_id,
            &pattern,
            &Grantee::Principal(person.clone()),
            verbs,
            invite.grant_expires_ms,
            &invite.inviter,
        )?;
        conn.execute(
            "UPDATE person_invites SET person_id = ?1, grant_id = ?2 WHERE id = ?3",
            [&person, &grant, &invite.id],
        )?;
        end(conn, &invite, Reason::Used, None, now)?;
    }
    Ok(Some(person))
}

/// Who invited each person who came by an invite, and to which board.
pub(crate) fn invited_by(
    conn: &Connection,
) -> rusqlite::Result<HashMap<String, Vec<(String, String)>>> {
    let mut found: HashMap<String, Vec<(String, String)>> = HashMap::new();
    if !recorded(conn)? {
        return Ok(found);
    }
    let mut statement = conn.prepare(
        "SELECT i.person_id, p.handle, b.name FROM person_invites i
           JOIN principals p ON p.id = i.inviter_id
           JOIN boards b ON b.id = i.board_id
          WHERE i.person_id IS NOT NULL ORDER BY i.created_ms, i.rowid",
    )?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?;
    for row in rows {
        let (person, by) = row?;
        found.entry(person).or_default().push(by);
    }
    Ok(found)
}

/// Everyone who came in through `root`, directly or through others they
/// invited: ID, handle and the handles of those who invited them.
pub(crate) fn came_through(
    conn: &Connection,
    root: &str,
) -> rusqlite::Result<Vec<(String, String, Vec<String>)>> {
    if !recorded(conn)? {
        return Ok(Vec::new());
    }
    let mut invited = conn.prepare(
        "SELECT DISTINCT p.id, p.handle FROM person_invites i
           JOIN principals p ON p.id = i.person_id
          WHERE i.inviter_id = ?1 ORDER BY p.handle",
    )?;
    let inviters = invited_by(conn)?;
    let mut seen = HashSet::from([root.to_owned()]);
    let mut queue = vec![root.to_owned()];
    let mut found = Vec::new();
    let mut next = 0;
    while let Some(inviter) = queue.get(next).cloned() {
        next += 1;
        let people: Vec<(String, String)> = invited
            .query_map([&inviter], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, handle) in people {
            if !seen.insert(id.clone()) {
                continue;
            }
            let mut by: Vec<String> = inviters
                .get(&id)
                .into_iter()
                .flatten()
                .map(|(by, _)| by.clone())
                .collect();
            by.sort();
            by.dedup();
            queue.push(id.clone());
            found.push((id, handle, by));
        }
    }
    Ok(found)
}

impl Store {
    /// Makes an invite for `by`. Returns it with the provider's label.
    pub(crate) fn create_person_invite(
        &self,
        board: &BoardRef,
        by: &str,
        issuer: &IssuerSpec,
        request: &Request,
    ) -> Result<(Open, String)> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        require_usable(&tx, issuer.credential_id.as_deref(), now)?;
        let invited: BTreeSet<i64> = sweep(&tx, now)?
            .iter()
            .map(|invite| invite.board_id)
            .collect();
        for board_id in invited {
            let by = if board_id == board.id {
                by
            } else {
                grants::OPERATOR
            };
            end_lapsed(&tx, board_id, by, now)?;
        }
        let held = grants::list(&tx, Some(board.id))?;
        let inviter = &issuer.subject.id;
        let (setting, provider) = may_invite(&tx, board.id, inviter, &held, now)?;

        let pattern =
            Pattern::parse(&request.pattern, names::validate_channel).map_err(grants::refused)?;
        let verbs = Verbs::parse(&request.verbs).map_err(grants::refused)?;
        let grant_expires_ms = match request.expires_in_secs {
            Some(0) => return Err(InviteFailure::PastEnd.into()),
            secs => secs.map(|secs| {
                now.saturating_add(i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX))
            }),
        };
        let ceilings: Vec<_> = issuer.ceilings.iter().collect();
        check_grant(
            &held,
            &Issuer {
                subject: &issuer.subject,
                ceilings: &ceilings,
                derived: issuer.derived,
            },
            &pattern,
            verbs,
            grant_expires_ms,
            now,
        )?;

        let email = validate_email(&request.email).map_err(|_| InviteFailure::NotInvitable)?;
        if !setting.allows(&email) || !unknown_address(&tx, &email)? {
            return Err(InviteFailure::NotInvitable.into());
        }

        let open = sweep(&tx, now)?;
        let here = || open.iter().filter(|invite| invite.board_id == board.id);
        if here().any(|invite| invite.email == email) {
            return Err(InviteFailure::AlreadyInvited.into());
        }
        if here().count() >= MAX_OPEN_PER_BOARD || open.len() >= MAX_OPEN {
            return Err(InviteFailure::TooMany.into());
        }

        let id: String = tx.query_row("SELECT 'piv_' || lower(hex(randomblob(8)))", [], |row| {
            row.get(0)
        })?;
        tx.execute(
            "INSERT INTO person_invites (id, board_id, email, email_key, issuer, pattern, verbs,
                                         grant_expires_ms, inviter_id, created_ms, expires_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id,
                board.id,
                email,
                handle_key(&email),
                provider.issuer,
                pattern.to_string(),
                verbs.to_string(),
                grant_expires_ms,
                inviter,
                now,
                grant_expires_ms.map_or(now + LIFETIME_MS, |end| end.min(now + LIFETIME_MS)),
            ],
        )?;
        let made = tx.query_row(&format!("{SELECT} AND i.id = ?1"), [&id], open_from_row)?;
        log(&tx, log_kinds::PERSON_INVITE_CREATED, &made, "")?;
        tx.commit()?;
        Ok((made, provider.label))
    }

    /// What the board's page shows `issuer`. `in_browser` says that the
    /// request came from a browser session of a person.
    pub(crate) fn person_invites(
        &self,
        board: &BoardRef,
        issuer: &IssuerSpec,
        in_browser: bool,
    ) -> Result<Option<Listing>> {
        let conn = self.conn();
        let now = now_ms();
        let held = grants::list(&conn, Some(board.id))?;
        let grants: Vec<Grant> = held.iter().map(|stored| stored.grant.clone()).collect();
        let ceilings: Vec<_> = issuer.ceilings.iter().collect();
        let caller = Issuer {
            subject: &issuer.subject,
            ceilings: &ceilings,
            derived: issuer.derived,
        };
        if crate::grants::authority(&grants, &caller, &Pattern::Board, Verbs::NONE, now).is_err() {
            return Ok(None);
        }
        let mut invites = standing(&conn, now)?;
        invites.retain(|invite| invite.board_id == board.id);
        let offered = offered(&conn, board.id)?;
        Ok(Some(Listing {
            may_invite: in_browser
                && identity::credential_usable(
                    &conn,
                    issuer.credential_id.as_deref().unwrap_or_default(),
                    now,
                )?
                && offered.is_some()
                && holds_board(&held, &issuer.subject.id, now)
                && !people_manage(&held, now),
            provider: offered.map(|(_, provider)| provider.label),
            invites,
        }))
    }

    pub(crate) fn cancel_person_invite(
        &self,
        board: &BoardRef,
        by: &str,
        issuer: &IssuerSpec,
        id: &str,
    ) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        require_usable(&tx, issuer.credential_id.as_deref(), now)?;
        let held: Vec<Grant> = grants::list(&tx, Some(board.id))?
            .into_iter()
            .map(|stored| stored.grant)
            .collect();
        let ceilings: Vec<_> = issuer.ceilings.iter().collect();
        crate::grants::authority(
            &held,
            &Issuer {
                subject: &issuer.subject,
                ceilings: &ceilings,
                derived: issuer.derived,
            },
            &Pattern::Board,
            Verbs::NONE,
            now,
        )
        .map_err(grants::refused)?;
        let found = sweep(&tx, now)?
            .into_iter()
            .find(|invite| invite.id == id && invite.board_id == board.id);
        let Some(invite) = found else {
            return Err(InviteFailure::NoSuchInvite.into());
        };
        end(&tx, &invite, Reason::Cancelled, Some(by), now)?;
        tx.commit()?;
        Ok(())
    }
}
