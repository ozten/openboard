//! Grants in the database: the schema, the access mode of the instance,
//! the grants a new board starts with, and the snapshot requests are
//! authorized against. The rules themselves are in [`crate::grants`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};

use crate::authz::Action;
use crate::grants::{Grant, Grantee, Group, Pattern, Verbs};
use crate::identity;
use crate::limits::NameBudget;
use crate::names::{self, board_key};
use crate::time::now_ms;

mod history;
use super::person_invites;
pub(crate) use history::{Entry as PastEntry, History};

/// From `user_version` 4 to 5: grants. A removed grant keeps its row, with
/// who removed it and when, so the table is also the log of grant changes.
pub(crate) const MIGRATE_V4_TO_V5: &str = "
CREATE TABLE grants (
    id          TEXT PRIMARY KEY,
    board_id    INTEGER NOT NULL REFERENCES boards(id),
    pattern     TEXT NOT NULL,
    grantee     TEXT NOT NULL,
    verbs       TEXT NOT NULL,
    expires_ms  INTEGER,
    created_by  TEXT NOT NULL,
    created_ms  INTEGER NOT NULL,
    removed_by  TEXT,
    removed_ms  INTEGER
);
CREATE INDEX grants_by_board ON grants(board_id) WHERE removed_ms IS NULL;
ALTER TABLE credentials ADD COLUMN parent_id TEXT REFERENCES credentials(id);
ALTER TABLE credentials ADD COLUMN board TEXT;
ALTER TABLE credentials ADD COLUMN scope TEXT;
ALTER TABLE credentials ADD COLUMN profile TEXT;
CREATE INDEX credentials_by_parent ON credentials(parent_id) WHERE parent_id IS NOT NULL;
ALTER TABLE channels ADD COLUMN intake INTEGER NOT NULL DEFAULT 0;
CREATE TABLE profile_limits (
    principal_id TEXT NOT NULL REFERENCES principals(id),
    board_id     INTEGER NOT NULL REFERENCES boards(id),
    profile      TEXT NOT NULL,
    scope        TEXT NOT NULL,
    set_ms       INTEGER NOT NULL,
    PRIMARY KEY (principal_id, board_id, profile)
);
";

/// From `user_version` 13 to 14: which grant a change replaced, and the
/// indexes the history is read by. Earlier changes stay a removal and an
/// addition.
pub(crate) const MIGRATE_V13_TO_V14: &str = "
ALTER TABLE grants ADD COLUMN replaces TEXT;
CREATE INDEX grants_by_creation ON grants(board_id, created_ms);
CREATE INDEX grants_by_removal ON grants(board_id, removed_ms) WHERE removed_ms IS NOT NULL;
CREATE INDEX grants_by_replaced ON grants(replaces) WHERE replaces IS NOT NULL;
CREATE INDEX grants_by_pattern ON grants(board_id, pattern);
";

/// The `meta` key of the instance's access mode.
pub(crate) const META_ACCESS: &str = "access";

/// Who `created_by` and `removed_by` name for a change made through
/// `openboard admin` on the data directory, or by a migration.
pub(crate) const OPERATOR: &str = "operator";

/// How open an instance is to the principals enrolled on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Default deny (Z1). Only the operator creates boards, and a new board
    /// admits only its creator.
    Closed,
    /// Any enrolled agent or person may create a board, and every board
    /// starts admitting all agents and people. What a board from before M4
    /// gets on upgrade.
    Open,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Closed => "closed",
            Access::Open => "open",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "closed" => Some(Access::Closed),
            "open" => Some(Access::Open),
            _ => None,
        }
    }
}

/// The verbs all agents and all people hold on every board of an open
/// instance.
pub(crate) const OPEN_VERBS: &str = "read,post,react,label,create,task";

pub(crate) fn access(conn: &Connection) -> rusqlite::Result<Access> {
    Ok(identity::meta_get(conn, META_ACCESS)?
        .as_deref()
        .and_then(Access::parse)
        .unwrap_or(Access::Closed))
}

pub(crate) fn set_access(conn: &Connection, access: Access) -> rusqlite::Result<()> {
    identity::meta_set(conn, META_ACCESS, access.as_str())
}

/// Whether the instance has recorded an access mode yet.
pub(crate) fn access_recorded(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(identity::meta_get(conn, META_ACCESS)?.is_some())
}

/// The migration to version 5: today's access, kept. Every board gets the
/// open grants, and the instance becomes open, so boards created later
/// admit everyone too.
pub(crate) fn migrate_v4_to_v5(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(MIGRATE_V4_TO_V5)?;
    let boards: Vec<i64> = conn
        .prepare("SELECT id FROM boards ORDER BY id")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for board in boards {
        insert_open_grants(conn, board)?;
    }
    set_access(conn, Access::Open)
}

fn insert_open_grants(conn: &Connection, board_id: i64) -> rusqlite::Result<()> {
    let verbs = Verbs::parse(OPEN_VERBS).expect("the open verbs parse");
    for group in [Group::Agents, Group::People] {
        insert(
            conn,
            board_id,
            &Pattern::Board,
            &Grantee::Group(group),
            verbs,
            None,
            OPERATOR,
        )?;
    }
    Ok(())
}

/// The grants a board starts with when it is created now: its creator, if
/// one is named, gets `all` at `*`; on an open instance all agents and
/// people get the open verbs.
pub(crate) fn board_created(
    conn: &Connection,
    board_id: i64,
    creator: Option<(&str, &str)>,
) -> rusqlite::Result<()> {
    if let Some((principal_id, handle)) = creator {
        insert(
            conn,
            board_id,
            &Pattern::Board,
            &Grantee::Principal(principal_id.to_owned()),
            Verbs::all(),
            None,
            handle,
        )?;
    }
    if access(conn)? == Access::Open {
        insert_open_grants(conn, board_id)?;
    }
    Ok(())
}

/// Writes a grant and returns its ID.
pub(crate) fn insert(
    conn: &Connection,
    board_id: i64,
    pattern: &Pattern,
    grantee: &Grantee,
    verbs: Verbs,
    expires_ms: Option<i64>,
    created_by: &str,
) -> rusqlite::Result<String> {
    let hex: String = conn.query_row("SELECT lower(hex(randomblob(8)))", [], |row| row.get(0))?;
    let id = format!("grt_{hex}");
    conn.execute(
        "INSERT INTO grants (id, board_id, pattern, grantee, verbs, expires_ms, created_by, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id,
            board_id,
            pattern.to_string(),
            grantee_text(grantee),
            verbs.to_string(),
            expires_ms,
            created_by,
            now_ms()
        ],
    )?;
    Ok(id)
}

/// Marks a grant removed. Returns false when there is no such grant on the
/// board, or it was removed already.
pub(crate) fn remove(
    conn: &Connection,
    board_id: i64,
    id: &str,
    removed_by: &str,
) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "UPDATE grants SET removed_by = ?1, removed_ms = ?2
         WHERE id = ?3 AND board_id = ?4 AND removed_ms IS NULL",
        params![removed_by, now_ms(), id, board_id],
    )? == 1)
}

fn record_replaced(conn: &Connection, id: &str, replaced: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE grants SET replaces = ?1 WHERE id = ?2",
        [replaced, id],
    )?;
    Ok(())
}

fn grantee_text(grantee: &Grantee) -> String {
    match grantee {
        Grantee::Principal(id) => format!("principal:{id}"),
        Grantee::Group(group) => format!("group:{}", group.name()),
        Grantee::Everyone => "everyone".to_owned(),
    }
}

fn grantee_from(text: &str) -> Option<Grantee> {
    if text == "everyone" {
        return Some(Grantee::Everyone);
    }
    if let Some(id) = text.strip_prefix("principal:") {
        return Some(Grantee::Principal(id.to_owned()));
    }
    text.strip_prefix("group:")
        .and_then(Group::parse)
        .map(Grantee::Group)
}

/// A grant as stored, with who made it.
#[derive(Debug, Clone)]
pub(crate) struct StoredGrant {
    pub grant: Grant,
    pub board: String,
    /// The handle of the grantee principal, for a grant to one.
    pub grantee_handle: Option<String>,
    pub created_by: String,
    pub created_ms: i64,
}

/// The grants that are not removed, of one board or of every board,
/// oldest first. Expired grants are included: [`Grant::is_active`] tells.
pub(crate) fn list(conn: &Connection, board_id: Option<i64>) -> rusqlite::Result<Vec<StoredGrant>> {
    let mut statement = conn.prepare(
        "SELECT g.id, b.name, g.pattern, g.grantee, g.verbs, g.expires_ms, g.created_by,
                g.created_ms, p.handle
         FROM grants g
         JOIN boards b ON b.id = g.board_id
         LEFT JOIN principals p
           ON p.id = CASE WHEN g.grantee GLOB 'principal:*' THEN substr(g.grantee, 11) END
         WHERE g.removed_ms IS NULL AND (?1 IS NULL OR g.board_id = ?1)
         ORDER BY g.created_ms, g.rowid",
    )?;
    let rows = statement.query_map([board_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, Option<i64>>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, i64>(7)?,
            row.get::<_, Option<String>>(8)?,
        ))
    })?;
    let mut grants = Vec::new();
    for row in rows {
        let (id, board, pattern, grantee, verbs, expires_ms, created_by, created_ms, handle) = row?;
        // A row that does not parse is skipped rather than trusted: a grant
        // that cannot be read gives nothing.
        let (Ok(pattern), Some(grantee), Ok(verbs)) = (
            Pattern::parse(&pattern, names::validate_channel),
            grantee_from(&grantee),
            Verbs::parse(&verbs),
        ) else {
            continue;
        };
        grants.push(StoredGrant {
            grant: Grant {
                id,
                pattern,
                grantee,
                verbs,
                expires_at: expires_ms,
            },
            board,
            grantee_handle: handle,
            created_by,
            created_ms,
        });
    }
    Ok(grants)
}

/// Every board's grants and the instance's access mode, as requests are
/// authorized against them. Cheap to clone.
#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    pub access: Access,
    /// By board key.
    pub boards: Arc<HashMap<String, Vec<Grant>>>,
}

impl Snapshot {
    /// Whether the board exists.
    pub(crate) fn has_board(&self, board: &str) -> bool {
        self.boards.contains_key(&board_key(board))
    }

    pub(crate) fn grants(&self, board: &str) -> &[Grant] {
        self.boards
            .get(&board_key(board))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

pub(crate) fn snapshot(conn: &Connection) -> rusqlite::Result<Snapshot> {
    let mut boards: HashMap<String, Vec<Grant>> = HashMap::new();
    // Every board, so that one without grants is told apart from one that
    // does not exist.
    let names: Vec<String> = conn
        .prepare("SELECT name FROM boards")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for name in names {
        boards.entry(board_key(&name)).or_default();
    }
    for stored in list(conn, None)? {
        boards
            .entry(board_key(&stored.board))
            .or_default()
            .push(stored.grant);
    }
    Ok(Snapshot {
        access: access(conn)?,
        boards: Arc::new(boards),
    })
}

/// The principal with this handle, compared as handles are.
pub(crate) fn principal_by_handle(
    conn: &Connection,
    handle: &str,
) -> rusqlite::Result<Option<(String, openboard_api::ActorKind, String)>> {
    conn.query_row(
        "SELECT id, kind, handle FROM principals WHERE handle_key = ?1",
        [names::handle_key(handle)],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        },
    )
    .optional()
    .map(|found| {
        found.and_then(|(id, kind, handle)| {
            identity::parse_actor_kind(&kind).map(|kind| (id, kind, handle))
        })
    })
}

/// What [`remove_principal`] did, by grant ID.
#[derive(Debug, Default)]
pub(crate) struct Removal {
    pub removed: Vec<String>,
    /// The principal's grants in force afterwards.
    pub kept: Vec<String>,
}

/// Takes the grants of `principal_id` off every board. At a pattern where
/// they hold it below what its kind gets from group and `everyone` grants,
/// each stays with the verbs the kind always gets there, and its own end.
pub(crate) fn remove_principal(
    conn: &Connection,
    principal_id: &str,
    now: i64,
) -> rusqlite::Result<Removal> {
    // Offline operator commands can open databases before migration.
    if !conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'grants')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(Removal::default());
    }
    let records_replaced: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('grants') WHERE name = 'replaces')",
        [],
        |row| row.get(0),
    )?;
    let Some(kind) = principal_kind(conn, principal_id)? else {
        return Ok(Removal::default());
    };
    let subject = crate::grants::Subject {
        id: principal_id.to_owned(),
        kind,
    };
    let own = Grantee::Principal(principal_id.to_owned());
    let boards: Vec<i64> = conn
        .prepare("SELECT id FROM boards ORDER BY id")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut removed = Vec::new();
    for board_id in boards {
        person_invites::end_lapsed(conn, board_id, OPERATOR, now)?;
        let (principals, general): (Vec<Grant>, Vec<Grant>) = list(conn, Some(board_id))?
            .into_iter()
            .map(|stored| stored.grant)
            .filter(|grant| grant.is_active(now))
            .partition(|grant| matches!(grant.grantee, Grantee::Principal(_)));
        let mut places: Vec<(Pattern, Vec<Grant>)> = Vec::new();
        for grant in principals.into_iter().filter(|grant| grant.grantee == own) {
            match places.iter_mut().find(|(place, _)| *place == grant.pattern) {
                Some((_, held)) => held.push(grant),
                None => places.push((grant.pattern.clone(), vec![grant])),
            }
        }
        for (pattern, held) in places {
            let at = crate::grants::probe(&pattern);
            let ends = |grants: &[Grant]| -> Vec<i64> {
                grants
                    .iter()
                    .filter_map(|grant| grant.expires_at)
                    .filter(|end| *end > now)
                    .collect()
            };
            let mut held_down = held.iter().any(|grant| grant.verbs.is_empty());
            let mut always = Verbs::all();
            for moment in [vec![now], ends(&held), ends(&general)].concat() {
                let given = crate::grants::evaluate(&general, &subject, &at, moment).verbs;
                always = always.intersect(given);
                let mut active = held
                    .iter()
                    .filter(|grant| grant.is_active(moment))
                    .peekable();
                if active.peek().is_some() {
                    let union = active.fold(Verbs::NONE, |set, grant| set.union(grant.verbs));
                    held_down |= !union.contains_all(given);
                }
            }
            for grant in &held {
                let keep = held_down.then(|| grant.verbs.intersect(always));
                if keep == Some(grant.verbs) {
                    continue;
                }
                remove(conn, board_id, &grant.id, OPERATOR)?;
                removed.push(grant.id.clone());
                if let Some(keep) = keep {
                    let id = insert(
                        conn,
                        board_id,
                        &pattern,
                        &own,
                        keep,
                        grant.expires_at,
                        OPERATOR,
                    )?;
                    if records_replaced {
                        record_replaced(conn, &id, &grant.id)?;
                    }
                }
            }
        }
        person_invites::end_lapsed(conn, board_id, OPERATOR, now)?;
    }
    let kept = list(conn, None)?
        .into_iter()
        .map(|stored| stored.grant)
        .filter(|grant| grant.grantee == own && grant.is_active(now))
        .map(|grant| grant.id)
        .collect();
    Ok(Removal { removed, kept })
}

/// The most principals a preview names besides the grantee and the caller.
const MAX_OTHERS: usize = 50;

fn principal_kind(
    conn: &Connection,
    id: &str,
) -> rusqlite::Result<Option<openboard_api::ActorKind>> {
    conn.prepare_cached("SELECT kind FROM principals WHERE id = ?1")?
        .query_row([id], |row| row.get::<_, String>(0))
        .optional()
        .map(|kind| kind.and_then(|kind| identity::parse_actor_kind(&kind)))
}

/// [`crate::grants::unmanaged_from`] for a change just applied, counting only
/// the managers that can still act.
fn unmanaged_from(conn: &Connection, applied: &Applied, now: i64) -> rusqlite::Result<Option<i64>> {
    let pattern = &applied.grant.grant.pattern;
    if *pattern != Pattern::Board {
        return Ok(None);
    }
    let able = identity::principals_able_to_act(conn, now)?;
    let ids: HashSet<&str> = able.iter().map(|(id, _)| id.as_str()).collect();
    Ok(crate::grants::unmanaged_from(
        &applied.before,
        &applied.after,
        pattern,
        now,
        |grantee| match grantee {
            Grantee::Principal(id) => ids.contains(id.as_str()),
            Grantee::Group(group) => able.iter().any(|(_, kind)| group.has(*kind)),
            Grantee::Everyone => false,
        },
    ))
}

/// Whether any active grant on any board gives `grant.manage`.
pub(crate) fn anyone_manages(conn: &Connection) -> rusqlite::Result<bool> {
    let now = now_ms();
    Ok(list(conn, None)?.iter().any(|stored| {
        stored.grant.is_active(now)
            && stored.grant.grantee != Grantee::Everyone
            && stored
                .grant
                .verbs
                .contains(crate::grants::Verb::GrantManage)
    }))
}

/// Who a grant is for, as a request names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Who {
    Handle(String),
    Group(Group),
    Everyone,
}

impl Who {
    pub(crate) fn parse(raw: &str) -> Self {
        if raw == "everyone" {
            return Who::Everyone;
        }
        match Group::parse(raw) {
            Some(group) => Who::Group(group),
            None => Who::Handle(raw.to_owned()),
        }
    }
}

/// The caller changing grants, as the store checks it.
#[derive(Debug, Clone)]
pub(crate) struct IssuerSpec {
    pub subject: crate::grants::Subject,
    /// The ceilings that apply on this board.
    pub ceilings: Vec<crate::grants::Ceiling>,
    pub derived: bool,
    /// `None` on a local board, which has no credentials.
    pub credential_id: Option<String>,
}

impl IssuerSpec {
    fn check<'a, T>(&self, work: impl FnOnce(&crate::grants::Issuer<'_>) -> T + 'a) -> T {
        let ceilings: Vec<&crate::grants::Ceiling> = self.ceilings.iter().collect();
        work(&crate::grants::Issuer {
            subject: &self.subject,
            ceilings: &ceilings,
            derived: self.derived,
        })
    }
}

/// Why a grant change or a channel creation was refused.
#[derive(Debug)]
pub(crate) enum GrantFailure {
    /// The grant breaks a rule every grant obeys, or the request is not one
    /// a grant change can be made with.
    Invalid(crate::grants::GrantError),
    /// The caller lacks the authority.
    NoAuthority(crate::grants::GrantError),
    NoSuchPrincipal(String),
    NoSuchGrant,
    /// The channel, or one under it, exists, or a grant reaches it.
    ChannelExists,
    /// The change was to be made only if somebody still manages the board.
    LeavesUnmanaged,
}

pub(super) fn refused(error: crate::grants::GrantError) -> super::StoreError {
    use crate::grants::GrantError as E;
    super::StoreError::Grant(match error {
        E::DerivedToken | E::NoAuthority { .. } | E::OutlivesAuthority { .. } => {
            GrantFailure::NoAuthority(error)
        }
        E::NoSuchGrant => GrantFailure::NoSuchGrant,
        E::AlreadyReached => GrantFailure::ChannelExists,
        other => GrantFailure::Invalid(other),
    })
}

/// A change of grants, as a request asks for it.
#[derive(Debug, Clone)]
pub(crate) enum GrantRequest {
    Add {
        pattern: Pattern,
        who: Who,
        verbs: Verbs,
        expires_at: Option<i64>,
    },
    Change {
        id: String,
        /// `None` keeps the verbs.
        verbs: Option<Verbs>,
        /// `None` keeps the end.
        expires_at: Option<Option<i64>>,
    },
    Remove {
        id: String,
    },
}

/// A change of grants just made.
#[derive(Debug)]
pub(crate) struct GrantOutcome {
    /// The grant added or removed, or the one that replaced the changed one.
    pub grant: StoredGrant,
    pub authorized_by: String,
    /// The notices posted (Z9), and the event position of the last one.
    pub notices: Vec<String>,
    pub seq: Option<i64>,
}

/// One principal's access now, or from a later moment.
#[derive(Debug)]
pub(crate) struct Entry {
    pub who: String,
    /// `None` for now.
    pub at: Option<i64>,
    /// When the change makes no difference now, the first moment it does.
    pub until: Option<i64>,
    pub effect: crate::grants::Effect,
}

/// The most later moments a preview lists for one principal.
const MAX_LATER: usize = 5;

/// What a change of grants would do.
#[derive(Debug)]
pub(crate) struct GrantForecast {
    /// Where the grant added, changed or removed applies.
    pub pattern: Pattern,
    pub effects: Vec<Entry>,
    /// Whose later moments go on past those listed.
    pub more_later: Vec<String>,
    pub ending: Vec<(String, crate::grants::Effect)>,
    pub others_affected: bool,
    pub opens_reading: bool,
    pub loses_read: bool,
    pub loses_manage: bool,
    /// From when nobody would manage the whole board, and whether at once.
    pub unmanaged: Option<(i64, bool)>,
}

/// A change as worked out while the database is held, with the names and
/// kinds needed to say what it does.
struct Draft {
    applied: Applied,
    now: i64,
    /// The principal the grant is for, when it is for one.
    grantee: Option<crate::grants::Subject>,
    /// The other principals but the caller holding an active grant whose
    /// pattern contains the changed one or lies inside it, by handle.
    others: BTreeMap<(String, String), Other>,
    unmanaged_from: Option<i64>,
}

struct Other {
    kind: openboard_api::ActorKind,
    /// The patterns of those grants.
    places: Vec<Pattern>,
}

impl Draft {
    fn read(conn: &Connection, applied: Applied, caller: &str, now: i64) -> super::Result<Self> {
        let grant = &applied.grant.grant;
        let grantee = match &grant.grantee {
            Grantee::Principal(id) => {
                principal_kind(conn, id)?.map(|kind| crate::grants::Subject {
                    id: id.clone(),
                    kind,
                })
            }
            _ => None,
        };
        let pattern = &grant.pattern;
        let mut places: BTreeMap<(String, String), Vec<Pattern>> = BTreeMap::new();
        for stored in applied.stored.iter().chain([&applied.grant]) {
            let Grantee::Principal(id) = &stored.grant.grantee else {
                continue;
            };
            let related =
                stored.grant.pattern.contains(pattern) || pattern.contains(&stored.grant.pattern);
            let own = grant.grantee == stored.grant.grantee;
            if related && !own && id != caller && stored.grant.is_active(now) {
                let name = stored.grantee_handle.as_ref().unwrap_or(id);
                places
                    .entry((name.clone(), id.clone()))
                    .or_default()
                    .push(stored.grant.pattern.clone());
            }
        }
        let mut others = BTreeMap::new();
        for ((name, id), places) in places {
            if let Some(kind) = principal_kind(conn, &id)? {
                others.insert((name, id), Other { kind, places });
            }
        }
        let unmanaged_from = unmanaged_from(conn, &applied, now)?;
        Ok(Draft {
            applied,
            now,
            grantee,
            others,
            unmanaged_from,
        })
    }

    /// What the change does. The grantee is always listed, the caller if
    /// affected, and each other affected principal whose grants the caller
    /// all sees, up to [`MAX_OTHERS`].
    fn forecast(self, by: &super::Writer, issuer: &IssuerSpec, removes: bool) -> GrantForecast {
        use crate::grants::{self as rules, Comparison, Subject, Verb};
        use openboard_api::ActorKind;
        let Draft {
            applied,
            now,
            grantee,
            others,
            unmanaged_from,
        } = self;
        let (before, after) = (&applied.before, &applied.after);
        let grant = &applied.grant.grant;
        let pattern = &grant.pattern;
        let end = grant.expires_at.filter(|_| !removes);
        let comparison = Comparison::new(before, after, pattern);
        let mut effects = Vec::new();
        let mut ending = Vec::new();
        let mut more_later = Vec::new();
        let mut list = |who: &str, subject: &Subject, is_grantee: bool| {
            let judged = comparison.judge(subject, now);
            let shown = |effect: &rules::Effect| is_grantee || effect.before != effect.after;
            let at_present = judged.now();
            let at_end = end.and_then(|end| judged.ending(end)).filter(shown);
            if shown(&at_present) {
                let same = at_present.before == at_present.after;
                effects.push(Entry {
                    who: who.to_owned(),
                    at: None,
                    until: judged.later().next().filter(|_| same).map(|(at, _)| at),
                    effect: at_present,
                });
            }
            // The ending entry already says what follows the grant's own end
            // when nothing differs from then on, or the difference is that.
            let said = |(at, effect): &(i64, rules::Effect)| {
                Some(*at) == end
                    && at_end.is_some_and(|ends| effect.before == effect.after || ends == *effect)
            };
            let mut later = judged.later().filter(|moment| !said(moment));
            effects.extend(later.by_ref().take(MAX_LATER).map(|(at, effect)| Entry {
                who: who.to_owned(),
                at: Some(at),
                until: None,
                effect,
            }));
            if later.next().is_some() {
                more_later.push(who.to_owned());
            }
            ending.extend(at_end.map(|effect| (who.to_owned(), effect)));
        };

        let group_of = |kind| match kind {
            ActorKind::Person => "people",
            ActorKind::Agent => "agents",
            _ => "services",
        };
        for subject in rules::subjects_of(&grant.grantee, grantee.as_ref()) {
            let who = match grant.grantee {
                Grantee::Everyone => group_of(subject.kind).to_owned(),
                _ => grantee_name(&applied.grant),
            };
            list(&who, &subject, true);
        }
        let caller = &issuer.subject;
        let is_grantee = grantee.as_ref().is_some_and(|one| one.id == caller.id);
        let own = comparison.judge(caller, now);
        if !is_grantee && own.affected() {
            list(&by.actor.handle, caller, false);
        }

        let managing: Vec<Grant> = before
            .iter()
            .filter(|grant| grant.verbs.contains(Verb::GrantManage))
            .cloned()
            .collect();
        let mut managed: HashMap<Pattern, bool> = HashMap::new();
        let mut sees = |place: &Pattern| {
            *managed.entry(place.clone()).or_insert_with(|| {
                issuer
                    .check(|iss| rules::authority(&managing, iss, place, Verbs::NONE, now).is_ok())
            })
        };
        let mut named = 0;
        let mut others_affected = false;
        for ((name, id), other) in others {
            let nameable = named < MAX_OTHERS && other.places.iter().all(&mut sees);
            if !nameable && others_affected {
                if named == MAX_OTHERS {
                    break;
                }
                continue;
            }
            let subject = Subject {
                id,
                kind: other.kind,
            };
            if !comparison.judge(&subject, now).affected() {
                continue;
            }
            if nameable {
                named += 1;
                list(&name, &subject, false);
            } else {
                others_affected = true;
            }
        }

        GrantForecast {
            pattern: pattern.clone(),
            effects,
            more_later,
            ending,
            others_affected,
            opens_reading: own.opens_reading(),
            loses_read: own.ever(|was, is| was.contains(Verb::Read) && !is.contains(Verb::Read)),
            loses_manage: issuer.check(|iss| rules::loses_manage(before, after, iss, pattern, now)),
            unmanaged: unmanaged_from.map(|from| (from, from <= now)),
        }
    }
}

/// A change checked and written in a transaction that is not committed yet.
struct Applied {
    /// The grants before the change, as stored.
    stored: Vec<StoredGrant>,
    before: Vec<Grant>,
    after: Vec<Grant>,
    /// The grant added, the replacement, or the one removed.
    grant: StoredGrant,
    /// The grant a change replaced.
    replaced: Option<StoredGrant>,
    authorized_by: String,
}

/// Checks `request` against the grants as they are in `tx` and writes it.
fn apply(
    tx: &Connection,
    board_id: i64,
    by: &super::Writer,
    issuer: &IssuerSpec,
    request: &GrantRequest,
    names: &NameBudget<'_>,
    now: i64,
) -> super::Result<Applied> {
    super::require_usable(tx, issuer.credential_id.as_deref(), now)?;
    let stored = board_grants(tx, board_id)?;
    let before: Vec<Grant> = stored.iter().map(|stored| stored.grant.clone()).collect();
    let find = |id: &str| stored.iter().find(|stored| stored.grant.id == id).cloned();
    let missing = || super::StoreError::Grant(GrantFailure::NoSuchGrant);
    let read_back = |id: &str| -> super::Result<StoredGrant> {
        board_grants(tx, board_id)?
            .into_iter()
            .find(|stored| stored.grant.id == id)
            .ok_or_else(|| super::StoreError::Other("the new grant vanished".to_owned()))
    };
    let write = |grant: &Grant| {
        insert(
            tx,
            board_id,
            &grant.pattern,
            &grant.grantee,
            grant.verbs,
            grant.expires_at,
            &by.actor.handle,
        )
    };
    let mut after = before.clone();
    let (authorized_by, grant, replaced) = match request {
        GrantRequest::Add {
            pattern,
            who,
            verbs,
            expires_at,
        } => {
            let grantee = match who {
                Who::Everyone => Grantee::Everyone,
                Who::Group(group) => Grantee::Group(*group),
                Who::Handle(handle) => {
                    let found = names.find::<_, super::StoreError>(|| {
                        let found = principal_by_handle(tx, handle)?;
                        if found.is_none() {
                            // Authority is judged before saying that there
                            // is no such name.
                            issuer
                                .check(|iss| {
                                    crate::grants::check_issue(
                                        &before,
                                        iss,
                                        pattern,
                                        *verbs,
                                        *expires_at,
                                        now,
                                    )
                                    .map(drop)
                                })
                                .map_err(refused)?;
                        }
                        Ok(found)
                    })?;
                    let Some((id, _, _)) = found else {
                        return Err(super::StoreError::Grant(GrantFailure::NoSuchPrincipal(
                            handle.clone(),
                        )));
                    };
                    Grantee::Principal(id)
                }
            };
            let mut new = Grant {
                id: String::new(),
                pattern: pattern.clone(),
                grantee,
                verbs: *verbs,
                expires_at: *expires_at,
            };
            let authorized_by = issuer
                .check(|iss| {
                    crate::grants::check_add(&before, iss, &new, now).map(|g| g.id.clone())
                })
                .map_err(refused)?;
            new.id = write(&new)?;
            let grant = read_back(&new.id)?;
            after.push(new);
            (authorized_by, grant, None)
        }
        GrantRequest::Change {
            id,
            verbs,
            expires_at,
        } => {
            let old = find(id).ok_or_else(missing)?;
            let mut new = Grant {
                verbs: verbs.unwrap_or(old.grant.verbs),
                expires_at: expires_at.unwrap_or(old.grant.expires_at),
                ..old.grant.clone()
            };
            let authorized_by = issuer
                .check(|iss| {
                    crate::grants::check_change(&before, iss, id, new.verbs, new.expires_at, now)
                        .map(|g| g.id.clone())
                })
                .map_err(refused)?;
            remove(tx, board_id, id, &by.actor.handle)?;
            new.id = write(&new)?;
            record_replaced(tx, &new.id, id)?;
            let grant = read_back(&new.id)?;
            after.retain(|grant| grant.id != *id);
            after.push(new);
            (authorized_by, grant, Some(old))
        }
        GrantRequest::Remove { id } => {
            let authorized_by = issuer
                .check(|iss| {
                    crate::grants::check_remove(&before, iss, id, now).map(|g| g.id.clone())
                })
                .map_err(refused)?;
            let old = find(id).ok_or_else(missing)?;
            remove(tx, board_id, id, &by.actor.handle)?;
            after.retain(|grant| grant.id != *id);
            (authorized_by, old, None)
        }
    };
    Ok(Applied {
        stored,
        before,
        after,
        grant,
        replaced,
        authorized_by,
    })
}

/// The name of a grant's grantee, as requests give it.
pub(crate) fn grantee_name(stored: &StoredGrant) -> String {
    match &stored.grant.grantee {
        Grantee::Principal(id) => stored.grantee_handle.clone().unwrap_or_else(|| id.clone()),
        Grantee::Group(group) => group.name().to_owned(),
        Grantee::Everyone => "everyone".to_owned(),
    }
}

/// Whether `issuer` may see and manage grants at `pattern`.
fn manages(held: &[Grant], issuer: &IssuerSpec, pattern: &Pattern, now: i64) -> bool {
    issuer.check(|iss| crate::grants::authority(held, iss, pattern, Verbs::NONE, now).is_ok())
}

/// Every pattern that can contain `pattern`.
fn at_and_above(pattern: &Pattern) -> Vec<Pattern> {
    let mut found = vec![Pattern::Board];
    if let Pattern::Channel(path) | Pattern::Subtree(path) = pattern {
        let ends = path.match_indices('/').map(|(end, _)| end);
        found.extend(
            ends.chain([path.len()])
                .map(|end| Pattern::Subtree(path[..end].to_owned())),
        );
    }
    if let Pattern::Channel(_) = pattern {
        found.push(pattern.clone());
    }
    found
}

/// The notice (Z9) for a change that opens channels to the one who made it.
fn notice_text(by: &str, request: &GrantRequest, applied: &Applied) -> String {
    let Applied {
        grant: stored,
        replaced,
        ..
    } = applied;
    let grant = &stored.grant;
    let (did, rest) = match (request, replaced) {
        (GrantRequest::Add { .. }, _) => (
            format!(
                "gave themselves {} at `{}` (grant {})",
                grant.verbs, grant.pattern, grant.id
            ),
            "grants themselves access to a channel",
        ),
        (GrantRequest::Change { .. }, Some(old)) => (
            format!(
                "changed grant {} to {} ({} for {} at `{}`)",
                old.grant.id,
                grant.id,
                grant.verbs,
                grantee_name(stored),
                grant.pattern
            ),
            "changes a grant and so gains access to a channel",
        ),
        _ => (
            format!(
                "removed grant {} ({} for {} at `{}`)",
                grant.id,
                grant.verbs,
                grantee_name(stored),
                grant.pattern
            ),
            "removes a grant and so gains access to a channel",
        ),
    };
    format!(
        "**Admin access:** {by} {did}, so they can read this channel, now or once a grant \
         ends. The board posts this notice whenever an administrator {rest}, and it cannot be turned off."
    )
}

/// A channel just created.
#[derive(Debug)]
pub(crate) struct ChannelMade {
    pub grants: Vec<StoredGrant>,
}

pub(super) fn lacking(
    conn: &Connection,
    board_id: i64,
    issuer: &IssuerSpec,
    path: &str,
    actions: &[Action],
    now: i64,
) -> rusqlite::Result<Verbs> {
    let held: Vec<Grant> = board_grants(conn, board_id)?
        .into_iter()
        .map(|stored| stored.grant)
        .collect();
    let ceilings: Vec<&crate::grants::Ceiling> = issuer.ceilings.iter().collect();
    let access = crate::grants::effective(&held, &issuer.subject, &ceilings, path, now);
    let needed = actions
        .iter()
        .filter_map(|action| action.needs())
        .fold(Verbs::NONE, Verbs::union);
    Ok(needed.minus(access.verbs))
}

fn require_held(
    conn: &Connection,
    board_id: i64,
    issuer: &IssuerSpec,
    path: &str,
    action: Action,
    now: i64,
) -> super::Result<()> {
    let missing = lacking(conn, board_id, issuer, path, &[action], now)?;
    if !missing.is_empty() {
        return Err(refused(crate::grants::GrantError::NoAuthority {
            pattern: Pattern::Channel(path.to_owned()),
            missing,
        }));
    }
    Ok(())
}

fn board_grants(conn: &Connection, board_id: i64) -> rusqlite::Result<Vec<StoredGrant>> {
    list(conn, Some(board_id))
}

fn channel_paths(conn: &Connection, board_id: i64) -> rusqlite::Result<Vec<String>> {
    conn.prepare("SELECT path FROM channels WHERE board_id = ?1 ORDER BY path")?
        .query_map([board_id], |row| row.get(0))?
        .collect()
}

/// Posts `text`, written as `by` and labelled `board.notice=access_granted`,
/// in every existing channel where the change `applied` opens reading to
/// `subject` (Z9). Returns the notice IDs and the last event position.
fn post_notices(
    tx: &Connection,
    board: &super::BoardRef,
    by: &super::Writer,
    subject: &crate::grants::Subject,
    applied: &Applied,
    now: i64,
    text: &str,
) -> super::Result<(Vec<String>, Option<i64>)> {
    use crate::grants::Comparison;
    let changed = &applied.grant.grant.pattern;
    let opens = |at: &Pattern| {
        Comparison::new(&applied.before, &applied.after, at)
            .judge(subject, now)
            .opens_reading()
    };
    let mut notices = Vec::new();
    let mut seq = None;
    // What differs in a channel differs at the changed pattern too.
    if !opens(changed) {
        return Ok((notices, seq));
    }
    for channel in channel_paths(tx, board.id)? {
        if !changed.matches(&channel) || !opens(&Pattern::Channel(channel.clone())) {
            continue;
        }
        let inserted = super::insert_message(
            tx,
            board,
            &channel,
            None,
            by,
            text,
            &super::MentionInput {
                candidates: Vec::new(),
                local: false,
            },
            &NameBudget::unlimited(),
        )?;
        tx.execute(
            "INSERT INTO labels (message_id, thread_id, key, value) VALUES (?1, ?1, ?2, ?3)",
            params![
                inserted.id,
                openboard_api::grants::NOTICE_LABEL,
                openboard_api::grants::NOTICE_ACCESS_GRANTED
            ],
        )?;
        seq = Some(inserted.seq);
        notices.push(inserted.id);
    }
    Ok((notices, seq))
}

impl super::Store {
    /// Adds, changes or removes a grant of `board` for `by`, checked against
    /// the grants as they are in the same transaction. A change that gives
    /// its own issuer `read` in an existing channel it could not read posts a
    /// notice there (Z9). With `managed_until`, a change or removal that would
    /// leave nobody managing the whole board before that moment is refused.
    pub(crate) fn change_grants(
        &self,
        board: &super::BoardRef,
        by: &super::Writer,
        issuer: &IssuerSpec,
        request: &GrantRequest,
        names: &NameBudget<'_>,
        managed_until: Option<i64>,
    ) -> super::Result<GrantOutcome> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = now_ms();
        person_invites::end_lapsed(&tx, board.id, &by.actor.handle, now)?;
        let applied = apply(&tx, board.id, by, issuer, request, names, now)?;
        person_invites::end_lapsed(&tx, board.id, &by.actor.handle, now)?;
        if let Some(until) = managed_until {
            if unmanaged_from(&tx, &applied, now)?.is_some_and(|from| from < until) {
                return Err(super::StoreError::Grant(GrantFailure::LeavesUnmanaged));
            }
        }
        let text = notice_text(&by.actor.handle, request, &applied);
        let (notices, seq) = post_notices(&tx, board, by, &issuer.subject, &applied, now, &text)?;
        tx.commit()?;
        Ok(GrantOutcome {
            grant: applied.grant,
            authorized_by: applied.authorized_by,
            notices,
            seq,
        })
    }

    /// What [`Store::change_grants`] would do, or why it would be refused.
    /// The transaction it works in is rolled back, and the database is free
    /// again before the effect is worked out.
    pub(crate) fn preview_grants(
        &self,
        board: &super::BoardRef,
        by: &super::Writer,
        issuer: &IssuerSpec,
        request: &GrantRequest,
        names: &NameBudget<'_>,
    ) -> super::Result<GrantForecast> {
        let draft = {
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_ms();
            let applied = apply(&tx, board.id, by, issuer, request, names, now)?;
            Draft::read(&tx, applied, &issuer.subject.id, now)?
        };
        let removes = matches!(request, GrantRequest::Remove { .. });
        Ok(draft.forecast(by, issuer, removes))
    }

    /// The grants of `board` that `issuer` may manage.
    pub(crate) fn manageable_grants(
        &self,
        board: &super::BoardRef,
        issuer: &IssuerSpec,
    ) -> super::Result<Vec<StoredGrant>> {
        let stored = board_grants(&self.conn(), board.id)?;
        let held: Vec<Grant> = stored.iter().map(|stored| stored.grant.clone()).collect();
        let now = now_ms();
        Ok(stored
            .into_iter()
            .filter(|stored| manages(&held, issuer, &stored.grant.pattern, now))
            .collect())
    }

    /// Up to `limit` entries of the history of `board`'s grants at patterns
    /// `issuer` may manage now, newest first, those after the entry `after`.
    /// `None` when `after` names no entry.
    pub(crate) fn grant_history(
        &self,
        board: &super::BoardRef,
        issuer: &IssuerSpec,
        after: Option<&str>,
        limit: u32,
    ) -> super::Result<Option<History>> {
        let conn = self.conn();
        let now = now_ms();
        let held: Vec<Grant> = if issuer.derived {
            Vec::new()
        } else {
            board_grants(&conn, board.id)?
                .into_iter()
                .map(|stored| stored.grant)
                .filter(|grant| crate::grants::can_authorize(grant, &issuer.subject, now))
                .collect()
        };
        let manages_now = !held.is_empty();
        let mut held_at: HashMap<Pattern, Vec<Grant>> = HashMap::new();
        for grant in held {
            held_at
                .entry(grant.pattern.clone())
                .or_default()
                .push(grant);
        }
        let visible = |pattern: &Pattern| {
            let near: Vec<Grant> = at_and_above(pattern)
                .iter()
                .filter_map(|at| held_at.get(at))
                .flatten()
                .cloned()
                .collect();
            manages(&near, issuer, pattern, now)
        };
        history::read(&conn, board.id, after, limit, manages_now, visible)
    }

    /// The principal with this handle, as a subject of grants, with its
    /// handle as stored.
    pub(crate) fn principal_named(
        &self,
        handle: &str,
        names: &NameBudget<'_>,
    ) -> super::Result<Option<(crate::grants::Subject, String)>> {
        let conn = self.conn();
        Ok(names
            .find::<_, super::StoreError>(|| Ok(principal_by_handle(&conn, handle)?))?
            .map(|(id, kind, handle)| (crate::grants::Subject { id, kind }, handle)))
    }

    /// The grants of `board`, all of them.
    /// Limits profile `profile` of `principal_id` on `board` to `scope`
    /// (A8), replacing any earlier limit.
    pub(crate) fn set_profile_limit(
        &self,
        board: &super::BoardRef,
        principal_id: &str,
        credential_id: Option<&str>,
        profile: &str,
        scope: &[String],
    ) -> super::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        super::require_usable(&tx, credential_id, now_ms())?;
        tx.execute(
            "INSERT INTO profile_limits (principal_id, board_id, profile, scope, set_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (principal_id, board_id, profile)
             DO UPDATE SET scope = excluded.scope, set_ms = excluded.set_ms",
            params![principal_id, board.id, profile, scope.join(" "), now_ms()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Lifts a profile's limit. Whether there was one.
    pub(crate) fn clear_profile_limit(
        &self,
        board: &super::BoardRef,
        principal_id: &str,
        credential_id: Option<&str>,
        profile: &str,
    ) -> super::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        super::require_usable(&tx, credential_id, now_ms())?;
        let cleared = tx.execute(
            "DELETE FROM profile_limits WHERE principal_id = ?1 AND board_id = ?2 AND profile = ?3",
            params![principal_id, board.id, profile],
        )? == 1;
        tx.commit()?;
        Ok(cleared)
    }

    /// The limited profiles of `principal_id` on `board`: (profile, scope).
    pub(crate) fn profile_limits(
        &self,
        board: &super::BoardRef,
        principal_id: &str,
    ) -> super::Result<Vec<(String, String)>> {
        Ok(self
            .conn()
            .prepare(
                "SELECT profile, scope FROM profile_limits
                  WHERE principal_id = ?1 AND board_id = ?2 ORDER BY profile",
            )?
            .query_map(params![principal_id, board.id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// What a request needs to judge its caller: the grants, and the limits
    /// on the profile it declared, by board name.
    pub(crate) fn authority_inputs(
        &self,
        principal_id: &str,
        profile: Option<&str>,
    ) -> super::Result<(Snapshot, Vec<(String, String)>)> {
        let conn = self.conn();
        let snapshot = snapshot(&conn)?;
        let limits = match profile {
            None => Vec::new(),
            Some(profile) => conn
                .prepare_cached(
                    "SELECT b.name, l.scope FROM profile_limits l JOIN boards b ON b.id = l.board_id
                      WHERE l.principal_id = ?1 AND l.profile = ?2",
                )?
                .query_map(params![principal_id, profile], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?,
        };
        Ok((snapshot, limits))
    }

    /// Whether the channel is an intake channel (S4); `None` when it does
    /// not exist.
    pub(crate) fn channel_intake(&self, board_id: i64, path: &str) -> super::Result<Option<bool>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT intake FROM channels WHERE board_id = ?1 AND path = ?2",
                params![board_id, path],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Sets a channel's mode. Whether the channel exists.
    pub(crate) fn set_channel_intake(
        &self,
        board_id: i64,
        issuer: Option<&IssuerSpec>,
        path: &str,
        intake: bool,
    ) -> super::Result<bool> {
        use crate::grants::GrantError;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(issuer) = issuer {
            let now = now_ms();
            super::require_usable(&tx, issuer.credential_id.as_deref(), now)?;
            if issuer.derived {
                return Err(refused(GrantError::DerivedToken));
            }
            require_held(&tx, board_id, issuer, path, Action::ChangeChannelMode, now)?;
        }
        let found = tx.execute(
            "UPDATE channels SET intake = ?3 WHERE board_id = ?1 AND path = ?2",
            params![board_id, path, intake],
        )? == 1;
        tx.commit()?;
        Ok(found)
    }

    pub(crate) fn board_grants(&self, board_id: i64) -> super::Result<Vec<StoredGrant>> {
        Ok(board_grants(&self.conn(), board_id)?)
    }

    /// Creates an empty channel. A private one is closed to everyone and
    /// owned by its creator, in the same transaction (Z7). Fails if the
    /// channel or any channel under it exists, and for a private one if a
    /// grant already reaches it. A public one takes `read` and `create` there
    /// on a network board.
    pub(crate) fn create_channel(
        &self,
        board: &super::BoardRef,
        by: &super::Writer,
        issuer: &IssuerSpec,
        path: &str,
        private: bool,
        intake: bool,
    ) -> super::Result<ChannelMade> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        super::require_usable(&tx, issuer.credential_id.as_deref(), now_ms())?;
        if !private && issuer.credential_id.is_some() {
            require_held(&tx, board.id, issuer, path, Action::CreateChannel, now_ms())?;
        }
        // Z7's "nothing under it" rule protects a private channel's new
        // grants. A public creation fails only on the exact path, so it
        // cannot reveal a hidden child.
        let taken = channel_paths(&tx, board.id)?.iter().any(|existing| {
            existing == path
                || (private
                    && existing
                        .strip_prefix(path)
                        .is_some_and(|rest| rest.starts_with('/')))
        });
        if taken {
            return Err(super::StoreError::Grant(GrantFailure::ChannelExists));
        }
        let mut made = Vec::new();
        if private {
            person_invites::end_lapsed(&tx, board.id, &by.actor.handle, now_ms())?;
            let held: Vec<Grant> = board_grants(&tx, board.id)?
                .into_iter()
                .map(|stored| stored.grant)
                .collect();
            let planned = issuer
                .check(|iss| {
                    crate::grants::private_channel(
                        &held,
                        iss,
                        path,
                        now_ms(),
                        (String::new(), String::new()),
                    )
                })
                .map_err(refused)?;
            let mut ids = Vec::new();
            for grant in &planned {
                ids.push(insert(
                    &tx,
                    board.id,
                    &grant.pattern,
                    &grant.grantee,
                    grant.verbs,
                    grant.expires_at,
                    &by.actor.handle,
                )?);
            }
            made = board_grants(&tx, board.id)?
                .into_iter()
                .filter(|stored| ids.contains(&stored.grant.id))
                .collect();
            person_invites::end_lapsed(&tx, board.id, &by.actor.handle, now_ms())?;
            person_invites::end_reached(&tx, board.id, path, &by.actor.handle, now_ms())?;
        }
        let now = crate::time::now_rfc3339();
        tx.execute(
            "INSERT INTO channels (board_id, path, created_at, thread_count, last_activity_at,
                                   intake)
             VALUES (?1, ?2, ?3, 0, ?3, ?4)",
            params![board.id, path, now, intake],
        )?;
        tx.commit()?;
        Ok(ChannelMade { grants: made })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_containing_pattern_is_at_or_above() {
        let all: Vec<Pattern> = ["*", "a/", "a", "a/b/", "a/b", "a/b/c", "ab/", "ab"]
            .iter()
            .map(|raw| Pattern::parse(raw, names::validate_channel).unwrap())
            .collect();
        for pattern in &all {
            let found = at_and_above(pattern);
            for other in &all {
                assert_eq!(
                    found.contains(other),
                    other.contains(pattern),
                    "{other} {pattern}"
                );
            }
        }
    }
}
