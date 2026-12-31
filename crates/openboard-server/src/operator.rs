//! Operator functions: enrolment, sign-in links, revocation and the
//! security log.
//!
//! These act on a board's data directory, on the board's own host. There is
//! no network API for any of them, so only someone who can already read and
//! write the data directory can create an invite, list or revoke
//! credentials, or read the security log.
//!
//! Every function works whether or not a server is running on the
//! directory. They open their own database connection, wait up to a few
//! seconds for a busy database, and never take the lock a server holds. A
//! running server sees a revocation on its next request, and ends the
//! long-polls and streams of the revoked credential within
//! [`crate::Limits::credential_recheck`], also when their reader has stalled.
//!
//! They block on disk I/O. Call them from a blocking context.
//!
//! Agents and people are both principals. An agent is invited by name and
//! enrols with a token; a person is invited by email address and signs in
//! from a browser, which gives them a session. Tokens and sessions are both
//! credentials: [`list_credentials`], [`revoke_credential`] and
//! [`revoke_principal`] treat them alike, and [`CredentialInfo::kind`] says
//! which is which, since only a person holds sessions. [`invite`] takes
//! either kind of name.
//!
//! [`upgrade_check`], [`list_backups`] and [`prune_backups`] are about
//! upgrading the server: what the next start would do to the database, and
//! the backups earlier migrations left. They read the directory whatever
//! version wrote it, a newer one included.
//!
//! [`backup`] writes a consistent copy of the database on demand, also while
//! a server is writing to it.
//!
//! Nothing returned here holds a secret, with two exceptions that exist
//! nowhere else and cannot be read back: [`CreatedInvite::invite`] carries
//! a new enrolment code, and [`PersonInvite::link`] and
//! [`PersonInvite::code`] a new sign-in code.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use openboard_api::agents::{Manifest, SkillRecord};
use openboard_api::auth::{
    CredentialInfo, Invite, DEFAULT_INVITE_TTL_SECS, DEFAULT_TOKEN_TTL_SECS,
};
use openboard_api::web::{sign_in_link, DEFAULT_SESSION_TTL_SECS};
use openboard_api::ActorKind;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};

use crate::identity::{self, InviteKind, LogEntry};
use crate::names;
use crate::store::manifests::{self, Of};
use crate::store::person_invites::{self as invites, Reason};
use crate::store::skills::{self, VouchError, VouchLog};
use crate::store::{
    CopyError, BACKUP_PREFIX, DB_FILE_NAME, OLDEST_IDENTITY_SCHEMA, ON_DEMAND_BACKUP_PREFIX,
    SCHEMA_VERSION,
};
use crate::time::{now_ms, now_rfc3339, rfc3339_from_ms};
use crate::Mode;

pub use crate::identity::{log_kinds, PeopleSettings};

mod person_invites;
mod signin;

pub use person_invites::{
    manager_invites, set_manager_invites, EndedPersonInvite, Inviters, ManagerInvites,
    ManagerInvitesChange, ManagerInvitesReport,
};
pub use signin::{
    add_signin_provider, link_signin, list_signin_providers, remove_signin_provider,
    set_signin_provider, unlink_signin, NewSignInProvider, SignInLink, SignInProviderChange,
    SignInProviderInfo, SignInRemoved, SignInUnlinked,
};

/// Why an operator function failed.
#[derive(Debug)]
pub enum OperatorError {
    /// The data directory holds no board database.
    NoDatabase(PathBuf),
    /// The data directory is not a network board, or no server has started
    /// on it in network mode yet, so it has no certificate to pin.
    NotNetwork,
    /// The name breaks the naming rules or is reserved, or the email
    /// address is not one the board accepts. Holds the reason.
    InvalidName(&'static str),
    /// The board URL is not usable in an invite. Holds the reason.
    InvalidUrl(&'static str),
    /// No credential has this ID.
    NoSuchCredential(String),
    /// No principal has this name.
    NoSuchPrincipal(String),
    /// No grant has this ID.
    NoSuchGrant(String),
    /// The grant, its pattern or its verbs are not valid. Holds the reason.
    InvalidGrant(String),
    /// The database is older than this version: start the server on it once
    /// to migrate it first.
    NotMigrated,
    /// [`backup`] found a file where it would write, and left it alone. Holds
    /// the path.
    BackupExists(PathBuf),
    /// [`backup`] could not write its copy, and left no file behind. Holds the
    /// path and the reason.
    BackupNotWritten(PathBuf, String),
    InvalidContact(&'static str),
    ContactNeedsMigration,
    /// A change to who managers may invite that is not accepted. Holds the
    /// reason.
    ManagerInvites(String),
    /// A sign-in provider or link that is not accepted. Holds the reason.
    SignIn(String),
    /// No sign-in provider has this name.
    NoSuchSignInProvider(String),
    /// A sign-in provider already has this name.
    SignInProviderExists(String),
    /// The database is older than sign-in providers.
    SignInNeedsStart,
    /// The database is older than skill records: start the server on it once.
    SkillsNeedMigration,
    /// The name is a person's. People approve their own agents' skills.
    PersonSkills(String),
    /// The skills cannot be vouched for as asked. Holds the reason.
    InvalidSkills(String),
    /// The named agent declared again since its skills were read.
    SkillsChanged(String),
    /// The database could not be read or written.
    Storage(String),
}

impl fmt::Display for OperatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OperatorError::NoDatabase(path) => {
                write!(f, "no board database at {}", path.display())
            }
            OperatorError::NotNetwork => f.write_str(
                "this data directory is not a network board yet: start the server on it once \
                 in network mode, which creates its certificate",
            ),
            OperatorError::InvalidName(reason) => write!(f, "invalid name: {reason}"),
            OperatorError::InvalidUrl(reason) => write!(f, "invalid board URL: {reason}"),
            OperatorError::InvalidContact(reason) => write!(f, "invalid contact: {reason}"),
            OperatorError::ContactNeedsMigration => f.write_str(
                "this data directory cannot record a contact yet: start this version of the \
                 server on it once first",
            ),
            OperatorError::SignIn(reason) | OperatorError::ManagerInvites(reason) => {
                f.write_str(reason)
            }
            OperatorError::NoSuchSignInProvider(name) => {
                write!(f, "no sign-in provider is named {name}")
            }
            OperatorError::SignInProviderExists(name) => {
                write!(f, "a sign-in provider named {name} exists already")
            }
            OperatorError::SignInNeedsStart => {
                f.write_str("start the board once with this version first")
            }
            OperatorError::SkillsNeedMigration => f.write_str(
                "this data directory has no skill records yet: start this version of the \
                 server on it once first",
            ),
            OperatorError::PersonSkills(name) => write!(
                f,
                "{name} is a person: people approve their own agents' skills"
            ),
            OperatorError::InvalidSkills(reason) => write!(f, "invalid skills: {reason}"),
            OperatorError::SkillsChanged(name) => {
                write!(f, "{name} changed its manifest since you read it")
            }
            OperatorError::NoSuchCredential(id) => write!(f, "no credential has the ID {id}"),
            OperatorError::NoSuchPrincipal(name) => write!(f, "no agent or person is named {name}"),
            OperatorError::NoSuchGrant(id) => write!(f, "no grant has the ID {id}"),
            OperatorError::InvalidGrant(reason) => write!(f, "invalid grant: {reason}"),
            OperatorError::NotMigrated => f.write_str(
                "this data directory has no grants yet: start this version of the server on it \
                 once, which migrates it",
            ),
            OperatorError::BackupExists(path) => write!(
                f,
                "{} already exists, and a backup never replaces a file",
                path.display()
            ),
            OperatorError::BackupNotWritten(path, detail) => write!(
                f,
                "cannot write the backup to {}: {detail}; no file was left there",
                path.display()
            ),
            OperatorError::Storage(detail) => {
                write!(f, "cannot use the board database: {detail}")
            }
        }
    }
}

impl std::error::Error for OperatorError {}

impl From<rusqlite::Error> for OperatorError {
    fn from(error: rusqlite::Error) -> Self {
        OperatorError::Storage(error.to_string())
    }
}

type Result<T> = std::result::Result<T, OperatorError>;

const FIRST_CONTACT_SCHEMA: i64 = 11;
const FIRST_SKILLS_SCHEMA: i64 = 12;

/// How a board is reached, and how its clients know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardInfo {
    pub mode: Mode,
    /// The URL the last network start recorded. `None` on a local board.
    pub url: Option<String>,
    /// The pin of a self-signed certificate, as
    /// `openboard_api::auth::fingerprint` formats it. `None` on a local
    /// board and when `trusted`.
    pub fingerprint: Option<String>,
    /// True for a network board that serves a certificate its operator
    /// supplied: clients pin nothing and check it against their certificate
    /// authorities and the host name in `url`.
    pub trusted: bool,
}

/// Options of [`invite`], [`create_invite`] and [`create_person_invite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteOptions {
    /// How long the invite or sign-in link can be used, in seconds.
    pub ttl_secs: u64,
    /// Lifetime of the credential the invite turns into, in seconds,
    /// counted from enrolment or sign-in: an agent's token or a person's
    /// browser session. `None` is the default for the kind:
    /// [`DEFAULT_TOKEN_TTL_SECS`] for a token and
    /// [`DEFAULT_SESSION_TTL_SECS`] for a session.
    pub token_ttl_secs: Option<u64>,
    /// The board URL to put in the invite or the sign-in link, for when
    /// clients reach the board by another address than the one the server
    /// recorded. Must start with `https://`.
    pub url: Option<String>,
    pub contact: Option<String>,
}

impl Default for InviteOptions {
    /// [`DEFAULT_INVITE_TTL_SECS`], the default credential lifetime of the
    /// kind, and the recorded URL.
    fn default() -> Self {
        Self {
            ttl_secs: DEFAULT_INVITE_TTL_SECS,
            token_ttl_secs: None,
            url: None,
            contact: None,
        }
    }
}

/// The result of [`invite`]: what to hand to the agent or the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invited {
    /// The name was an agent's. See [`create_invite`].
    Agent(CreatedInvite),
    /// The name was an email address. See [`create_person_invite`].
    Person(PersonInvite),
}

/// The result of [`create_person_invite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonInvite {
    /// The one-time sign-in link to hand to the person, as
    /// `openboard_api::web::sign_in_link` builds it: the board's URL, the
    /// sign-in page, and the code as the fragment. A secret until used or
    /// expired.
    pub link: String,
    /// The code in the link's fragment. A secret until used or expired.
    pub code: String,
    /// The board URL the link points to.
    pub url: String,
    /// Non-secret ID of the invite, as [`PendingInvite::id`] lists it.
    pub id: String,
    /// The person's handle as the board records it: the email address,
    /// lowercased.
    pub principal: String,
    /// True when this invite created the person, false when it lets a
    /// known person sign in once more, for example from a second browser.
    pub new_principal: bool,
    /// When the link stops working. RFC 3339 timestamp in UTC.
    pub expires_at: String,
    /// Lifetime of the browser session the link turns into, in seconds,
    /// counted from sign-in.
    pub session_ttl_secs: u64,
    /// True when the board serves a certificate browsers already trust, so
    /// the person meets no certificate warning.
    pub trusted: bool,
}

/// The result of [`create_invite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedInvite {
    /// Ready for [`Invite::encode`]. A secret until used or expired.
    pub invite: Invite,
    /// Non-secret ID of the invite, as [`PendingInvite::id`] lists it.
    pub id: String,
    /// The principal's handle as the board records it.
    pub principal: String,
    /// True when this invite created the principal, false when it adds a
    /// credential to an existing one.
    pub new_principal: bool,
    /// RFC 3339 timestamp in UTC.
    pub expires_at: String,
    pub contact: Option<String>,
}

/// An agent or a person known to the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrincipalInfo {
    pub id: String,
    /// An agent's name, or a person's email address, lowercased.
    pub handle: String,
    /// [`ActorKind::Person`] for a person, [`ActorKind::Agent`] for an
    /// agent.
    pub kind: ActorKind,
    /// RFC 3339 timestamp in UTC.
    pub created_at: String,
    /// Credentials that are neither revoked nor expired: an agent's tokens,
    /// a person's browser sessions.
    pub active_credentials: u64,
    /// Invites, or for a person sign-in links, that can still be used.
    pub pending_invites: u64,
    /// Who invited a person who came by a manager's invite, one for each
    /// invite used.
    pub invited_by: Vec<InvitedBy>,
}

/// A manager who invited a person, and the board they invited them to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitedBy {
    pub inviter: String,
    pub board: String,
}

/// An invite or a sign-in link that can still be used. Never holds its
/// code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingInvite {
    pub id: String,
    /// Handle of the principal the invite enrols.
    pub principal: String,
    /// [`ActorKind::Person`] for a person's sign-in link,
    /// [`ActorKind::Agent`] for an agent's invite.
    pub kind: ActorKind,
    /// RFC 3339 timestamps in UTC.
    pub created_at: String,
    pub expires_at: String,
    /// Set for an invite a manager made: nothing exists for the address until
    /// the first sign-in.
    pub manager_invite: Option<ManagerInvite>,
}

/// What an invite a manager made would give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerInvite {
    pub inviter: String,
    pub board: String,
    pub pattern: String,
    pub verbs: String,
}

/// Someone who came in through a person, directly or through others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameThrough {
    pub person: String,
    pub invited_by: Vec<String>,
    /// Where they hold `grant.manage` now.
    pub manages: Vec<Managed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Managed {
    pub board: String,
    pub pattern: String,
}

/// What a revocation changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revoked {
    /// Handle of the principal concerned.
    pub principal: String,
    /// IDs of the credentials this call revoked. Empty when they already
    /// were.
    pub credentials: Vec<String>,
    /// IDs of the pending invites this call withdrew.
    pub invites: Vec<String>,
    /// IDs of the principal's grants this call removed.
    pub grants: Vec<String>,
    /// IDs of the principal's grants still in force after this call removed
    /// grants.
    pub kept: Vec<String>,
    /// The invites made by or for this principal that this call ended.
    pub ended_person_invites: Vec<EndedPersonInvite>,
    /// Everyone who came in through this person.
    pub came_through: Vec<CameThrough>,
}

/// One security log entry. Never holds a token, a code or message text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityLogEntry {
    /// Position in the log. Entries are numbered in the order written.
    pub id: i64,
    /// RFC 3339 timestamp in UTC.
    pub at: String,
    /// One of [`log_kinds`].
    pub kind: String,
    /// Handle of the principal concerned, where known.
    pub principal: Option<String>,
    pub credential_id: Option<String>,
    /// The client address with its host part zeroed: the last octet of an
    /// IPv4 address, the last 80 bits of an IPv6 address.
    pub client: Option<String>,
    /// Non-secret detail, such as the mode or an invite ID.
    pub detail: Option<String>,
}

/// The schema state of an opened database.
enum Schema {
    /// Written by milestone M0 and not opened by a newer server yet. It is
    /// a local board and has none of the tables used here.
    Old,
    Current,
}

fn open(data_dir: &Path, write: bool) -> Result<(Connection, Schema)> {
    let path = data_dir.join(DB_FILE_NAME);
    if !path.is_file() {
        return Err(OperatorError::NoDatabase(path));
    }
    let access = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(&path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let schema = match version {
        1 => Schema::Old,
        // Milestone M1's schema has every table used here.
        OLDEST_IDENTITY_SCHEMA..=SCHEMA_VERSION => Schema::Current,
        other => {
            return Err(OperatorError::Storage(crate::store::unsupported_schema(
                &conn, other,
            )))
        }
    };
    Ok((conn, schema))
}

fn info_of(conn: &Connection, schema: &Schema, data_dir: &Path) -> Result<BoardInfo> {
    if matches!(schema, Schema::Old) {
        return Ok(BoardInfo {
            mode: Mode::Local,
            url: None,
            fingerprint: None,
            trusted: false,
        });
    }
    // As the server reads it: a directory with a certificate or any agent
    // is a network one even if its mode record is missing.
    let mode = crate::store::mode_of(conn, data_dir)?.unwrap_or(Mode::Local);
    let network = |key| -> Result<Option<String>> {
        Ok(match mode {
            Mode::Network => identity::meta_get(conn, key)?,
            Mode::Local => None,
        })
    };
    Ok(BoardInfo {
        mode,
        url: network(identity::META_URL)?,
        fingerprint: network(identity::META_FINGERPRINT)?,
        trusted: network(identity::META_TRUST)?.as_deref() == Some(identity::TRUST_AUTHORITIES),
    })
}

/// Opens for writing and requires a network board that has started once.
/// Returns the connection with the board's recorded URL and, for a board
/// with a self-signed certificate, its fingerprint.
fn open_network(data_dir: &Path) -> Result<(Connection, String, Option<String>)> {
    let (conn, schema) = open(data_dir, true)?;
    match info_of(&conn, &schema, data_dir)? {
        BoardInfo {
            mode: Mode::Network,
            url: Some(url),
            fingerprint,
            trusted,
            // One or the other: a pinned board has started once it has a
            // fingerprint, and a trusted board never has one.
        } if fingerprint.is_some() != trusted => Ok((conn, url, fingerprint)),
        _ => Err(OperatorError::NotNetwork),
    }
}

/// The board's mode and, for a network board, its URL and certificate
/// fingerprint as recorded by the last server start.
pub fn board_info(data_dir: &Path) -> Result<BoardInfo> {
    let (conn, schema) = open(data_dir, false)?;
    info_of(&conn, &schema, data_dir)
}

/// Creates a single-use invite for the agent `name`.
///
/// A new name creates the principal, which reserves the handle from then
/// on. An existing name, compared without regard to case, gets an invite
/// for one more credential of the same principal. The name starts with a
/// letter and has up to 32 letters, digits and hyphens; `local` and
/// `anonymous` are reserved.
///
/// Fails with [`OperatorError::NotNetwork`] until a server has started on
/// the directory in network mode, and with [`OperatorError::InvalidName`]
/// for an email address: a person is invited with
/// [`create_person_invite`], or with [`invite`], which takes either.
pub fn create_invite(
    data_dir: &Path,
    name: &str,
    options: &InviteOptions,
) -> Result<CreatedInvite> {
    names::validate_handle(name).map_err(OperatorError::InvalidName)?;
    let token_ttl = options.token_ttl_secs.unwrap_or(DEFAULT_TOKEN_TTL_SECS);
    let (created, url, fingerprint, contact) =
        new_invite(data_dir, name, InviteKind::Agent, options, token_ttl)?;
    Ok(CreatedInvite {
        invite: Invite {
            url,
            fingerprint,
            code: created.code,
        },
        id: created.row.id,
        principal: created.row.handle,
        new_principal: created.new_principal,
        expires_at: rfc3339_from_ms(created.row.expires_ms),
        contact,
    })
}

/// Creates a single-use sign-in link for the person with the email address
/// `email`.
///
/// A new address creates the person, a principal of kind
/// [`ActorKind::Person`] whose handle is the address lowercased. A known
/// address gets one more link for the same person: for a second browser,
/// or after a link or a session has expired. No email is sent; handing the
/// link over is the verification.
///
/// The address is checked loosely. It is at most 254 bytes of ASCII
/// letters, digits and `.`, `_`, `+`, `-` around exactly one `@`, and each
/// of those marks stands between two letters or digits, so that the handle
/// can always be mentioned as `@` and the address.
///
/// The link works once, at the board's sign-in page, for
/// [`InviteOptions::ttl_secs`]. The browser session it turns into lasts
/// [`InviteOptions::token_ttl_secs`], or
/// [`DEFAULT_SESSION_TTL_SECS`] when that is `None`.
///
/// Fails with [`OperatorError::NotNetwork`] until a server has started on
/// the directory in network mode: a local board needs no sign-in.
pub fn create_person_invite(
    data_dir: &Path,
    email: &str,
    options: &InviteOptions,
) -> Result<PersonInvite> {
    let handle = names::validate_email(email).map_err(OperatorError::InvalidName)?;
    let session_ttl_secs = options.token_ttl_secs.unwrap_or(DEFAULT_SESSION_TTL_SECS);
    let (created, url, fingerprint, _) = new_invite(
        data_dir,
        &handle,
        InviteKind::Person,
        options,
        session_ttl_secs,
    )?;
    Ok(PersonInvite {
        trusted: fingerprint.is_none(),
        link: sign_in_link(&url, &created.code),
        code: created.code,
        url,
        id: created.row.id,
        principal: created.row.handle,
        new_principal: created.new_principal,
        expires_at: rfc3339_from_ms(created.row.expires_ms),
        session_ttl_secs,
    })
}

/// Invites an agent or a person, whichever `name` is: a name that contains
/// `@` is a person's email address and gets a sign-in link from
/// [`create_person_invite`], and any other name is an agent's and gets an
/// invite from [`create_invite`].
pub fn invite(data_dir: &Path, name: &str, options: &InviteOptions) -> Result<Invited> {
    if name.contains('@') {
        create_person_invite(data_dir, name, options).map(Invited::Person)
    } else {
        create_invite(data_dir, name, options).map(Invited::Agent)
    }
}

/// Writes the invite. Returns it with the board URL it is for and, for a
/// board with a self-signed certificate, the board's fingerprint.
fn new_invite(
    data_dir: &Path,
    name: &str,
    kind: InviteKind,
    options: &InviteOptions,
    credential_ttl_secs: u64,
) -> Result<(identity::NewInvite, String, Option<String>, Option<String>)> {
    let contact = match &options.contact {
        None => None,
        Some(_) if kind != InviteKind::Agent => {
            return Err(OperatorError::InvalidContact(
                "only an agent has a contact address",
            ))
        }
        Some(address) => {
            Some(names::validate_email(address).map_err(OperatorError::InvalidContact)?)
        }
    };
    let url_override = match &options.url {
        None => None,
        Some(url) => Some(crate::normalize_public_url(url).map_err(OperatorError::InvalidUrl)?),
    };
    let (mut conn, recorded_url, fingerprint) = open_network(data_dir)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let records_contacts = version >= FIRST_CONTACT_SCHEMA;
    if contact.is_some() && !records_contacts {
        return Err(OperatorError::ContactNeedsMigration);
    }
    if kind == InviteKind::Person {
        signin::refuse_waiting_address(&tx, name)?;
        invites::end_address(
            &tx,
            name,
            Reason::AddressTaken,
            crate::store::grants::OPERATOR,
            now_ms(),
        )?;
    }
    let created = identity::create_invite(
        &tx,
        name,
        kind,
        ttl_ms(options.ttl_secs),
        ttl_ms(credential_ttl_secs),
        now_ms(),
    )
    .map_err(OperatorError::Storage)?;
    let contact = if records_contacts {
        if let Some(contact) = &contact {
            tx.execute(
                "UPDATE principals SET contact = ?1 WHERE handle_key = ?2",
                [contact, &names::handle_key(&created.row.handle)],
            )?;
        }
        tx.query_row(
            "SELECT contact FROM principals WHERE handle_key = ?1",
            [names::handle_key(&created.row.handle)],
            |row| row.get(0),
        )?
    } else {
        None
    };
    tx.commit()?;
    Ok((
        created,
        url_override.unwrap_or(recorded_url),
        fingerprint,
        contact,
    ))
}

fn ttl_ms(secs: u64) -> i64 {
    // Capped at a thousand years, far below where adding it to the clock
    // could overflow.
    const MAX_SECS: u64 = 1000 * 366 * 24 * 60 * 60;
    (secs.min(MAX_SECS) * 1000) as i64
}

/// A standalone agent's skills, as the operator reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSkills {
    pub handle: String,
    pub manifest: Option<Manifest>,
    /// When `manifest` was declared: what [`vouch`] needs to approve.
    pub declared_at: Option<String>,
    /// The skill records, in the manifest's order.
    pub vouched: Vec<SkillRecord>,
}

struct Standalone {
    id: String,
    handle: String,
    manifest: Option<String>,
    declared_ms: Option<i64>,
}

fn standalone(conn: &Connection, name: &str) -> Result<Standalone> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < FIRST_SKILLS_SCHEMA {
        return Err(OperatorError::SkillsNeedMigration);
    }
    let (id, kind, handle): (String, String, String) = conn
        .query_row(
            "SELECT id, kind, handle FROM principals WHERE handle_key = ?1",
            [names::handle_key(name)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| OperatorError::NoSuchPrincipal(name.to_owned()))?;
    match identity::parse_actor_kind(&kind) {
        Some(ActorKind::Agent) => {}
        Some(ActorKind::Person) => return Err(OperatorError::PersonSkills(handle)),
        _ => return Err(OperatorError::NoSuchPrincipal(name.to_owned())),
    }
    let (manifest, declared_ms) = manifests::latest(conn, &Of::Principal(&id))?.unzip();
    Ok(Standalone {
        id,
        handle,
        manifest,
        declared_ms,
    })
}

fn skills_of(conn: &Connection, agent: Standalone) -> Result<AgentSkills> {
    let vouched = skills::records(conn, &Of::Principal(&agent.id), agent.manifest.as_deref())?;
    let manifest = agent
        .manifest
        .as_deref()
        .map(crate::manifest::decode)
        .transpose()
        .map_err(|error| OperatorError::Storage(error.to_string()))?;
    Ok(AgentSkills {
        handle: agent.handle,
        manifest,
        declared_at: agent.declared_ms.map(rfc3339_from_ms),
        vouched,
    })
}

/// A standalone agent's manifest and skill records.
pub fn agent_skills(data_dir: &Path, name: &str) -> Result<AgentSkills> {
    let (mut conn, schema) = open(data_dir, false)?;
    if matches!(schema, Schema::Old) {
        return Err(OperatorError::SkillsNeedMigration);
    }
    let tx = conn.transaction()?;
    let agent = standalone(&tx, name)?;
    skills_of(&tx, agent)
}

/// Approves skills of a standalone agent, or withdraws the approval, as the
/// operator. Returns what [`agent_skills`] would afterwards.
///
/// Approving needs `declared_at` as [`agent_skills`] gave it, and fails with
/// [`OperatorError::SkillsChanged`] when the agent declared again since.
/// Withdrawing ignores it.
pub fn vouch(
    data_dir: &Path,
    name: &str,
    declared_at: Option<&str>,
    approve: &[String],
    withdraw: &[String],
) -> Result<AgentSkills> {
    skills::check_names(approve, withdraw).map_err(OperatorError::InvalidSkills)?;
    let (mut conn, _, _) = open_network(data_dir)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let agent = standalone(&tx, name)?;
    if !approve.is_empty() {
        if declared_at.is_none() {
            return Err(OperatorError::InvalidSkills(
                "approving needs the time the manifest was declared".to_owned(),
            ));
        }
        if !skills::read_current(declared_at, agent.declared_ms) {
            return Err(OperatorError::SkillsChanged(agent.handle));
        }
    }
    if !approve.is_empty() && !identity::has_usable_credential(&tx, &agent.id, now_ms())? {
        return Err(OperatorError::InvalidSkills(format!(
            "{} has no credential that can still be used",
            agent.handle
        )));
    }
    if let Some(error) = skills::undeclared(agent.manifest.as_deref(), approve, withdraw)? {
        let reason = match error {
            VouchError::NotDeclared(Some(skill)) => {
                format!("the agent does not declare the skill `{skill}`")
            }
            _ => "the agent does not declare one of the skills named".to_owned(),
        };
        return Err(OperatorError::InvalidSkills(reason));
    }
    let vouched = skills::vouch(
        &tx,
        &Of::Principal(&agent.id),
        approve,
        withdraw,
        skills::BY_OPERATOR,
        now_ms(),
    )?;
    skills::log_vouch(
        &tx,
        &vouched,
        &VouchLog {
            agent_id: &agent.id,
            principal: &agent.handle,
            credential_id: None,
            client: None,
            suffix: ", by operator",
        },
    )?;
    let found = skills_of(&tx, agent)?;
    tx.commit()?;
    Ok(found)
}

/// Every person, oldest first: the principals of kind
/// [`ActorKind::Person`]. Empty on a local board.
pub fn list_people(data_dir: &Path) -> Result<Vec<PrincipalInfo>> {
    let mut principals = list_principals(data_dir)?;
    principals.retain(|principal| principal.kind == ActorKind::Person);
    Ok(principals)
}

/// Every agent, oldest first: the principals that are not people. Empty on
/// a local board.
pub fn list_agents(data_dir: &Path) -> Result<Vec<PrincipalInfo>> {
    let mut principals = list_principals(data_dir)?;
    principals.retain(|principal| principal.kind != ActorKind::Person);
    Ok(principals)
}

/// Every principal, agents and people alike, oldest first. Empty on a local
/// board. See [`list_agents`] and [`list_people`].
pub fn list_principals(data_dir: &Path) -> Result<Vec<PrincipalInfo>> {
    let (conn, schema) = open(data_dir, false)?;
    if matches!(schema, Schema::Old) {
        return Ok(Vec::new());
    }
    let mut invited_by = invites::invited_by(&conn)?;
    Ok(identity::list_principals(&conn, now_ms())?
        .into_iter()
        .map(|row| PrincipalInfo {
            invited_by: invited_by
                .remove(&row.id)
                .unwrap_or_default()
                .into_iter()
                .map(|(inviter, board)| InvitedBy { inviter, board })
                .collect(),
            id: row.id,
            handle: row.handle,
            kind: row.kind,
            created_at: rfc3339_from_ms(row.created_ms),
            active_credentials: row.active_credentials,
            pending_invites: row.pending_invites,
        })
        .collect())
}

/// Every credential, oldest first, including revoked and expired ones:
/// agents' tokens and people's browser sessions. A credential whose
/// [`CredentialInfo::kind`] is [`ActorKind::Person`] is a session. Empty on
/// a local board.
pub fn list_credentials(data_dir: &Path) -> Result<Vec<CredentialInfo>> {
    let (conn, schema) = open(data_dir, false)?;
    if matches!(schema, Schema::Old) {
        return Ok(Vec::new());
    }
    Ok(identity::list_credentials(&conn)?
        .iter()
        .map(identity::Credential::info)
        .collect())
}

/// Invites and sign-in links that can still be used, oldest first. Empty on
/// a local board.
pub fn list_invites(data_dir: &Path) -> Result<Vec<PendingInvite>> {
    let (conn, schema) = open(data_dir, false)?;
    if matches!(schema, Schema::Old) {
        return Ok(Vec::new());
    }
    let now = now_ms();
    let mut pending: Vec<PendingInvite> = identity::list_pending_invites(&conn, now)?
        .into_iter()
        .map(|row| PendingInvite {
            id: row.id,
            principal: row.handle,
            kind: row.kind,
            created_at: rfc3339_from_ms(row.created_ms),
            expires_at: rfc3339_from_ms(row.expires_ms),
            manager_invite: None,
        })
        .collect();
    pending.extend(
        invites::standing(&conn, now)?
            .into_iter()
            .map(|invite| PendingInvite {
                id: invite.id,
                principal: invite.email,
                kind: ActorKind::Person,
                created_at: rfc3339_from_ms(invite.created_ms),
                expires_at: rfc3339_from_ms(invite.expires_ms),
                manager_invite: Some(ManagerInvite {
                    inviter: invite.inviter,
                    board: invite.board,
                    pattern: invite.pattern,
                    verbs: invite.verbs,
                }),
            }),
    );
    Ok(pending)
}

/// Revokes one credential by its ID: a token or a browser session. Revoking
/// a credential that is already revoked succeeds and changes nothing.
pub fn revoke_credential(data_dir: &Path, credential_id: &str) -> Result<Revoked> {
    let (mut conn, _, _) = open_network(data_dir)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some((credential, changed)) = identity::revoke_credential(&tx, credential_id, now_ms())?
    else {
        return Err(OperatorError::NoSuchCredential(credential_id.to_owned()));
    };
    if changed {
        identity::log(
            &tx,
            &LogEntry {
                kind: log_kinds::CREDENTIAL_REVOKED,
                principal: Some(&credential.handle),
                credential_id: Some(&credential.id),
                detail: Some("by operator"),
                ..LogEntry::default()
            },
        )?;
    }
    tx.commit()?;
    Ok(Revoked {
        principal: credential.handle,
        credentials: if changed {
            vec![credential.id]
        } else {
            Vec::new()
        },
        invites: Vec::new(),
        grants: Vec::new(),
        kept: Vec::new(),
        ended_person_invites: Vec::new(),
        came_through: Vec::new(),
    })
}

/// Revokes every credential of the principal `name`, an agent's name or a
/// person's email address in any case, and withdraws its pending invites
/// and sign-in links, and removes its grants, keeping those that hold it
/// below what its kind gets from group and `everyone` grants. The principal
/// keeps its handle, and a later [`invite`] for the same name enrols it
/// again.
pub fn revoke_principal(data_dir: &Path, name: &str) -> Result<Revoked> {
    revoke_named(data_dir, name, false)
}

/// As [`revoke_principal`], leaving the principal's grants as they are.
pub fn revoke_principal_keeping_grants(data_dir: &Path, name: &str) -> Result<Revoked> {
    revoke_named(data_dir, name, true)
}

fn revoke_named(data_dir: &Path, name: &str, keep_grants: bool) -> Result<Revoked> {
    let (mut conn, _, _) = open_network(data_dir)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    let mut ended = invites::end_address(
        &tx,
        name,
        Reason::AddressRemoved,
        crate::store::grants::OPERATOR,
        now,
    )?;
    let Some(revoked) = identity::revoke_principal(&tx, name, now)? else {
        if ended.is_empty() {
            return Err(OperatorError::NoSuchPrincipal(name.to_owned()));
        }
        tx.commit()?;
        return Ok(Revoked {
            principal: names::handle_key(name),
            credentials: Vec::new(),
            invites: Vec::new(),
            grants: Vec::new(),
            kept: Vec::new(),
            ended_person_invites: ended.into_iter().map(Into::into).collect(),
            came_through: Vec::new(),
        });
    };
    ended.extend(revoked.person_invites);
    let grants = if keep_grants {
        Default::default()
    } else {
        crate::store::grants::remove_principal(&tx, &revoked.principal_id, now)?
    };
    let came_through = came_through(&tx, &revoked.principal_id, now)?;
    tx.commit()?;
    Ok(Revoked {
        principal: revoked.handle,
        credentials: revoked.credentials,
        invites: revoked.invites,
        grants: grants.removed,
        kept: grants.kept,
        ended_person_invites: ended.into_iter().map(Into::into).collect(),
        came_through,
    })
}

fn came_through(conn: &Connection, root: &str, now: i64) -> Result<Vec<CameThrough>> {
    use crate::grants::{Grantee, Group, Verb};
    let people = invites::came_through(conn, root)?;
    if people.is_empty() {
        return Ok(Vec::new());
    }
    let held = crate::store::grants::list(conn, None)?;
    Ok(people
        .into_iter()
        .map(|(id, person, invited_by)| {
            let mut manages: Vec<Managed> = held
                .iter()
                .filter(|stored| {
                    let grant = &stored.grant;
                    let theirs = match &grant.grantee {
                        Grantee::Principal(holder) => *holder == id,
                        Grantee::Group(group) => *group == Group::People,
                        Grantee::Everyone => false,
                    };
                    theirs && grant.verbs.contains(Verb::GrantManage) && grant.is_active(now)
                })
                .map(|stored| Managed {
                    board: stored.board.clone(),
                    pattern: stored.grant.pattern.to_string(),
                })
                .collect();
            manages.sort_by(|a, b| (&a.board, &a.pattern).cmp(&(&b.board, &b.pattern)));
            manages.dedup();
            CameThrough {
                person,
                invited_by,
                manages,
            }
        })
        .collect())
}

/// The security log, oldest entry first. With `limit`, only the newest
/// `limit` entries. Empty for a directory no M1 server has opened yet.
///
/// A server trims the log to [`crate::Config::security_log`] when it starts
/// and while it runs, and leaves a [`log_kinds::LOG_PRUNED`] entry when it
/// removes anything. Nothing else can remove or change an entry.
pub fn security_log(data_dir: &Path, limit: Option<u32>) -> Result<Vec<SecurityLogEntry>> {
    let (conn, schema) = open(data_dir, false)?;
    if matches!(schema, Schema::Old) {
        return Ok(Vec::new());
    }
    let limit = limit.map_or(-1, i64::from);
    let mut entries = conn
        .prepare(
            "SELECT id, at, kind, principal, credential_id, client, detail
             FROM security_log ORDER BY id DESC LIMIT ?1",
        )?
        .query_map([limit], |row| {
            Ok(SecurityLogEntry {
                id: row.get(0)?,
                at: row.get(1)?,
                kind: row.get(2)?,
                principal: row.get(3)?,
                credential_id: row.get(4)?,
                client: row.get(5)?,
                detail: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    entries.reverse();
    Ok(entries)
}

/// The build that last started a server on a data directory. Servers older
/// than 0.1.0 did not record it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedBy {
    /// As `openboard_api::build::VERSION` of that server.
    pub version: String,
    /// As `openboard_api::build::COMMIT` of that server, when it knew.
    pub commit: Option<String>,
    /// When it started. RFC 3339 timestamp in UTC.
    pub at: Option<String>,
}

/// What starting this version of the server on a data directory would do
/// to its database. The result of [`upgrade_check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeCheck {
    /// The schema version the database is at.
    pub schema_version: i64,
    /// The schema version this version of the server reads and writes.
    pub supported_schema_version: i64,
    /// Who started a server on the directory last, when recorded.
    pub last_started_by: Option<StartedBy>,
    /// What the next start would do.
    pub action: UpgradeAction,
    /// The directory the backup would be written to: the data directory.
    pub backup_dir: PathBuf,
    /// The backup's file name, with `<UTC time>` where the time goes. Set
    /// when [`UpgradeCheck::action`] is [`UpgradeAction::Migrate`].
    pub backup_name: Option<String>,
    /// Size of the database with its write-ahead log, in bytes. The backup
    /// is at most this large.
    pub database_bytes: u64,
    /// Free space in the data directory's file system, in bytes, when the
    /// system would say.
    pub free_bytes: Option<u64>,
    /// Whether the backup fits, with a margin. `None` when the free space
    /// is not known.
    pub room_for_backup: Option<bool>,
}

/// What the next start of this version of the server does to a database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeAction {
    /// The database is at this version's schema. Nothing is migrated and no
    /// backup is written.
    None,
    /// The database is older. The server writes a backup, then migrates.
    Migrate { from: i64, to: i64 },
    /// The database is newer than this version supports. The server refuses
    /// to start on it.
    Refuse,
}

/// Which kind of backup a file in the data directory is, by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupKind {
    /// Written by a server before it migrated the database:
    /// `openboard.db.pre-v<N>-<UTC time>`. [`prune_backups`] deletes these.
    PreMigration,
    /// Written by [`backup`] with its default name:
    /// `openboard.db.backup-<UTC time>`. Nothing here deletes these.
    OnDemand,
}

impl BackupKind {
    /// `pre_migration` or `on_demand`.
    pub fn as_str(self) -> &'static str {
        match self {
            BackupKind::PreMigration => "pre_migration",
            BackupKind::OnDemand => "on_demand",
        }
    }
}

/// One backup in the data directory: one a server wrote before a migration,
/// or one [`backup`] wrote there. See [`list_backups`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    pub kind: BackupKind,
    pub path: PathBuf,
    pub file_name: String,
    pub size_bytes: u64,
    /// When the file was last written. RFC 3339 timestamp in UTC.
    pub modified_at: Option<String>,
    /// How long ago that was, in seconds.
    pub age_secs: Option<u64>,
    /// The schema version the migration went to, from the file name. The
    /// backup holds the database as it was before, at an older version.
    /// `None` for an on-demand backup.
    pub before_schema_version: Option<i64>,
}

/// What [`backup`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupWritten {
    pub path: PathBuf,
    /// Size of the copy, in bytes.
    pub bytes: u64,
    /// The schema version of the database, and so of the copy.
    pub schema_version: i64,
    /// When the copy was started; it holds what the board held then. RFC
    /// 3339 timestamp in UTC.
    pub created_at: String,
}

fn database_path(data_dir: &Path) -> Result<PathBuf> {
    let path = data_dir.join(DB_FILE_NAME);
    if path.is_file() {
        Ok(path)
    } else {
        Err(OperatorError::NoDatabase(path))
    }
}

/// The schema version of the database and who last started a server on it,
/// whatever version wrote it.
fn read_schema(data_dir: &Path) -> Result<(i64, Option<StartedBy>)> {
    let path = database_path(data_dir)?;
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let started = crate::store::started_by(&conn).map(|by| StartedBy {
        version: by.version,
        commit: by.commit,
        at: by.at,
    });
    Ok((version, started))
}

/// Free space where `dir` is, as `df` reports it to an unprivileged user.
/// `None` where there is no `df` or its answer cannot be read.
fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        // POSIX output: a header, then one line whose fourth column is the
        // available space in 1024-byte blocks.
        let output = std::process::Command::new("df")
            .arg("-Pk")
            .arg(dir)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        let line = text.lines().nth(1)?;
        // Counted from the end: the first column, a device name, may hold
        // spaces. The last is the mount point, which may too, so the
        // columns are found between them.
        let numbers: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .map_while(|column| column.trim_end_matches('%').parse().ok())
            .collect();
        numbers.get(2)?.checked_mul(1024)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// Reports what the next start of this version of the server would do to
/// the database in `data_dir`: nothing, a migration with its backup, or a
/// refusal because the database is newer. Read-only; it works beside a
/// running server and on a directory any version wrote.
pub fn upgrade_check(data_dir: &Path) -> Result<UpgradeCheck> {
    let (schema_version, last_started_by) = read_schema(data_dir)?;
    let action = match schema_version {
        SCHEMA_VERSION => UpgradeAction::None,
        // A file SQLite has not written a schema to yet.
        0 => UpgradeAction::None,
        older if (1..SCHEMA_VERSION).contains(&older) => UpgradeAction::Migrate {
            from: older,
            to: SCHEMA_VERSION,
        },
        _ => UpgradeAction::Refuse,
    };
    let size = |name: String| std::fs::metadata(data_dir.join(name)).map_or(0, |found| found.len());
    let database_bytes = size(DB_FILE_NAME.to_owned()) + size(format!("{DB_FILE_NAME}-wal"));
    let free_bytes = free_bytes(data_dir);
    // The copy is never larger than the database; the margin is for the
    // migration itself, which writes to the log.
    let needed = database_bytes
        .saturating_add(database_bytes / 10)
        .saturating_add(1024 * 1024);
    Ok(UpgradeCheck {
        schema_version,
        supported_schema_version: SCHEMA_VERSION,
        last_started_by,
        action,
        backup_dir: data_dir.to_path_buf(),
        backup_name: matches!(action, UpgradeAction::Migrate { .. })
            .then(|| crate::store::backup_pattern(SCHEMA_VERSION)),
        database_bytes,
        free_bytes,
        room_for_backup: free_bytes.map(|free| free >= needed),
    })
}

fn backup_files(data_dir: &Path) -> Result<Vec<Backup>> {
    let unreadable = |error: std::io::Error| {
        OperatorError::Storage(format!("cannot read {}: {error}", data_dir.display()))
    };
    let mut backups = Vec::new();
    for entry in std::fs::read_dir(data_dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let (kind, before_schema_version) =
            if let Some(rest) = file_name.strip_prefix(BACKUP_PREFIX) {
                (
                    BackupKind::PreMigration,
                    rest.split('-').next().and_then(|n| n.parse().ok()),
                )
            } else if file_name.starts_with(ON_DEMAND_BACKUP_PREFIX) {
                (BackupKind::OnDemand, None)
            } else {
                continue;
            };
        // Never a link or a directory: pruning removes what is listed.
        let Ok(found) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !found.is_file() {
            continue;
        }
        let modified_ms = found
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|since| i64::try_from(since.as_millis()).ok());
        backups.push(Backup {
            kind,
            path: entry.path(),
            size_bytes: found.len(),
            modified_at: modified_ms.map(rfc3339_from_ms),
            age_secs: modified_ms
                .map(|at| u64::try_from(now_ms().saturating_sub(at) / 1000).unwrap_or(0)),
            before_schema_version,
            file_name,
        });
    }
    backups.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    Ok(backups)
}

/// The backups in `data_dir`, by file name: first the ones [`backup`] wrote
/// there, oldest first, then the ones servers wrote before migrating its
/// database, oldest first for one schema version. A backup [`backup`] wrote
/// elsewhere, or under a name of the operator's, is not listed.
///
/// A backup is a whole copy of the database. It keeps everything the board
/// held then, including the text of messages that were deleted or edited
/// afterwards. A backup from before an upgrade should not be kept longer
/// than it takes to trust the upgrade; see [`prune_backups`].
pub fn list_backups(data_dir: &Path) -> Result<Vec<Backup>> {
    database_path(data_dir)?;
    backup_files(data_dir)
}

/// Deletes every backup [`list_backups`] finds that a server wrote before a
/// migration, and returns what it deleted. On-demand backups and the
/// database itself are never touched. Fails on the first file that cannot
/// be removed, having removed the ones before it.
pub fn prune_backups(data_dir: &Path) -> Result<Vec<Backup>> {
    let mut backups = list_backups(data_dir)?;
    backups.retain(|backup| backup.kind == BackupKind::PreMigration);
    for backup in &backups {
        std::fs::remove_file(&backup.path).map_err(|error| {
            OperatorError::Storage(format!("cannot delete {}: {error}", backup.path.display()))
        })?;
    }
    Ok(backups)
}

/// Writes a consistent copy of the database in `data_dir`, and returns where
/// it is and what it holds. It works beside a running server, which goes on
/// writing while the copy is made, and on a stopped board.
///
/// With no `to`, the copy goes into `data_dir` as
/// `openboard.db.backup-<UTC time>`. A `to` that is a directory gets a file
/// of that name inside it, and any other `to` is the path of the file to
/// write. The file is created private to its owner and never replaces one
/// that exists: that fails with [`OperatorError::BackupExists`]. Any other
/// failure is [`OperatorError::BackupNotWritten`], and leaves no file.
///
/// The copy is one SQLite database, made in one read transaction, so it
/// holds the board as it was at one moment. It is checked before this
/// returns: it opens and passes `PRAGMA quick_check`. It holds what the
/// database holds: hashes of tokens and session secrets, and the text of
/// every message, including messages deleted after it was taken. It does
/// not hold the board's certificate and key files.
///
/// The database is opened as every function here opens it. A database
/// newer than this version fails with [`OperatorError::Storage`], and an
/// older one is copied as it is: nothing is migrated.
pub fn backup(data_dir: &Path, to: Option<&Path>) -> Result<BackupWritten> {
    let (conn, _) = open(data_dir, false)?;
    let schema_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let path = match to {
        None => data_dir.join(crate::store::on_demand_backup_file_name()),
        Some(dir) if dir.is_dir() => dir.join(crate::store::on_demand_backup_file_name()),
        Some(file) => file.to_path_buf(),
    };
    let created_at = now_rfc3339();
    match crate::store::write_copy(&conn, &path, schema_version) {
        Ok(bytes) => Ok(BackupWritten {
            path,
            bytes,
            schema_version,
            created_at,
        }),
        Err(CopyError::Create(error)) => Err(match error.kind() {
            std::io::ErrorKind::AlreadyExists => OperatorError::BackupExists(path),
            std::io::ErrorKind::NotFound => OperatorError::BackupNotWritten(
                path,
                "the directory it would go in does not exist".to_owned(),
            ),
            std::io::ErrorKind::PermissionDenied => OperatorError::BackupNotWritten(
                path,
                "this user may not create files in that directory".to_owned(),
            ),
            _ => OperatorError::BackupNotWritten(path, error.to_string()),
        }),
        Err(CopyError::Write(detail)) => Err(OperatorError::BackupNotWritten(path, detail)),
    }
}

/// One grant, as the operator commands show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantInfo {
    pub id: String,
    pub board: String,
    /// `*`, `build/` or `build/api`.
    pub pattern: String,
    /// The handle of a principal, a group (`agents`, `people`, `services`)
    /// or `everyone`.
    pub grantee: String,
    pub verbs: String,
    pub expires_at: Option<String>,
    /// Expired: it no longer applies.
    pub expired: bool,
    /// The handle that made it, or `operator`.
    pub created_by: String,
    pub created_at: String,
}

/// A principal's access to one channel, and the grants that decide it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explained {
    pub verbs: String,
    /// Empty when no grant applies, which means no access.
    pub deciding: Vec<GrantInfo>,
}

fn open_grants(data_dir: &Path, write: bool) -> Result<Connection> {
    let (conn, _) = open(data_dir, write)?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < SCHEMA_VERSION {
        return Err(OperatorError::NotMigrated);
    }
    Ok(conn)
}

fn grant_info(stored: &crate::store::grants::StoredGrant, now: i64) -> GrantInfo {
    use crate::grants::Grantee;
    let grant = &stored.grant;
    GrantInfo {
        id: grant.id.clone(),
        board: stored.board.clone(),
        pattern: grant.pattern.to_string(),
        grantee: match &grant.grantee {
            Grantee::Principal(id) => stored.grantee_handle.clone().unwrap_or_else(|| id.clone()),
            Grantee::Group(group) => group.name().to_owned(),
            Grantee::Everyone => "everyone".to_owned(),
        },
        verbs: grant.verbs.to_string(),
        expires_at: grant.expires_at.map(rfc3339_from_ms),
        expired: !grant.is_active(now),
        created_by: stored.created_by.clone(),
        created_at: rfc3339_from_ms(stored.created_ms),
    }
}

fn grantee_of(conn: &Connection, name: &str) -> Result<crate::grants::Grantee> {
    use crate::grants::{Grantee, Group};
    if name == "everyone" {
        return Ok(Grantee::Everyone);
    }
    if let Some(group) = Group::parse(name) {
        return Ok(Grantee::Group(group));
    }
    match crate::store::grants::principal_by_handle(conn, name)? {
        Some((id, _, _)) => Ok(Grantee::Principal(id)),
        None => Err(OperatorError::NoSuchPrincipal(name.to_owned())),
    }
}

/// Gives `grantee` (a handle, `agents`, `people`, `services` or `everyone`)
/// `verbs` on `pattern` of `board`, optionally for `ttl`. The operator's
/// grants need no authorizing grant: whoever can write the data directory
/// already controls the board. Creates the board when it does not exist.
pub fn grant(
    data_dir: &Path,
    board: &str,
    pattern: &str,
    grantee: &str,
    verbs: &str,
    ttl: Option<Duration>,
) -> Result<GrantInfo> {
    use crate::grants::{Grant, Pattern, Verbs};
    names::validate_board(board).map_err(OperatorError::InvalidName)?;
    let pattern = Pattern::parse(pattern, names::validate_channel)
        .map_err(|error| OperatorError::InvalidGrant(error.to_string()))?;
    let verbs =
        Verbs::parse(verbs).map_err(|error| OperatorError::InvalidGrant(error.to_string()))?;
    let mut conn = open_grants(data_dir, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let grantee = grantee_of(&tx, grantee)?;
    let now = now_ms();
    let expires_at =
        ttl.map(|ttl| now.saturating_add(i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX)));
    Grant {
        id: String::new(),
        pattern: pattern.clone(),
        grantee: grantee.clone(),
        verbs,
        expires_at,
    }
    .validate()
    .map_err(|error| OperatorError::InvalidGrant(error.to_string()))?;
    let board_id = crate::store::ensure_board_for_operator(&tx, board)
        .map_err(|error| OperatorError::Storage(error.to_string()))?;
    invites::end_lapsed(&tx, board_id, crate::store::grants::OPERATOR, now)?;
    let id = crate::store::grants::insert(
        &tx,
        board_id,
        &pattern,
        &grantee,
        verbs,
        expires_at,
        crate::store::grants::OPERATOR,
    )?;
    let stored = crate::store::grants::list(&tx, Some(board_id))?
        .into_iter()
        .find(|stored| stored.grant.id == id)
        .ok_or_else(|| OperatorError::Storage("the new grant vanished".to_owned()))?;
    invites::end_lapsed(&tx, board_id, crate::store::grants::OPERATOR, now)?;
    tx.commit()?;
    Ok(grant_info(&stored, now))
}

/// Removes a grant. Removing one can widen access: removing a grant to
/// `everyone` reopens what it closed to the broader grants.
pub fn ungrant(data_dir: &Path, id: &str) -> Result<GrantInfo> {
    let mut conn = open_grants(data_dir, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    let Some(stored) = crate::store::grants::list(&tx, None)?
        .into_iter()
        .find(|stored| stored.grant.id == id)
    else {
        return Err(OperatorError::NoSuchGrant(id.to_owned()));
    };
    let board_id: i64 = tx.query_row("SELECT board_id FROM grants WHERE id = ?1", [id], |row| {
        row.get(0)
    })?;
    invites::end_lapsed(&tx, board_id, crate::store::grants::OPERATOR, now)?;
    crate::store::grants::remove(&tx, board_id, id, crate::store::grants::OPERATOR)?;
    invites::end_lapsed(&tx, board_id, crate::store::grants::OPERATOR, now)?;
    tx.commit()?;
    Ok(grant_info(&stored, now))
}

/// The grants of one board, or of every board, oldest first.
pub fn list_grants(data_dir: &Path, board: Option<&str>) -> Result<Vec<GrantInfo>> {
    let conn = open_grants(data_dir, false)?;
    let now = now_ms();
    let key = board.map(names::board_key);
    Ok(crate::store::grants::list(&conn, None)?
        .iter()
        .filter(|stored| {
            key.as_ref()
                .is_none_or(|key| names::board_key(&stored.board) == *key)
        })
        .map(|stored| grant_info(stored, now))
        .collect())
}

/// What the principal named `handle` may do in `channel` of `board` by its
/// grants, and which grants decide it.
pub fn explain(data_dir: &Path, board: &str, handle: &str, channel: &str) -> Result<Explained> {
    names::validate_channel(channel).map_err(OperatorError::InvalidName)?;
    let conn = open_grants(data_dir, false)?;
    let Some((id, kind, _)) = crate::store::grants::principal_by_handle(&conn, handle)? else {
        return Err(OperatorError::NoSuchPrincipal(handle.to_owned()));
    };
    let now = now_ms();
    let key = names::board_key(board);
    let stored: Vec<_> = crate::store::grants::list(&conn, None)?
        .into_iter()
        .filter(|stored| names::board_key(&stored.board) == key)
        .collect();
    let grants: Vec<_> = stored.iter().map(|stored| stored.grant.clone()).collect();
    let access =
        crate::grants::evaluate(&grants, &crate::grants::Subject { id, kind }, channel, now);
    Ok(Explained {
        verbs: access.verbs.to_string(),
        deciding: stored
            .iter()
            .filter(|stored| access.deciding.contains(&stored.grant.id))
            .map(|stored| grant_info(stored, now))
            .collect(),
    })
}

/// Whether the principal named `handle` can read anything on any board.
/// False for an agent or person just enrolled on a closed board, which can
/// do nothing until it is granted something.
pub fn has_access(data_dir: &Path, handle: &str) -> Result<bool> {
    let conn = open_grants(data_dir, false)?;
    let Some((id, kind, _)) = crate::store::grants::principal_by_handle(&conn, handle)? else {
        return Err(OperatorError::NoSuchPrincipal(handle.to_owned()));
    };
    let subject = crate::grants::Subject { id, kind };
    let mut boards: std::collections::HashMap<String, Vec<crate::grants::Grant>> =
        std::collections::HashMap::new();
    for stored in crate::store::grants::list(&conn, None)? {
        boards.entry(stored.board).or_default().push(stored.grant);
    }
    let now = now_ms();
    Ok(boards.values().any(|grants| {
        crate::grants::holds_somewhere(grants, &subject, &[], crate::grants::Verb::Read, now)
    }))
}

/// The instance's access mode: whether any enrolled agent or person may
/// create boards, and new boards admit all agents and people.
pub fn access(data_dir: &Path) -> Result<crate::store::Access> {
    let conn = open_grants(data_dir, false)?;
    Ok(crate::store::grants::access(&conn)?)
}

/// What the operator decided about people's agents and CLI logins.
pub fn people_settings(data_dir: &Path) -> Result<PeopleSettings> {
    Ok(identity::people_settings(&open_grants(data_dir, false)?)?)
}

/// Changes the settings given and returns them all. A lower limit applies to
/// tokens minted from now on; the ones that exist keep their expiry.
pub fn set_people_settings(
    data_dir: &Path,
    agent_max_ttl_secs: Option<u64>,
    cli_agents_only: Option<bool>,
) -> Result<PeopleSettings> {
    let mut conn = open_grants(data_dir, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut settings = identity::people_settings(&tx)?;
    if let Some(secs) = agent_max_ttl_secs {
        settings.agent_max_ttl_secs = secs.clamp(1, openboard_api::tokens::MAX_TOKEN_TTL_SECS);
    }
    if let Some(only) = cli_agents_only {
        settings.cli_agents_only = only;
    }
    identity::set_people_settings(&tx, settings)?;
    tx.commit()?;
    Ok(settings)
}

/// Sets the instance's access mode. Closing it changes no existing grant:
/// it only stops new boards admitting everyone, and principals creating
/// boards.
pub fn set_access(data_dir: &Path, access: crate::store::Access) -> Result<()> {
    let conn = open_grants(data_dir, true)?;
    crate::store::grants::set_access(&conn, access)?;
    Ok(())
}
