//! Principals, credentials, invites and the security log.
//!
//! Everything here is plain SQL on a connection the caller owns, so the
//! running server and the operator functions, which use a second connection,
//! share one implementation. Callers wrap mutations in a transaction.
//!
//! Secrets never reach the database: a token, a browser session's cookie
//! value, an enrolment code and a person's sign-in code are stored only as
//! SHA-256 digests and are looked up by digest, so no secret is ever
//! compared byte by byte.
//!
//! An agent's token and a person's browser session are both rows of
//! `credentials`, and an agent's enrolment code and a person's sign-in code
//! are both rows of `invites`. What tells them apart is the kind of the
//! principal they belong to and the prefix of the secret, which is part of
//! what is hashed: a token cannot be presented as a session cookie or the
//! other way round, and neither kind of code can be spent at the other's
//! endpoint.

use std::net::IpAddr;

use openboard_api::auth::{bind_token, token_audience, CredentialInfo, TOKEN_PREFIX};
use openboard_api::web::WEB_CODE_PREFIX;
use openboard_api::ActorKind;
use rusqlite::{params, Connection, OptionalExtension, Row};
use sha2::{Digest, Sha256};
use url::Url;

use crate::authz::Principal;
use crate::chain::hex;
use crate::names::handle_key;
use crate::store::manifests::Of;
use crate::store::person_invites;
use crate::store::skills;
use crate::store::StoreError;
use crate::time::{now_rfc3339, rfc3339_from_ms};
use openboard_api::agents::SkillRecord;

/// Random bytes in a token and in an enrolment code.
const SECRET_BYTES: usize = 32;
/// The longest secret, in hex, of a token that names no board, or of a
/// session. Anything longer is malformed.
const MAX_TOKEN_HEX: usize = 128;

/// Prefix of a session cookie's value, so secret scanners can recognise
/// one and so that it can never be taken for a bearer token.
pub(crate) const SESSION_PREFIX: &str = "obs_";
/// Domain separation of the anti-CSRF token derived from a session secret.
const CSRF_DOMAIN: &[u8] = b"openboard.csrf.v1\n";

/// `meta` keys.
pub(crate) const META_MODE: &str = "mode";
pub(crate) const META_URL: &str = "public_url";
/// `1` when the last network start was given its public URL, else `0`.
pub(crate) const META_URL_CONFIGURED: &str = "public_url_configured";
/// The pin of the board's self-signed certificate. Absent on a board that
/// serves a supplied certificate.
pub(crate) const META_FINGERPRINT: &str = "fingerprint";
/// How clients come to trust the board's certificate. Absent when they pin
/// a self-signed one; [`TRUST_AUTHORITIES`] once a supplied certificate was
/// served, after which the board never serves a self-signed one again.
pub(crate) const META_TRUST: &str = "tls_trust";
pub(crate) const TRUST_AUTHORITIES: &str = "authorities";
/// The version, commit and time of the server that last started on the
/// directory. Written on every start; a server older than 0.1.0 writes
/// none of them and reads none of them.
pub(crate) const META_STARTED_VERSION: &str = "last_started_version";
pub(crate) const META_STARTED_COMMIT: &str = "last_started_commit";
pub(crate) const META_STARTED_AT: &str = "last_started_at";

/// Security log entry types.
pub mod log_kinds {
    /// A server started on the data directory. The detail holds the mode.
    pub const SERVER_STARTED: &str = "server.started";
    /// A local data directory became a network one.
    pub const MODE_UPGRADED: &str = "mode.upgraded";
    /// The data directory was plainly a network one, by its certificate or
    /// its agents, while its recorded mode was missing or said local. The
    /// record was put right and the board served as a network one.
    pub const MODE_REPAIRED: &str = "mode.repaired";
    /// The board began serving a certificate its operator supplied.
    pub const CERTIFICATE_SUPPLIED: &str = "certificate.supplied";
    pub const INVITE_CREATED: &str = "invite.created";
    /// A pending invite was withdrawn when its principal was revoked.
    pub const INVITE_REVOKED: &str = "invite.revoked";
    pub const ENROL_SUCCEEDED: &str = "enrol.succeeded";
    pub const ENROL_FAILED: &str = "enrol.failed";
    /// A person swapped a sign-in code for a browser session. The entry
    /// names the session's credential.
    pub const WEB_LOGIN_SUCCEEDED: &str = "web.login.succeeded";
    pub const WEB_LOGIN_FAILED: &str = "web.login.failed";
    pub const CREDENTIAL_REVOKED: &str = "credential.revoked";
    /// A derived token was minted. The detail holds its board and scope.
    pub const TOKEN_DERIVED: &str = "token.derived";
    pub const TOKEN_RENEWED: &str = "token.renewed";
    pub const LOGOUT: &str = "logout";
    /// The detail of these names the provider.
    pub const SIGNIN_PROVIDER_ADDED: &str = "signin.provider.added";
    pub const SIGNIN_PROVIDER_CHANGED: &str = "signin.provider.changed";
    pub const SIGNIN_PROVIDER_REMOVED: &str = "signin.provider.removed";
    /// A person was linked to an account at a provider, or an operator
    /// named the account to link at their first sign-in.
    pub const SIGNIN_LINKED: &str = "signin.person.linked";
    /// An operator removed a person's link, or waiting link, at a provider.
    pub const SIGNIN_UNLINKED: &str = "signin.person.unlinked";
    /// A manager invited a person.
    pub const PERSON_INVITE_CREATED: &str = "person_invite.created";
    /// An invite a manager made was used, cancelled or ended.
    pub const PERSON_INVITE_ENDED: &str = "person_invite.ended";
    pub const SKILLS_APPROVED: &str = "skills.approved";
    pub const SKILLS_WITHDRAWN: &str = "skills.withdrawn";
    pub const AUTH_FAILED: &str = "auth.failed";
    /// A client address or a credential ran into a rate limit. Written once
    /// per address or credential per window.
    pub const RATE_LIMITED: &str = "rate.limited";
    /// Failure entries were dropped for the rest of the minute because the
    /// log's budget for them was spent.
    pub const LOG_SUPPRESSED: &str = "log.suppressed";
    /// Old entries were removed under the retention settings. The detail
    /// holds how many.
    pub const LOG_PRUNED: &str = "log.pruned";
}

/// `n` bytes from the operating system's random number generator, in hex.
pub(crate) fn random_hex(n: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes)
        .map_err(|error| format!("the system random number generator failed: {error}"))?;
    Ok(hex(&bytes))
}

pub(crate) fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn secret_lookup_hash(presented: &str, prefix: &str) -> Option<String> {
    let secret = presented.strip_prefix(prefix)?;
    let well_formed =
        (SECRET_BYTES * 2..=MAX_TOKEN_HEX).contains(&secret.len()) && is_lower_hex(secret);
    well_formed.then(|| sha256_hex(presented))
}

pub(crate) fn canonical_url(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    (url.scheme() == "https").then(|| url.origin().ascii_serialization())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lookup {
    pub hash: String,
    pub audience: Option<String>,
}

/// What to look a presented token up by, or `None` when the text cannot be a
/// token, in which case nothing is looked up.
pub(crate) fn token_lookup_hash(presented: &str) -> Option<Lookup> {
    let Some((secret, _)) = presented.strip_prefix(TOKEN_PREFIX)?.split_once('_') else {
        return secret_lookup_hash(presented, TOKEN_PREFIX).map(|hash| Lookup {
            hash,
            audience: None,
        });
    };
    if secret.len() != SECRET_BYTES * 2 || !is_lower_hex(secret) {
        return None;
    }
    let audience = canonical_url(&token_audience(presented)?)?;
    Some(Lookup {
        hash: sha256_hex(presented),
        audience: Some(audience),
    })
}

fn new_token(conn: &Connection) -> Result<String, String> {
    let recorded = meta_get(conn, META_URL)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "the board has no recorded URL to name in a token".to_owned())?;
    let secret = random_hex(SECRET_BYTES)?;
    canonical_url(&recorded)
        .map(|url| bind_token(&secret, &url))
        .filter(|token| token_lookup_hash(token).is_some())
        .ok_or_else(|| format!("the board's URL, {recorded}, cannot be named in a token"))
}

/// The digest to look a presented session cookie value up by, or `None`
/// when the text cannot be one. The prefix differs from a token's, so a
/// token is never accepted from the cookie, nor a session from the
/// `Authorization` header.
pub(crate) fn session_lookup_hash(presented: &str) -> Option<String> {
    secret_lookup_hash(presented, SESSION_PREFIX)
}

/// The anti-CSRF token of the session whose cookie value is `session`. It
/// is derived, so nothing more is stored, and it cannot be turned back into
/// the cookie value.
pub(crate) fn csrf_token(session: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(CSRF_DOMAIN);
    hasher.update(session.as_bytes());
    hex(&hasher.finalize())
}

/// Compares two strings in time that depends only on their lengths.
pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut difference = 0u8;
    for (x, y) in a.iter().zip(b) {
        difference |= x ^ y;
    }
    std::hint::black_box(difference) == 0
}

/// The client address as the security log records it: the last octet of an
/// IPv4 address and the last 80 bits of an IPv6 address are zeroed.
pub(crate) fn truncate_ip(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            std::net::Ipv4Addr::new(a, b, c, 0).to_string()
        }
        IpAddr::V6(v6) => {
            let [a, b, c, ..] = v6.segments();
            std::net::Ipv6Addr::new(a, b, c, 0, 0, 0, 0, 0).to_string()
        }
    }
}

pub(crate) fn parse_actor_kind(name: &str) -> Option<ActorKind> {
    Some(match name {
        "local" => ActorKind::Local,
        "person" => ActorKind::Person,
        "service" => ActorKind::Service,
        "agent" => ActorKind::Agent,
        "bridge" => ActorKind::Bridge,
        _ => return None,
    })
}

pub(crate) fn actor_kind_name(kind: ActorKind) -> &'static str {
    match kind {
        ActorKind::Local => "local",
        ActorKind::Person => "person",
        ActorKind::Service => "service",
        ActorKind::Agent => "agent",
        ActorKind::Bridge => "bridge",
    }
}

fn kind_from_row(row: &Row<'_>, at: usize) -> rusqlite::Result<ActorKind> {
    let kind: String = row.get(at)?;
    parse_actor_kind(&kind).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            at,
            rusqlite::types::Type::Text,
            "unknown principal kind".into(),
        )
    })
}

// ---------------------------------------------------------------------------
// Meta
// ---------------------------------------------------------------------------

pub(crate) fn meta_get(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
        row.get(0)
    })
    .optional()
}

/// The `meta` key of [`PeopleSettings::agent_max_ttl_secs`].
const META_AGENT_MAX_TTL: &str = "person_agent_max_ttl_secs";
/// The `meta` key of [`PeopleSettings::cli_agents_only`].
const META_CLI_AGENTS_ONLY: &str = "person_cli_agents_only";

/// The operator's policy for people's agents and CLI logins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeopleSettings {
    /// The longest a token a person mints for an agent may last, in seconds.
    pub agent_max_ttl_secs: u64,
    /// A person's CLI login may read and manage the person's agents, and
    /// nothing else.
    pub cli_agents_only: bool,
}

/// [`PeopleSettings::agent_max_ttl_secs`] until the operator sets it.
pub const DEFAULT_AGENT_MAX_TTL_SECS: u64 = 30 * 24 * 60 * 60;

pub(crate) fn people_settings(conn: &Connection) -> rusqlite::Result<PeopleSettings> {
    Ok(PeopleSettings {
        agent_max_ttl_secs: meta_get(conn, META_AGENT_MAX_TTL)?
            .and_then(|secs| secs.parse().ok())
            .unwrap_or(DEFAULT_AGENT_MAX_TTL_SECS),
        cli_agents_only: meta_get(conn, META_CLI_AGENTS_ONLY)?.as_deref() == Some("1"),
    })
}

pub(crate) fn set_people_settings(
    conn: &Connection,
    settings: PeopleSettings,
) -> rusqlite::Result<()> {
    meta_set(
        conn,
        META_AGENT_MAX_TTL,
        &settings.agent_max_ttl_secs.to_string(),
    )?;
    meta_set(
        conn,
        META_CLI_AGENTS_ONLY,
        if settings.cli_agents_only { "1" } else { "0" },
    )
}

pub(crate) fn meta_set(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(crate) fn meta_delete(conn: &Connection, key: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM meta WHERE key = ?1", [key])?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Security log
// ---------------------------------------------------------------------------

/// One security log entry to append. Never holds a secret.
#[derive(Debug, Clone, Default)]
pub(crate) struct LogEntry<'a> {
    pub kind: &'a str,
    /// The principal's handle.
    pub principal: Option<&'a str>,
    pub credential_id: Option<&'a str>,
    pub client: Option<IpAddr>,
    pub detail: Option<&'a str>,
}

pub(crate) fn log(conn: &Connection, entry: &LogEntry<'_>) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO security_log (at, kind, principal, credential_id, client, detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            now_rfc3339(),
            entry.kind,
            entry.principal,
            entry.credential_id,
            entry.client.map(truncate_ip),
            entry.detail
        ],
    )?;
    Ok(())
}

const LOG_DELETE_TRIGGER: &str = "security_log_is_append_only_delete";

/// Removes security log entries written before `cutoff`, an RFC 3339
/// timestamp as the log stores them, and the oldest entries beyond the
/// newest `max_entries`. When anything was removed, one
/// [`log_kinds::LOG_PRUNED`] entry records how many. Returns that number.
///
/// The log is append-only: a trigger refuses every `DELETE`. This function
/// is the one exception, and it is deliberate about it. It drops that
/// trigger, deletes, and creates the trigger again exactly as the schema
/// defines it. The caller runs it in one write transaction, so no other
/// connection ever sees the log without its trigger, and a failure part-way
/// rolls everything back.
pub(crate) fn prune_log(
    conn: &Connection,
    cutoff: &str,
    max_entries: u64,
) -> rusqlite::Result<u64> {
    let keep = i64::try_from(max_entries).unwrap_or(i64::MAX);
    // The newest entry that is beyond the count, if the log is that long.
    let overflow: Option<i64> = conn
        .query_row(
            "SELECT id FROM security_log ORDER BY id DESC LIMIT 1 OFFSET ?1",
            [keep],
            |row| row.get(0),
        )
        .optional()?;
    let overflow = overflow.unwrap_or(0);
    let doomed: i64 = conn.query_row(
        "SELECT count(*) FROM security_log WHERE at < ?1 OR id <= ?2",
        params![cutoff, overflow],
        |row| row.get(0),
    )?;
    if doomed == 0 {
        return Ok(0);
    }
    let definition: String = conn.query_row(
        "SELECT sql FROM sqlite_schema WHERE type = 'trigger' AND name = ?1",
        [LOG_DELETE_TRIGGER],
        |row| row.get(0),
    )?;
    conn.execute_batch(&format!("DROP TRIGGER {LOG_DELETE_TRIGGER}"))?;
    let removed = conn.execute(
        "DELETE FROM security_log WHERE at < ?1 OR id <= ?2",
        params![cutoff, overflow],
    )?;
    conn.execute_batch(&definition)?;
    log(
        conn,
        &LogEntry {
            kind: log_kinds::LOG_PRUNED,
            detail: Some(&format!("{removed} entries removed by retention")),
            ..LogEntry::default()
        },
    )?;
    Ok(removed as u64)
}

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// A credential and the principal it belongs to. Holds no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Credential {
    pub id: String,
    pub principal_id: String,
    pub handle: String,
    pub kind: ActorKind,
    pub created_ms: i64,
    pub expires_ms: i64,
    pub revoked_ms: Option<i64>,
    pub last_used_ms: Option<i64>,
    /// The credential this one was derived from (A9).
    pub parent_id: Option<String>,
    /// The profile a derived token is bound to.
    pub profile: Option<String>,
    pub agent_id: Option<String>,
    pub machine: Option<String>,
    pub renewable_until_ms: Option<i64>,
    pub renew_ttl_ms: Option<i64>,
    /// The scopes of this credential and every credential above it, as
    /// (board, `pattern=verbs` entries separated by spaces). Filled in by
    /// [`authenticate`]; empty from the other lookups.
    pub scopes: Vec<(String, String)>,
}

impl Credential {
    /// Made with `openboard agent token` from another credential.
    pub(crate) fn derived(&self) -> bool {
        self.parent_id.is_some()
    }

    pub(crate) fn principal(&self) -> Principal {
        Principal {
            id: self.principal_id.clone(),
            kind: self.kind,
            handle: self.handle.clone(),
        }
    }

    pub(crate) fn info(&self) -> CredentialInfo {
        CredentialInfo {
            id: self.id.clone(),
            principal: self.handle.clone(),
            kind: self.kind,
            created_at: rfc3339_from_ms(self.created_ms),
            expires_at: rfc3339_from_ms(self.expires_ms),
            renewable_until: self.renewable_until_ms.map(rfc3339_from_ms),
            revoked_at: self.revoked_ms.map(rfc3339_from_ms),
            last_used_at: self.last_used_ms.map(rfc3339_from_ms),
            parent: self.parent_id.clone(),
            profile: self.profile.clone(),
            agent_id: self.agent_id.clone(),
            machine: self.machine.clone(),
        }
    }

    pub(crate) fn usable_at(&self, now_ms: i64) -> bool {
        self.revoked_ms.is_none() && now_ms < self.expires_ms
    }

    pub(crate) fn renewable_at(&self, now_ms: i64) -> bool {
        self.revoked_ms.is_none() && self.renewable_until_ms.is_some_and(|until| now_ms < until)
    }
}

/// The credential a secret's digest belongs to, whatever state it is in.
/// Unlike [`authenticate`] this changes nothing.
pub(crate) fn find_credential_by_hash(
    conn: &Connection,
    token_hash: &str,
) -> rusqlite::Result<Option<Credential>> {
    let columns = credential_columns(conn)?;
    conn.query_row(
        &format!("SELECT {columns} FROM {CREDENTIAL_FROM} WHERE c.token_hash = ?1"),
        [token_hash],
        credential_from_row,
    )
    .optional()
}

const CREDENTIAL_COLUMNS: &str = "c.id, c.principal_id, p.handle, p.kind, c.created_ms, \
                                  c.expires_ms, c.revoked_ms, c.last_used_ms, c.parent_id, \
                                  c.profile, c.agent_id, c.machine, c.renewable_until_ms, \
                                  c.renew_ttl_ms";

const CREDENTIAL_COLUMNS_V9: &str = "c.id, c.principal_id, p.handle, p.kind, c.created_ms, \
                                     c.expires_ms, c.revoked_ms, c.last_used_ms, c.parent_id, \
                                     c.profile, c.agent_id, c.machine, NULL, NULL";

const CREDENTIAL_COLUMNS_V8: &str = "c.id, c.principal_id, p.handle, p.kind, c.created_ms, \
                                     c.expires_ms, c.revoked_ms, c.last_used_ms, c.parent_id, \
                                     c.profile, NULL, NULL, NULL, NULL";

/// The same columns from a database older than schema 5, which the offline
/// operator tools read without migrating: no credential is derived there.
const CREDENTIAL_COLUMNS_V4: &str = "c.id, c.principal_id, p.handle, p.kind, c.created_ms, \
                                     c.expires_ms, c.revoked_ms, c.last_used_ms, NULL, NULL, \
                                     NULL, NULL, NULL, NULL";

/// The credential columns this database has.
fn credential_columns(conn: &Connection) -> rusqlite::Result<&'static str> {
    let has = |column: &str| -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('credentials') WHERE name = ?1)",
            [column],
            |row| row.get(0),
        )
    };
    Ok(if has("renewable_until_ms")? {
        CREDENTIAL_COLUMNS
    } else if has("agent_id")? {
        CREDENTIAL_COLUMNS_V9
    } else if has("parent_id")? {
        CREDENTIAL_COLUMNS_V8
    } else {
        CREDENTIAL_COLUMNS_V4
    })
}

const CREDENTIAL_FROM: &str = "credentials c JOIN principals p ON p.id = c.principal_id";

fn credential_from_row(row: &Row<'_>) -> rusqlite::Result<Credential> {
    Ok(Credential {
        id: row.get(0)?,
        principal_id: row.get(1)?,
        handle: row.get(2)?,
        kind: kind_from_row(row, 3)?,
        created_ms: row.get(4)?,
        expires_ms: row.get(5)?,
        revoked_ms: row.get(6)?,
        last_used_ms: row.get(7)?,
        parent_id: row.get(8)?,
        profile: row.get(9)?,
        agent_id: row.get(10)?,
        machine: row.get(11)?,
        renewable_until_ms: row.get(12)?,
        renew_ttl_ms: row.get(13)?,
        scopes: Vec::new(),
    })
}

/// The deepest a chain of derived tokens goes.
pub(crate) const MAX_TOKEN_DEPTH: i64 = 8;
pub(crate) const MAX_AGENTS_PER_PERSON: i64 = 100;

/// A credential and every credential its life and scope depend on, nearest
/// first. It ends at a person's agent: that belongs to the person, not to
/// the login that minted it.
struct Link {
    revoked_ms: Option<i64>,
    expires_ms: i64,
    renewable_until_ms: Option<i64>,
    board: Option<String>,
    scope: Option<String>,
}

fn chain(conn: &Connection, credential_id: &str) -> rusqlite::Result<Vec<Link>> {
    conn.prepare_cached(
        "WITH RECURSIVE chain(id, parent_id, revoked_ms, expires_ms, renewable_until_ms, board,
                              scope, owned, depth) AS (
             SELECT id, parent_id, revoked_ms, expires_ms, renewable_until_ms, board, scope,
                    owned, 0
               FROM credentials WHERE id = ?1
             UNION ALL
             SELECT c.id, c.parent_id, c.revoked_ms, c.expires_ms, c.renewable_until_ms, c.board,
                    c.scope, c.owned, chain.depth + 1
               FROM credentials c JOIN chain ON c.id = chain.parent_id
              WHERE chain.depth < ?2 AND NOT chain.owned)
         SELECT revoked_ms, expires_ms, renewable_until_ms, board, scope FROM chain ORDER BY depth",
    )?
    .query_map(params![credential_id, MAX_TOKEN_DEPTH + 1], |row| {
        Ok(Link {
            revoked_ms: row.get(0)?,
            expires_ms: row.get(1)?,
            renewable_until_ms: row.get(2)?,
            board: row.get(3)?,
            scope: row.get(4)?,
        })
    })?
    .collect()
}

/// What a presented token resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuthOutcome {
    Valid(Credential),
    Unknown,
    Expired(Credential),
    Revoked(Credential),
    OtherBoard(Option<Credential>),
    Replaced(Credential, i64),
    Previous(Credential, String),
    RefusedOnly(Credential),
}

/// Resolves a token or session to its credential and principal. A valid
/// credential's last-used time is refreshed when it is at least
/// `last_used_interval_ms` old, so that reads do not all become writes.
pub(crate) fn authenticate(
    conn: &Connection,
    lookup: &Lookup,
    now_ms: i64,
    last_used_interval_ms: i64,
    renewing: bool,
) -> rusqlite::Result<AuthOutcome> {
    let found = conn
        .query_row(
            &format!("SELECT {CREDENTIAL_COLUMNS} FROM {CREDENTIAL_FROM} WHERE c.token_hash = ?1"),
            [&lookup.hash],
            credential_from_row,
        )
        .optional()?;
    if let Some(audience) = &lookup.audience {
        let own = meta_get(conn, META_URL)?.and_then(|url| canonical_url(&url));
        if own.as_ref() != Some(audience) {
            return Ok(AuthOutcome::OtherBoard(found));
        }
    }
    // Stays below the other-board check, so a secret shown elsewhere revokes nothing.
    let Some(credential) = found else {
        return replaced_outcome(conn, &lookup.hash, now_ms);
    };
    let mut credential = credential;
    let links = if credential.derived() {
        chain(conn, &credential.id)?
    } else {
        Vec::new()
    };
    // A derived token is only as alive as every token above it.
    if credential.revoked_ms.is_some() || links.iter().any(|link| link.revoked_ms.is_some()) {
        return Ok(AuthOutcome::Revoked(credential));
    }
    let expired =
        now_ms >= credential.expires_ms || links.iter().any(|link| now_ms >= link.expires_ms);
    credential.scopes = links
        .into_iter()
        .filter_map(|link| Some((link.board?, link.scope?)))
        .collect();
    if !expired || (renewing && credential.renewable_at(now_ms)) {
        confirm_current_secret(conn, &credential, now_ms)?;
    }
    if expired {
        return Ok(AuthOutcome::Expired(credential));
    }
    let stale = credential
        .last_used_ms
        .is_none_or(|last| now_ms.saturating_sub(last) >= last_used_interval_ms);
    if stale {
        conn.execute(
            "UPDATE credentials SET last_used_ms = ?1 WHERE id = ?2",
            params![now_ms, credential.id],
        )?;
    }
    Ok(AuthOutcome::Valid(credential))
}

fn replaced_outcome(
    conn: &Connection,
    token_hash: &str,
    now_ms: i64,
) -> rusqlite::Result<AuthOutcome> {
    let replaced: Option<(String, i64)> = conn
        .query_row(
            "SELECT credential_id, replaced_ms FROM replaced_secrets WHERE token_hash = ?1",
            [token_hash],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((id, replaced_ms)) = replaced else {
        return Ok(AuthOutcome::Unknown);
    };
    let Some(mut credential) = find_credential(conn, &id)? else {
        return Ok(AuthOutcome::Unknown);
    };
    let Some(previous) = previous_hash(conn, &id)?.filter(|_| credential.revoked_ms.is_none())
    else {
        return Ok(AuthOutcome::Replaced(credential, replaced_ms));
    };
    if previous != token_hash || !credential.renewable_at(now_ms) {
        return Ok(AuthOutcome::RefusedOnly(credential));
    }
    credential.scopes = chain(conn, &id)?
        .into_iter()
        .filter_map(|link| Some((link.board?, link.scope?)))
        .collect();
    let current = conn.query_row(
        "SELECT token_hash FROM credentials WHERE id = ?1",
        [&id],
        |row| row.get(0),
    )?;
    Ok(AuthOutcome::Previous(credential, current))
}

pub(crate) fn previous_hash(
    conn: &Connection,
    credential_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT previous_hash FROM credentials WHERE id = ?1",
        [credential_id],
        |row| row.get(0),
    )
}

fn confirm_current_secret(
    conn: &Connection,
    credential: &Credential,
    now_ms: i64,
) -> rusqlite::Result<()> {
    if credential.renewable_until_ms.is_none() {
        return Ok(());
    }
    if let Some(previous) = previous_hash(conn, &credential.id)? {
        // Grace starts at first use, or siblings revoke the agent after a lost answer.
        conn.execute(
            "UPDATE replaced_secrets SET replaced_ms = ?1
              WHERE credential_id = ?2 AND replaced_ms >=
                    (SELECT replaced_ms FROM replaced_secrets WHERE token_hash = ?3)",
            params![now_ms, credential.id, previous],
        )?;
        conn.execute(
            "UPDATE credentials SET previous_hash = NULL WHERE id = ?1",
            [&credential.id],
        )?;
    }
    Ok(())
}

pub(crate) fn renewal_due(
    conn: &Connection,
    token_hash: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    Ok(find_credential_by_hash(conn, token_hash)?
        .is_some_and(|credential| is_due(&credential, now_ms)))
}

pub(crate) fn is_due(credential: &Credential, now_ms: i64) -> bool {
    credential.renewable_at(now_ms)
        && credential
            .renewable_until_ms
            .is_some_and(|until| credential.expires_ms < until)
        && credential
            .renew_ttl_ms
            .is_some_and(|ttl| now_ms >= credential.expires_ms.saturating_sub(ttl / 2))
}

pub(crate) fn renew(
    conn: &Connection,
    credential: &Credential,
    current: &str,
    presented: &str,
    now_ms: i64,
) -> Result<(String, Credential, String, String), String> {
    let sql = |error: rusqlite::Error| error.to_string();
    let (Some(until), Some(ttl)) = (credential.renewable_until_ms, credential.renew_ttl_ms) else {
        return Err("a token that is not renewable cannot be renewed".to_owned());
    };
    let token = new_token(conn)?;
    conn.execute(
        "INSERT INTO replaced_secrets (token_hash, credential_id, replaced_ms)
         VALUES (?1, ?2, ?3)",
        params![current, credential.id, now_ms],
    )
    .map_err(sql)?;
    let (board, scope) = conn
        .query_row(
            "UPDATE credentials SET token_hash = ?1, expires_ms = ?2, last_used_ms = ?3,
                                    previous_hash = ?6
              WHERE id = ?4 AND token_hash = ?5 RETURNING board, scope",
            params![
                sha256_hex(&token),
                now_ms.saturating_add(ttl).min(until),
                now_ms,
                credential.id,
                current,
                presented
            ],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ))
            },
        )
        .map_err(sql)?;
    let renewed = find_credential(conn, &credential.id)
        .map_err(sql)?
        .ok_or_else(|| "the renewed credential vanished".to_owned())?;
    Ok((token, renewed, board, scope))
}

pub(crate) fn forget_replaced_secrets(conn: &Connection, now_ms: i64) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM replaced_secrets WHERE credential_id IN
             (SELECT id FROM credentials WHERE renewable_until_ms <= ?1)",
        [now_ms],
    )?;
    Ok(())
}

/// Whether this database records which session a CLI login came from. The
/// offline operator tools can open one that has not been migrated yet.
fn records_sessions(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('credentials') WHERE name = 'session_id')",
        [],
        |row| row.get(0),
    )
}

/// Ends the CLI logins made from a browser session and withdraws its unused
/// setup codes. The person's agents are not touched.
fn end_cli_logins(conn: &Connection, session_id: &str, now_ms: i64) -> rusqlite::Result<()> {
    if !records_sessions(conn)? {
        return Ok(());
    }
    conn.execute(
        "UPDATE invites SET revoked_ms = ?1
         WHERE session_id = ?2 AND used_ms IS NULL AND revoked_ms IS NULL",
        params![now_ms, session_id],
    )?;
    let logins: Vec<(String, String)> = conn
        .prepare(
            "UPDATE credentials SET revoked_ms = ?1
             WHERE session_id = ?2 AND revoked_ms IS NULL
             RETURNING id, (SELECT handle FROM principals WHERE id = principal_id)",
        )?
        .query_map(params![now_ms, session_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (id, handle) in &logins {
        log(
            conn,
            &LogEntry {
                kind: log_kinds::CREDENTIAL_REVOKED,
                principal: Some(handle),
                credential_id: Some(id),
                detail: Some("CLI login, with its browser session"),
                ..LogEntry::default()
            },
        )?;
    }
    Ok(())
}

/// Hands the CLI logins and setup codes of one session to another.
pub(crate) fn move_cli_logins(conn: &Connection, from: &str, to: &str) -> rusqlite::Result<()> {
    for table in ["credentials", "invites"] {
        conn.execute(
            &format!("UPDATE {table} SET session_id = ?1 WHERE session_id = ?2"),
            [to, from],
        )?;
    }
    Ok(())
}

/// Whether the credential exists, is not revoked and has not expired. Read
/// from the database every time, because another process may have revoked it.
pub(crate) fn credential_usable(
    conn: &Connection,
    credential_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let links = chain(conn, credential_id)?;
    Ok(!links.is_empty()
        && links
            .iter()
            .all(|link| link.revoked_ms.is_none() && now_ms < link.expires_ms))
}

/// The derived tokens `caller` may see and revoke, live or renewable ones
/// only: every token derived from it, and, for a credential that is not
/// itself derived, every derived token of its principal. With each one's
/// board and scope.
pub(crate) fn derived_tokens(
    conn: &Connection,
    caller: &Credential,
    now_ms: i64,
) -> rusqlite::Result<Vec<(Credential, String, String)>> {
    let sql = format!(
        "WITH RECURSIVE below(id, depth) AS (
             SELECT id, 0 FROM credentials WHERE parent_id = ?1
             UNION ALL
             SELECT c.id, below.depth + 1 FROM credentials c JOIN below ON c.parent_id = below.id
              WHERE below.depth < ?4)
         SELECT {CREDENTIAL_COLUMNS}, c.board, c.scope FROM {CREDENTIAL_FROM}
          WHERE c.parent_id IS NOT NULL AND c.revoked_ms IS NULL
            AND (c.expires_ms > ?3 OR c.renewable_until_ms > ?3)
            AND (c.id IN (SELECT id FROM below) OR (?5 AND c.principal_id = ?2))
          ORDER BY c.created_ms, c.id"
    );
    let rows: Vec<(Credential, String, String)> = conn
        .prepare(&sql)?
        .query_map(
            params![
                caller.id,
                caller.principal_id,
                now_ms,
                MAX_TOKEN_DEPTH + 1,
                !caller.derived()
            ],
            |row| {
                Ok((
                    credential_from_row(row)?,
                    row.get::<_, Option<String>>(14)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(15)?.unwrap_or_default(),
                ))
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    // Live or renewable means every token above is too.
    let mut kept = Vec::new();
    for row in rows {
        let links = chain(conn, &row.0.id)?;
        if links.iter().all(|link| {
            link.revoked_ms.is_none()
                && (now_ms < link.expires_ms
                    || link.renewable_until_ms.is_some_and(|until| now_ms < until))
        }) {
            kept.push(row);
        }
    }
    Ok(kept)
}

/// What a derived token is limited to.
pub(crate) struct Derivation<'a> {
    pub board: &'a str,
    /// `pattern=verbs` entries, already validated.
    pub scope: &'a [String],
    pub ttl_ms: i64,
    pub renew_ms: Option<i64>,
    pub profile: Option<&'a str>,
    pub machine: Option<&'a str>,
    pub manifest: Option<&'a str>,
}

pub(crate) struct AgentRow {
    pub id: String,
    pub name: String,
    pub created_ms: i64,
    pub manifest: Option<String>,
    pub declared_ms: Option<i64>,
    pub vouched: Vec<SkillRecord>,
}

pub(crate) fn agents(conn: &Connection, owner_id: &str) -> rusqlite::Result<Vec<AgentRow>> {
    let mut agents = conn
        .prepare(
            "SELECT a.id, a.name, a.created_ms, m.manifest, m.declared_ms
           FROM agents a
           LEFT JOIN agent_manifests m ON m.id =
                (SELECT max(id) FROM agent_manifests WHERE agent_id = a.id)
          WHERE a.owner_id = ?1 AND a.revoked_ms IS NULL ORDER BY lower(a.name), a.name",
        )?
        .query_map([owner_id], |row| {
            Ok(AgentRow {
                id: row.get(0)?,
                name: row.get(1)?,
                created_ms: row.get(2)?,
                manifest: row.get(3)?,
                declared_ms: row.get(4)?,
                vouched: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<AgentRow>>>()?;
    for agent in &mut agents {
        agent.vouched = skills::records(conn, &Of::Agent(&agent.id), agent.manifest.as_deref())?;
    }
    Ok(agents)
}

fn ensure_agent(
    conn: &Connection,
    owner_id: &str,
    name: &str,
    now_ms: i64,
) -> Result<String, StoreError> {
    let known = conn
        .query_row(
            "SELECT id FROM agents WHERE owner_id = ?1 AND name = ?2 AND revoked_ms IS NULL",
            [owner_id, name],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = known {
        return Ok(id);
    }
    let live: i64 = conn.query_row(
        "SELECT count(*) FROM agents WHERE owner_id = ?1 AND revoked_ms IS NULL",
        [owner_id],
        |row| row.get(0),
    )?;
    if live >= MAX_AGENTS_PER_PERSON {
        return Err(StoreError::TooManyAgents);
    }
    let id = format!("agt_{}", random_hex(8).map_err(StoreError::Other)?);
    conn.execute(
        "INSERT INTO agents (id, owner_id, name, created_ms) VALUES (?1, ?2, ?3, ?4)",
        params![id, owner_id, name, now_ms],
    )?;
    Ok(id)
}

pub(crate) fn revoke_agent(
    conn: &Connection,
    caller: &Credential,
    agent_id: &str,
    client: Option<IpAddr>,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE agents SET revoked_ms = ?1
          WHERE id = ?2 AND owner_id = ?3 AND revoked_ms IS NULL",
        params![now_ms, agent_id, caller.principal_id],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    conn.execute(
        "DELETE FROM agent_manifests WHERE agent_id = ?1",
        [agent_id],
    )?;
    conn.execute("DELETE FROM agent_skills WHERE agent_id = ?1", [agent_id])?;
    let tokens: Vec<String> = conn
        .prepare(
            "UPDATE credentials SET revoked_ms = ?1
              WHERE agent_id = ?2 AND revoked_ms IS NULL RETURNING id",
        )?
        .query_map(params![now_ms, agent_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let detail = format!("by {}, with its agent {agent_id}", caller.id);
    for id in &tokens {
        log(
            conn,
            &LogEntry {
                kind: log_kinds::CREDENTIAL_REVOKED,
                principal: Some(&caller.handle),
                credential_id: Some(id),
                client,
                detail: Some(&detail),
            },
        )?;
    }
    Ok(true)
}

/// Mints a token derived from `parent` (A9): the same principal, its own
/// credential ID, the scope given, and an expiry no later than the
/// parent's. One a person mints from their own login is the person's agent
/// instead: it ends when it expires, or it or the person is revoked, and not
/// with the login. `None` when the chain would be deeper than
/// [`MAX_TOKEN_DEPTH`]. The caller runs this inside a write transaction.
pub(crate) fn derive(
    conn: &Connection,
    parent: &Credential,
    derivation: &Derivation<'_>,
    now_ms: i64,
) -> Result<Option<(String, Credential)>, StoreError> {
    let depth = chain(conn, &parent.id)?.len() as i64;
    if depth >= MAX_TOKEN_DEPTH {
        return Ok(None);
    }
    let owned = parent.kind == ActorKind::Person && !parent.derived();
    let wanted = now_ms.saturating_add(derivation.ttl_ms);
    let expires_ms = if owned {
        wanted
    } else {
        wanted.min(parent.expires_ms)
    };
    let renewable_until = derivation
        .renew_ms
        .filter(|_| owned)
        .map(|renew| now_ms.saturating_add(renew));
    // Always a bearer token, even from a person's browser session: it is
    // for handing to an agent.
    let token = new_token(conn).map_err(StoreError::Other)?;
    let profile = derivation.profile.or(parent.profile.as_deref());
    let agent_id = match profile {
        Some(name) if owned => Some(ensure_agent(conn, &parent.principal_id, name, now_ms)?),
        _ => parent.agent_id.clone(),
    };
    let credential_id = format!("crd_{}", random_hex(8).map_err(StoreError::Other)?);
    conn.execute(
        "INSERT INTO credentials (id, principal_id, token_hash, created_ms, expires_ms,
                                  parent_id, board, scope, profile, owned, agent_id, machine,
                                  renewable_until_ms, renew_ttl_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            credential_id,
            parent.principal_id,
            sha256_hex(&token),
            now_ms,
            expires_ms,
            parent.id,
            derivation.board,
            derivation.scope.join(" "),
            profile,
            owned,
            agent_id,
            derivation.machine.or(parent.machine.as_deref()),
            renewable_until,
            renewable_until.map(|_| derivation.ttl_ms),
        ],
    )?;
    let credential = find_credential(conn, &credential_id)?
        .ok_or_else(|| StoreError::Other("the new credential vanished".to_owned()))?;
    Ok(Some((token, credential)))
}

pub(crate) fn find_credential(
    conn: &Connection,
    credential_id: &str,
) -> rusqlite::Result<Option<Credential>> {
    let columns = credential_columns(conn)?;
    conn.query_row(
        &format!("SELECT {columns} FROM {CREDENTIAL_FROM} WHERE c.id = ?1"),
        [credential_id],
        credential_from_row,
    )
    .optional()
}

pub(crate) fn list_credentials(conn: &Connection) -> rusqlite::Result<Vec<Credential>> {
    let columns = credential_columns(conn)?;
    conn.prepare(&format!(
        "SELECT {columns} FROM {CREDENTIAL_FROM} ORDER BY c.created_ms, c.id"
    ))?
    .query_map([], credential_from_row)?
    .collect()
}

/// Revokes one credential. Returns it as it now stands and whether this call
/// is what revoked it, or `None` when there is no such credential. Revoking a
/// browser session also ends the CLI logins made from it.
pub(crate) fn revoke_credential(
    conn: &Connection,
    credential_id: &str,
    now_ms: i64,
) -> rusqlite::Result<Option<(Credential, bool)>> {
    let changed = conn.execute(
        "UPDATE credentials SET revoked_ms = ?1 WHERE id = ?2 AND revoked_ms IS NULL",
        params![now_ms, credential_id],
    )?;
    if changed == 1 {
        end_cli_logins(conn, credential_id, now_ms)?;
    }
    let found = find_credential(conn, credential_id)?;
    if let Some(credential) = found.as_ref().filter(|_| changed == 1) {
        end_standalone_approvals(conn, &credential.principal_id, now_ms)?;
    }
    Ok(found.map(|credential| (credential, changed == 1)))
}

/// Whether the principal has a top-level credential that can still be used:
/// not revoked, and unexpired or renewable.
pub(crate) fn has_usable_credential(
    conn: &Connection,
    principal_id: &str,
    now_ms: i64,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM credentials
                         WHERE principal_id = ?1 AND parent_id IS NULL AND revoked_ms IS NULL
                           AND (expires_ms > ?2 OR renewable_until_ms > ?2))",
        params![principal_id, now_ms],
        |row| row.get(0),
    )
}

/// Every principal that can still act or sign in again: one with a usable
/// top-level credential, a pending invite, or a sign-in identity at a
/// configured provider that is not disabled.
pub(crate) fn principals_able_to_act(
    conn: &Connection,
    now_ms: i64,
) -> rusqlite::Result<Vec<(String, ActorKind)>> {
    conn.prepare(
        "SELECT id, kind FROM principals WHERE id IN (
             SELECT principal_id FROM credentials
              WHERE parent_id IS NULL AND revoked_ms IS NULL
                AND (expires_ms > ?1 OR renewable_until_ms > ?1)
             UNION SELECT principal_id FROM invites
              WHERE used_ms IS NULL AND revoked_ms IS NULL AND expires_ms > ?1
             UNION SELECT person_id FROM person_identities
              WHERE disabled = 0 AND issuer IN (SELECT issuer FROM signin_providers))",
    )?
    .query_map([now_ms], |row| Ok((row.get(0)?, kind_from_row(row, 1)?)))?
    .collect()
}

/// Ends the operator's approvals of a principal's skills once it has no
/// usable top-level credential. Every revocation of such a credential must
/// call this.
fn end_standalone_approvals(
    conn: &Connection,
    principal_id: &str,
    now_ms: i64,
) -> rusqlite::Result<()> {
    // Offline operator commands can open databases before migration.
    if !conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'agent_skills')",
        [],
        |row| row.get::<_, bool>(0),
    )? || has_usable_credential(conn, principal_id, now_ms)?
    {
        return Ok(());
    }
    conn.execute(
        "UPDATE agent_skills
            SET level = 'self', vouched_ms = ?1,
                vouched_by = (SELECT handle FROM principals WHERE id = ?2)
          WHERE principal_id = ?2 AND level = 'owner'",
        params![now_ms, principal_id],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Principals and invites
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrincipalRow {
    pub id: String,
    pub handle: String,
    pub kind: ActorKind,
    pub created_ms: i64,
    /// Credentials that are neither revoked nor expired.
    pub active_credentials: u64,
    pub pending_invites: u64,
}

pub(crate) fn find_principal(
    conn: &Connection,
    name: &str,
) -> rusqlite::Result<Option<(String, String)>> {
    conn.query_row(
        "SELECT id, handle FROM principals WHERE handle_key = ?1",
        [handle_key(name)],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

pub(crate) fn list_principals(
    conn: &Connection,
    now_ms: i64,
) -> rusqlite::Result<Vec<PrincipalRow>> {
    conn.prepare(
        "SELECT p.id, p.handle, p.kind, p.created_ms,
                (SELECT count(*) FROM credentials c WHERE c.principal_id = p.id
                    AND c.revoked_ms IS NULL AND c.expires_ms > ?1),
                (SELECT count(*) FROM invites i WHERE i.principal_id = p.id
                    AND i.used_ms IS NULL AND i.revoked_ms IS NULL AND i.expires_ms > ?1)
         FROM principals p ORDER BY p.created_ms, p.id",
    )?
    .query_map([now_ms], |row| {
        Ok(PrincipalRow {
            id: row.get(0)?,
            handle: row.get(1)?,
            kind: kind_from_row(row, 2)?,
            created_ms: row.get(3)?,
            active_credentials: row.get::<_, i64>(4)?.max(0) as u64,
            pending_invites: row.get::<_, i64>(5)?.max(0) as u64,
        })
    })?
    .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InviteRow {
    pub id: String,
    pub handle: String,
    /// The kind of the principal the invite is for. An invite for a person
    /// is a sign-in code.
    pub kind: ActorKind,
    pub created_ms: i64,
    pub expires_ms: i64,
}

/// A freshly created invite. `code` is the only copy of the secret.
pub(crate) struct NewInvite {
    pub row: InviteRow,
    pub code: String,
    /// True when the invite also created its principal.
    pub new_principal: bool,
}

/// Who an invite is for, which decides the shape of its code and the one
/// endpoint that takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InviteKind {
    /// An enrolment code, swapped for a bearer token at `POST /v1/join`.
    Agent,
    /// A sign-in code, swapped for a browser session at
    /// `POST /v1/web/login`.
    Person,
    /// A CLI setup code, swapped for a person's bearer token at `/v1/join`.
    PersonCli,
}

impl InviteKind {
    fn actor_kind(self) -> ActorKind {
        match self {
            InviteKind::Agent => ActorKind::Agent,
            InviteKind::Person | InviteKind::PersonCli => ActorKind::Person,
        }
    }

    fn code_prefix(self) -> &'static str {
        match self {
            InviteKind::Agent => "",
            InviteKind::Person => WEB_CODE_PREFIX,
            InviteKind::PersonCli => "obc1_",
        }
    }

    /// Prefix of the secret the code is swapped for.
    fn secret_prefix(self) -> &'static str {
        match self {
            InviteKind::Agent | InviteKind::PersonCli => TOKEN_PREFIX,
            InviteKind::Person => SESSION_PREFIX,
        }
    }

    /// SQL that is true for the principals this kind of code may enrol.
    fn principal_clause(self) -> &'static str {
        match self {
            InviteKind::Agent => "kind <> 'person'",
            InviteKind::Person | InviteKind::PersonCli => "kind = 'person'",
        }
    }
}

pub(crate) fn create_principal(
    conn: &Connection,
    handle: &str,
    kind: ActorKind,
    now_ms: i64,
) -> Result<String, String> {
    let id = format!("prn_{}", random_hex(12)?);
    conn.execute(
        "INSERT INTO principals (id, kind, handle, handle_key, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            id,
            actor_kind_name(kind),
            handle,
            handle_key(handle),
            now_ms
        ],
    )
    .map_err(|error| error.to_string())?;
    Ok(id)
}

/// Creates an invite for the principal `name`, creating the principal when
/// the name is new. An agent's name must already have passed
/// [`crate::names::validate_handle`], and a person's must be what
/// [`crate::names::validate_email`] returned. `token_ttl_ms` is the lifetime
/// of the token or session the code turns into.
pub(crate) fn create_invite(
    conn: &Connection,
    name: &str,
    kind: InviteKind,
    ttl_ms: i64,
    token_ttl_ms: i64,
    now_ms: i64,
) -> Result<NewInvite, String> {
    let sql = |error: rusqlite::Error| error.to_string();
    let existing: Option<(String, String, bool)> = conn
        .query_row(
            &format!(
                "SELECT id, handle, {} FROM principals WHERE handle_key = ?1",
                kind.principal_clause()
            ),
            [handle_key(name)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(sql)?;
    let (principal_id, handle, new_principal) = match existing {
        // The two kinds of name cannot collide, since only a person's holds
        // an `@`. This guards the invariant all the same.
        Some((_, _, false)) => {
            return Err("that name belongs to a principal of another kind".to_owned())
        }
        Some((id, handle, true)) => (id, handle, false),
        None => {
            let id = create_principal(conn, name, kind.actor_kind(), now_ms)?;
            (id, name.to_owned(), true)
        }
    };
    let id = format!("inv_{}", random_hex(8)?);
    let code = format!("{}{}", kind.code_prefix(), random_hex(SECRET_BYTES)?);
    let expires_ms = now_ms.saturating_add(ttl_ms);
    conn.execute(
        "INSERT INTO invites (id, principal_id, code_hash, token_ttl_ms, created_ms, expires_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            id,
            principal_id,
            sha256_hex(&code),
            token_ttl_ms,
            now_ms,
            expires_ms
        ],
    )
    .map_err(sql)?;
    log(
        conn,
        &LogEntry {
            kind: log_kinds::INVITE_CREATED,
            principal: Some(&handle),
            detail: Some(&id),
            ..LogEntry::default()
        },
    )
    .map_err(sql)?;
    Ok(NewInvite {
        row: InviteRow {
            id,
            handle,
            kind: kind.actor_kind(),
            created_ms: now_ms,
            expires_ms,
        },
        code,
        new_principal,
    })
}

/// Invites that can still be used.
pub(crate) fn list_pending_invites(
    conn: &Connection,
    now_ms: i64,
) -> rusqlite::Result<Vec<InviteRow>> {
    conn.prepare(
        "SELECT i.id, p.handle, p.kind, i.created_ms, i.expires_ms
         FROM invites i JOIN principals p ON p.id = i.principal_id
         WHERE i.used_ms IS NULL AND i.revoked_ms IS NULL AND i.expires_ms > ?1
         ORDER BY i.created_ms, i.rowid",
    )?
    .query_map([now_ms], |row| {
        Ok(InviteRow {
            id: row.get(0)?,
            handle: row.get(1)?,
            kind: kind_from_row(row, 2)?,
            created_ms: row.get(3)?,
            expires_ms: row.get(4)?,
        })
    })?
    .collect()
}

/// Whether `code` has the shape of a code of this kind: the kind's prefix
/// and [`SECRET_BYTES`] bytes in lowercase hex. Anything else cannot be one
/// and is refused without touching the database. The two kinds never share
/// a shape, so a code of one kind is refused here for the other.
pub(crate) fn code_is_well_formed(code: &str, kind: InviteKind) -> bool {
    code.strip_prefix(kind.code_prefix())
        .is_some_and(|secret| secret.len() == SECRET_BYTES * 2 && is_lower_hex(secret))
}

/// Swaps a code for a new credential: an agent's enrolment code for a
/// token, a person's sign-in code for a browser session. The code is
/// consumed by one conditional update, so of any number of concurrent
/// attempts with one code exactly one succeeds. Returns the secret, which
/// exists nowhere else, and the credential, or `None` when the code is
/// wrong, expired, withdrawn, already used or of the other kind. A code of
/// the other kind is left unspent.
///
/// The caller runs this inside a write transaction and appends the security
/// log entry.
pub(crate) fn redeem(
    conn: &Connection,
    code: &str,
    kind: InviteKind,
    now_ms: i64,
) -> Result<Option<(String, Credential)>, String> {
    let sql = |error: rusqlite::Error| error.to_string();
    let code_hash = sha256_hex(code);

    let consumed = conn
        .execute(
            &format!(
                "UPDATE invites SET used_ms = ?1
                 WHERE code_hash = ?2 AND used_ms IS NULL AND revoked_ms IS NULL
                   AND expires_ms > ?1
                   AND principal_id IN (SELECT id FROM principals WHERE {})",
                kind.principal_clause()
            ),
            params![now_ms, code_hash],
        )
        .map_err(sql)?;
    if consumed != 1 {
        return Ok(None);
    }
    let (principal_id, token_ttl_ms): (String, i64) = conn
        .query_row(
            "SELECT principal_id, token_ttl_ms FROM invites WHERE code_hash = ?1",
            [&code_hash],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(sql)?;
    let (secret, credential) = issue_credential(conn, kind, &principal_id, now_ms, token_ttl_ms)?;
    if kind == InviteKind::PersonCli {
        conn.execute(
            "UPDATE credentials
                SET (session_id, signin_issuer) =
                    (SELECT session_id, signin_issuer FROM invites WHERE code_hash = ?1)
              WHERE id = ?2",
            params![code_hash, credential.id],
        )
        .map_err(sql)?;
    }
    Ok(Some((secret, credential)))
}

pub(crate) fn issue_credential(
    conn: &Connection,
    kind: InviteKind,
    principal_id: &str,
    now_ms: i64,
    token_ttl_ms: i64,
) -> Result<(String, Credential), String> {
    let sql = |error: rusqlite::Error| error.to_string();
    let token = match kind.secret_prefix() {
        TOKEN_PREFIX => new_token(conn)?,
        prefix => format!("{prefix}{}", random_hex(SECRET_BYTES)?),
    };
    let credential_id = format!("crd_{}", random_hex(8)?);
    conn.execute(
        "INSERT INTO credentials (id, principal_id, token_hash, created_ms, expires_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            credential_id,
            principal_id,
            sha256_hex(&token),
            now_ms,
            now_ms.saturating_add(token_ttl_ms)
        ],
    )
    .map_err(sql)?;
    let credential = find_credential(conn, &credential_id)
        .map_err(sql)?
        .ok_or_else(|| "the new credential vanished".to_owned())?;
    debug_assert!(credential.usable_at(now_ms) || token_ttl_ms <= 0);
    Ok((token, credential))
}

/// What a revocation changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RevokedIds {
    pub principal_id: String,
    pub handle: String,
    pub credentials: Vec<String>,
    pub invites: Vec<String>,
    pub person_invites: Vec<person_invites::Ended>,
}

/// Revokes every live credential and withdraws every pending invite of the
/// principal `name`. Returns `None` when there is no such principal.
pub(crate) fn revoke_principal(
    conn: &Connection,
    name: &str,
    now_ms: i64,
) -> rusqlite::Result<Option<RevokedIds>> {
    let Some((principal_id, handle)) = find_principal(conn, name)? else {
        return Ok(None);
    };
    let ids = |sql: &str| -> rusqlite::Result<Vec<String>> {
        conn.prepare(sql)?
            .query_map([&principal_id], |row| row.get(0))?
            .collect()
    };
    let credentials = ids("SELECT id FROM credentials
         WHERE principal_id = ?1 AND revoked_ms IS NULL ORDER BY created_ms, id")?;
    let invites = ids("SELECT id FROM invites
         WHERE principal_id = ?1 AND used_ms IS NULL AND revoked_ms IS NULL
         ORDER BY created_ms, id")?;
    conn.execute(
        "UPDATE credentials SET revoked_ms = ?1 WHERE principal_id = ?2 AND revoked_ms IS NULL",
        params![now_ms, principal_id],
    )?;
    conn.execute(
        "UPDATE invites SET revoked_ms = ?1
         WHERE principal_id = ?2 AND used_ms IS NULL AND revoked_ms IS NULL",
        params![now_ms, principal_id],
    )?;
    // Offline operator commands can open databases before migration.
    for table in ["person_identities", "github_people"] {
        if conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = ?1)",
            [table],
            |row| row.get::<_, bool>(0),
        )? {
            conn.execute(
                &format!("UPDATE {table} SET disabled = 1 WHERE person_id = ?1"),
                [&principal_id],
            )?;
        }
    }
    if conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'agents')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        conn.execute(
            "UPDATE agents SET revoked_ms = ?1 WHERE owner_id = ?2 AND revoked_ms IS NULL",
            params![now_ms, principal_id],
        )?;
    }
    for table in ["agent_manifests", "agent_skills"] {
        if conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = ?1)",
            [table],
            |row| row.get::<_, bool>(0),
        )? {
            conn.execute(
                &format!(
                    "DELETE FROM {table}
                      WHERE principal_id = ?1
                         OR agent_id IN (SELECT id FROM agents WHERE owner_id = ?1)"
                ),
                [&principal_id],
            )?;
        }
    }
    for id in &credentials {
        log(
            conn,
            &LogEntry {
                kind: log_kinds::CREDENTIAL_REVOKED,
                principal: Some(&handle),
                credential_id: Some(id),
                detail: Some("by operator, with its principal"),
                ..LogEntry::default()
            },
        )?;
    }
    for id in &invites {
        log(
            conn,
            &LogEntry {
                kind: log_kinds::INVITE_REVOKED,
                principal: Some(&handle),
                detail: Some(id),
                ..LogEntry::default()
            },
        )?;
    }
    let person_invites = person_invites::end_by_inviter(conn, &principal_id, now_ms)?;
    Ok(Some(RevokedIds {
        principal_id,
        handle,
        credentials,
        invites,
        person_invites,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_well_formed_tokens_are_looked_up() {
        let hex = "0a".repeat(32);
        let good = format!("{TOKEN_PREFIX}{hex}");
        let lookup = |token: &str, audience: Option<&str>| {
            assert_eq!(
                token_lookup_hash(token),
                Some(Lookup {
                    hash: sha256_hex(token),
                    audience: audience.map(str::to_owned),
                }),
                "{token}"
            );
        };
        lookup(&good, None);
        lookup(&format!("{TOKEN_PREFIX}{}", "0a".repeat(64)), None);
        let bound = bind_token(&hex, "https://board.example");
        lookup(&bound, Some("https://board.example"));
        lookup(
            &bind_token(&hex, "https://Board.Example:443/"),
            Some("https://board.example"),
        );
        let named = |secret: &str| bind_token(secret, "https://board.example");
        for bad in [
            String::new(),
            "obt_".to_owned(),
            "0a".repeat(34),
            format!("{TOKEN_PREFIX}{}", "0a".repeat(31)),
            format!("{TOKEN_PREFIX}{}", "0A".repeat(32)),
            format!("{TOKEN_PREFIX}{}", "zz".repeat(32)),
            format!("{TOKEN_PREFIX}{}", "0a".repeat(65)),
            format!(" {good}"),
            format!("{bound} "),
            format!("{good}_"),
            format!("{good}_!!!"),
            bind_token(&hex, "http://board.example"),
            bind_token(&hex, "https://"),
            bind_token(&hex, "https://board.example\r\n"),
            named(&"0a".repeat(31)),
            named(&"0a".repeat(33)),
            named(&"0A".repeat(32)),
            named(&"zz".repeat(32)),
            named(""),
            bound.replace(TOKEN_PREFIX, SESSION_PREFIX),
        ] {
            assert_eq!(token_lookup_hash(&bad), None, "{bad}");
        }
    }

    #[test]
    fn tokens_and_sessions_never_share_a_shape() {
        let token = format!("{TOKEN_PREFIX}{}", "0a".repeat(32));
        let session = format!("{SESSION_PREFIX}{}", "0a".repeat(32));
        assert!(session_lookup_hash(&session).is_some());
        assert_eq!(session_lookup_hash(&token), None);
        assert_eq!(token_lookup_hash(&session), None);
        assert_ne!(
            session_lookup_hash(&session),
            token_lookup_hash(&token).map(|lookup| lookup.hash)
        );
        let named = bind_token(&"0a".repeat(32), "https://board.example");
        assert_eq!(session_lookup_hash(&named), None);
        assert_eq!(
            session_lookup_hash(&named.replace(TOKEN_PREFIX, SESSION_PREFIX)),
            None
        );

        let agent = "0a".repeat(32);
        let web = format!("{WEB_CODE_PREFIX}{agent}");
        assert!(code_is_well_formed(&agent, InviteKind::Agent));
        assert!(code_is_well_formed(&web, InviteKind::Person));
        assert!(!code_is_well_formed(&web, InviteKind::Agent));
        assert!(!code_is_well_formed(&agent, InviteKind::Person));
        assert!(!code_is_well_formed(WEB_CODE_PREFIX, InviteKind::Person));
    }

    #[test]
    fn spellings_of_one_board_url_are_one() {
        for url in [
            "https://board.example",
            "https://Board.Example",
            "HTTPS://board.example:443",
            "https://board.example/",
        ] {
            assert_eq!(
                canonical_url(url).as_deref(),
                Some("https://board.example"),
                "{url}"
            );
        }
        assert_eq!(
            canonical_url("https://[2001:DB8:0::1]:7878").as_deref(),
            Some("https://[2001:db8::1]:7878")
        );
        assert_eq!(canonical_url("http://board.example"), None);
        assert_eq!(canonical_url("https://board.example:99999"), None);
    }

    #[test]
    fn the_csrf_token_is_bound_to_its_session() {
        let a = format!("{SESSION_PREFIX}{}", "0a".repeat(32));
        let b = format!("{SESSION_PREFIX}{}", "0b".repeat(32));
        assert_eq!(csrf_token(&a), csrf_token(&a));
        assert_ne!(csrf_token(&a), csrf_token(&b));
        assert_eq!(csrf_token(&a).len(), 64);
        // It is not the digest the session is stored under.
        assert_ne!(csrf_token(&a), sha256_hex(&a));

        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "ab"));
        assert!(!constant_time_eq("", "a"));
        assert!(constant_time_eq("", ""));
    }

    #[test]
    fn random_values_are_long_and_differ() {
        let a = random_hex(SECRET_BYTES).unwrap();
        let b = random_hex(SECRET_BYTES).unwrap();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    #[test]
    fn client_addresses_are_truncated() {
        let truncated = |text: &str| truncate_ip(text.parse().unwrap());
        assert_eq!(truncated("192.168.1.77"), "192.168.1.0");
        assert_eq!(truncated("127.0.0.1"), "127.0.0.0");
        assert_eq!(truncated("2001:db8:aa:bb:cc:dd:ee:ff"), "2001:db8:aa::");
        assert_eq!(truncated("::ffff:10.1.2.3"), "10.1.2.0");
    }
}
