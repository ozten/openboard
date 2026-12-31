use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::{open, open_network, OperatorError, Result};
use crate::identity::{self, log_kinds, LogEntry};
use crate::names::{handle_key, validate_email};
use crate::signin::{self, Provider, ProviderKind};
use crate::store::{person_invites, signin as queries, SCHEMA_VERSION};
use crate::time::now_ms;

/// What [`add_signin_provider`] records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSignInProvider {
    /// `github` for GitHub; any other name is an OIDC provider.
    pub name: String,
    /// Required for OIDC, stored exactly as given, and refused for `github`.
    pub issuer: Option<String>,
    pub helper_url: String,
    pub public_key: String,
    pub label: Option<String>,
    pub session_ttl_secs: Option<u64>,
}

/// What [`set_signin_provider`] changes; `None` keeps what is there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignInProviderChange {
    pub helper_url: Option<String>,
    pub public_key: Option<String>,
    pub label: Option<String>,
    pub session_ttl_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInProviderInfo {
    pub name: String,
    /// `github` or `oidc`.
    pub kind: &'static str,
    pub issuer: String,
    pub label: String,
    pub helper_url: String,
    pub session_ttl_secs: u64,
    pub linked_people: u64,
    /// Links that wait for the person's first sign-in.
    pub waiting_links: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInLink {
    pub person: String,
    pub provider: String,
    /// The GitHub account ID, or for OIDC the email address.
    pub account: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInRemoved {
    pub name: String,
    /// IDs of the browser sessions this ended.
    pub sessions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInUnlinked {
    pub person: String,
    pub provider: String,
    /// IDs of the browser sessions this ended.
    pub sessions: Vec<String>,
}

pub(super) fn refused(reason: impl Into<String>) -> OperatorError {
    OperatorError::SignIn(reason.into())
}

pub(super) fn require_current(conn: &Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < SCHEMA_VERSION {
        return Err(OperatorError::SignInNeedsStart);
    }
    Ok(())
}

pub(super) fn open_current(data_dir: &Path, write: bool) -> Result<Connection> {
    let (conn, _) = open(data_dir, write)?;
    require_current(&conn)?;
    Ok(conn)
}

fn label(raw: &str) -> Result<String> {
    let label = raw.trim();
    if !(1..=64).contains(&label.chars().count()) || label.chars().any(char::is_control) {
        return Err(refused(
            "a label is 1 to 64 characters, with no control characters",
        ));
    }
    Ok(label.to_owned())
}

fn session_ttl_ms(secs: u64) -> Result<i64> {
    if !(signin::MIN_SESSION_TTL_SECS..=signin::MAX_SESSION_TTL_SECS).contains(&secs) {
        return Err(refused("a session lifetime is from 5 minutes to 30 days"));
    }
    Ok(secs as i64 * 1000)
}

fn existing(conn: &Connection, name: &str) -> Result<Provider> {
    queries::find_provider(conn, name)?
        .ok_or_else(|| OperatorError::NoSuchSignInProvider(name.to_owned()))
}

fn info(conn: &Connection, provider: Provider) -> Result<SignInProviderInfo> {
    let count = |sql: &str| -> rusqlite::Result<u64> {
        conn.query_row(sql, [&provider.issuer], |row| row.get::<_, i64>(0))
            .map(|n| n.max(0) as u64)
    };
    let linked_people =
        count("SELECT count(*) FROM person_identities WHERE issuer = ?1 AND disabled = 0")?;
    let waiting_links = count("SELECT count(*) FROM signin_prelinks WHERE issuer = ?1")?;
    Ok(SignInProviderInfo {
        kind: provider.kind.as_str(),
        session_ttl_secs: provider.session_ttl_ms.max(0) as u64 / 1000,
        name: provider.name,
        issuer: provider.issuer,
        label: provider.label,
        helper_url: provider.helper_url,
        linked_people,
        waiting_links,
    })
}

/// Refuses to invite an address that someone else's first OIDC sign-in is
/// waiting under: that sign-in could otherwise have been the invited person's.
pub(super) fn refuse_waiting_address(conn: &Connection, email: &str) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'signin_prelinks')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(());
    }
    let waiting: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT coalesce(p.handle, w.person_key), w.issuer, s.name
               FROM signin_prelinks w
               LEFT JOIN principals p ON p.handle_key = w.person_key
               LEFT JOIN signin_providers s ON s.issuer = w.issuer
              WHERE w.account = ?1 AND w.person_key <> ?1",
            [handle_key(email)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((person, issuer, provider)) = waiting else {
        return Ok(());
    };
    let remedy = match provider {
        Some(name) => format!("remove that with `openboard admin signin unlink {person} {name}`"),
        None => format!("remove that with `openboard admin signin unlink {person} {issuer}`"),
    };
    Err(refused(format!(
        "{email} is the account that {person} is waiting to sign in with; {remedy}"
    )))
}

/// Adds a sign-in provider. A running server offers it from its next request.
pub fn add_signin_provider(data_dir: &Path, new: &NewSignInProvider) -> Result<SignInProviderInfo> {
    signin::validate_name(&new.name).map_err(refused)?;
    if new.name == "off" {
        return Err(refused(
            "no provider may be named off, which turns invites off in `people-policy`",
        ));
    }
    let (kind, issuer) = match (new.name == signin::GITHUB, &new.issuer) {
        (true, None) => (ProviderKind::Github, signin::GITHUB_ISSUER.to_owned()),
        (true, Some(_)) => return Err(refused("the github provider takes no issuer")),
        (false, Some(issuer)) => {
            signin::validate_issuer(issuer).map_err(refused)?;
            (ProviderKind::Oidc, issuer.clone())
        }
        (false, None) => return Err(refused("an OIDC provider needs its issuer")),
    };
    let default_label = match kind {
        ProviderKind::Github => "GitHub",
        ProviderKind::Oidc => &new.name,
    };
    let provider = Provider {
        name: new.name.clone(),
        kind,
        issuer,
        label: label(new.label.as_deref().unwrap_or(default_label))?,
        helper_url: signin::validate_helper_url(&new.helper_url).map_err(refused)?,
        public_key: signin::validate_public_key(&new.public_key).map_err(refused)?,
        session_ttl_ms: match new.session_ttl_secs {
            Some(secs) => session_ttl_ms(secs)?,
            None => signin::DEFAULT_SESSION_TTL_MS,
        },
        created_ms: now_ms(),
    };
    require_current(&open(data_dir, false)?.0)?;
    let (mut conn, url, _) = open_network(data_dir)?;
    if identity::meta_get(&conn, identity::META_URL_CONFIGURED)?.as_deref() != Some("1") {
        return Err(refused(
            "Sign-in providers need the board to be started with --public-url",
        ));
    }
    if !signin::is_canonical_origin(&url) {
        return Err(refused(format!(
            "Sign-in providers need a canonical HTTPS board URL without a path or explicit \
             default port, and this board's is {url}"
        )));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if queries::find_provider(&tx, &provider.name)?.is_some() {
        return Err(OperatorError::SignInProviderExists(provider.name));
    }
    if let Some(other) = queries::providers(&tx)?
        .into_iter()
        .find(|other| other.issuer == provider.issuer)
    {
        return Err(refused(format!(
            "the provider {} already uses that issuer",
            other.name
        )));
    }
    queries::save_provider(&tx, &provider)?;
    queries::log_provider(&tx, log_kinds::SIGNIN_PROVIDER_ADDED, &provider.name)?;
    let added = info(&tx, provider)?;
    tx.commit()?;
    Ok(added)
}

/// Changes a provider. A new session lifetime applies to later sign-ins.
pub fn set_signin_provider(
    data_dir: &Path,
    name: &str,
    change: &SignInProviderChange,
) -> Result<SignInProviderInfo> {
    let mut conn = open_current(data_dir, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut provider = existing(&tx, name)?;
    if let Some(helper_url) = &change.helper_url {
        provider.helper_url = signin::validate_helper_url(helper_url).map_err(refused)?;
    }
    if let Some(public_key) = &change.public_key {
        provider.public_key = signin::validate_public_key(public_key).map_err(refused)?;
    }
    if let Some(new) = &change.label {
        provider.label = label(new)?;
    }
    if let Some(secs) = change.session_ttl_secs {
        provider.session_ttl_ms = session_ttl_ms(secs)?;
    }
    queries::save_provider(&tx, &provider)?;
    queries::log_provider(&tx, log_kinds::SIGNIN_PROVIDER_CHANGED, name)?;
    let changed = info(&tx, provider)?;
    tx.commit()?;
    Ok(changed)
}

/// Every provider, by name.
pub fn list_signin_providers(data_dir: &Path) -> Result<Vec<SignInProviderInfo>> {
    let conn = open_current(data_dir, false)?;
    queries::providers(&conn)?
        .into_iter()
        .map(|provider| info(&conn, provider))
        .collect()
}

/// Names the account that becomes `person` at its first sign-in, for when
/// the provider knows them by another address than the invited one.
pub fn link_signin(
    data_dir: &Path,
    person: &str,
    provider: &str,
    account: &str,
) -> Result<SignInLink> {
    let person_key = handle_key(person);
    let mut conn = open_current(data_dir, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let provider = existing(&tx, provider)?;
    let account = match provider.kind {
        ProviderKind::Github if signin::github_id(account) => account.to_owned(),
        ProviderKind::Github => return Err(refused("a GitHub account is its numeric ID")),
        ProviderKind::Oidc => handle_key(
            &validate_email(account)
                .map_err(|reason| refused(format!("invalid account email: {reason}")))?,
        ),
    };
    let found: Option<(String, String)> = tx
        .query_row(
            "SELECT id, handle FROM principals WHERE handle_key = ?1 AND kind = 'person'",
            [&person_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((person_id, handle)) = found else {
        return Err(refused(format!(
            "no person is invited as {person}: invite them first with `openboard invite`"
        )));
    };
    // Their own sign-in would otherwise become this person.
    let anothers: bool = provider.kind == ProviderKind::Oidc
        && tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM principals
                             WHERE handle_key = ?1 AND kind = 'person' AND id <> ?2)",
            [&account, &person_id],
            |row| row.get(0),
        )?;
    if anothers {
        return Err(refused(
            "that address is the invited address of another person on this board",
        ));
    }
    let linked: Option<bool> = tx
        .query_row(
            "SELECT disabled FROM person_identities WHERE issuer = ?1 AND person_id = ?2",
            [&provider.issuer, &person_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(disabled) = linked {
        let revoked = if disabled {
            ", and that link was revoked"
        } else {
            ""
        };
        return Err(refused(format!(
            "{handle} already has an account linked at {name}{revoked}; remove it with \
             `openboard admin signin unlink {handle} {name}`",
            name = provider.name
        )));
    }
    let taken: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM signin_prelinks
                         WHERE issuer = ?1 AND account = ?2 AND person_key <> ?3)
             OR EXISTS (SELECT 1 FROM person_identities
                         WHERE issuer = ?1 AND subject = ?2 AND ?4)",
        params![
            provider.issuer,
            account,
            person_key,
            provider.kind == ProviderKind::Github
        ],
        |row| row.get(0),
    )?;
    if taken {
        return Err(refused(format!(
            "that account is already linked to, or waiting for, someone else at {}",
            provider.name
        )));
    }
    queries::save_prelink(&tx, &provider.issuer, &account, &person_key, now_ms())?;
    if provider.kind == ProviderKind::Oidc {
        person_invites::end_address(
            &tx,
            &account,
            person_invites::Reason::AddressTaken,
            crate::store::grants::OPERATOR,
            now_ms(),
        )?;
    }
    identity::log(
        &tx,
        &LogEntry {
            kind: log_kinds::SIGNIN_LINKED,
            principal: Some(&handle),
            detail: Some(&format!("{}, waiting for the first sign-in", provider.name)),
            ..LogEntry::default()
        },
    )?;
    tx.commit()?;
    Ok(SignInLink {
        person: handle,
        provider: provider.name,
        account,
    })
}

/// Ends every live browser session and CLI login that came through `issuer`,
/// for one person or for all, and withdraws unused CLI setup codes. Returns
/// the IDs of the browser sessions.
fn end_signins(
    conn: &Connection,
    issuer: &str,
    person_id: Option<&str>,
    detail: &str,
    now: i64,
) -> Result<Vec<String>> {
    let live = |sessions_only: bool| -> rusqlite::Result<Vec<String>> {
        conn.prepare(
            "SELECT id FROM credentials
             WHERE signin_issuer = ?1 AND revoked_ms IS NULL AND expires_ms > ?2
               AND (?3 IS NULL OR principal_id = ?3) AND (NOT ?4 OR session_id IS NULL)
             ORDER BY created_ms, id",
        )?
        .query_map(params![issuer, now, person_id, sessions_only], |row| {
            row.get(0)
        })?
        .collect()
    };
    let revoke = |id: &str| -> rusqlite::Result<()> {
        if let Some((credential, true)) = identity::revoke_credential(conn, id, now)? {
            identity::log(
                conn,
                &LogEntry {
                    kind: log_kinds::CREDENTIAL_REVOKED,
                    principal: Some(&credential.handle),
                    credential_id: Some(&credential.id),
                    detail: Some(detail),
                    ..LogEntry::default()
                },
            )?;
        }
        Ok(())
    };
    let sessions = live(true)?;
    for id in &sessions {
        revoke(id)?;
    }
    // A CLI login can have moved to a session that did not come from here.
    for id in live(false)? {
        revoke(&id)?;
    }
    conn.execute(
        "UPDATE invites SET revoked_ms = ?1
         WHERE signin_issuer = ?2 AND used_ms IS NULL AND revoked_ms IS NULL
           AND (?3 IS NULL OR principal_id = ?3)",
        params![now, issuer, person_id],
    )?;
    Ok(sessions)
}

/// Removes a provider, and ends the browser sessions and CLI logins that came
/// through it. Agents go on. Linked accounts stay recorded, so a revoked
/// person stays revoked if it is added again, and waiting links apply again.
pub fn remove_signin_provider(data_dir: &Path, name: &str) -> Result<SignInRemoved> {
    let mut conn = open_current(data_dir, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let provider = existing(&tx, name)?;
    let sessions = end_signins(
        &tx,
        &provider.issuer,
        None,
        "by operator, with its sign-in provider",
        now_ms(),
    )?;
    person_invites::provider_removed(&tx, &provider.issuer, now_ms())?;
    tx.execute("DELETE FROM signin_providers WHERE name = ?1", [name])?;
    queries::log_provider(&tx, log_kinds::SIGNIN_PROVIDER_REMOVED, name)?;
    tx.commit()?;
    Ok(SignInRemoved {
        name: name.to_owned(),
        sessions,
    })
}

/// Forgets the account a person has, or is waiting to have, at a provider,
/// and ends what they signed in to with it. A later sign-in is a first one.
pub fn unlink_signin(data_dir: &Path, person: &str, provider: &str) -> Result<SignInUnlinked> {
    let person_key = handle_key(person);
    let mut conn = open_current(data_dir, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A removed provider is known only by the issuer its links still name.
    let (issuer, provider) = match queries::find_provider(&tx, provider)? {
        Some(found) => (found.issuer, found.name),
        None => match queries::providers(&tx)?
            .into_iter()
            .find(|other| other.issuer == provider)
        {
            Some(found) => (found.issuer, found.name),
            None => {
                let known: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM person_identities WHERE issuer = ?1)
                         OR EXISTS (SELECT 1 FROM signin_prelinks WHERE issuer = ?1)",
                    [provider],
                    |row| row.get(0),
                )?;
                if !known {
                    return Err(OperatorError::NoSuchSignInProvider(provider.to_owned()));
                }
                (provider.to_owned(), provider.to_owned())
            }
        },
    };
    let found: Option<(String, String)> = tx
        .query_row(
            "SELECT id, handle FROM principals WHERE handle_key = ?1 AND kind = 'person'",
            [&person_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    // A waiting link can name an address that was never invited.
    let (person_id, handle) = match found {
        Some((id, handle)) => (Some(id), handle),
        None => {
            let email = validate_email(person)
                .map_err(|reason| refused(format!("invalid person email: {reason}")))?;
            (None, email)
        }
    };
    let linked = match &person_id {
        Some(person_id) => tx.execute(
            "DELETE FROM person_identities WHERE issuer = ?1 AND person_id = ?2",
            [&issuer, person_id],
        )?,
        None => 0,
    };
    let waiting = tx.execute(
        "DELETE FROM signin_prelinks WHERE issuer = ?1 AND person_key = ?2",
        [&issuer, &person_key],
    )?;
    if linked + waiting == 0 {
        return Err(refused(format!(
            "{handle} has no account linked or waiting at {provider}"
        )));
    }
    let sessions = match &person_id {
        Some(person_id) => end_signins(
            &tx,
            &issuer,
            Some(person_id),
            "by operator, with its sign-in link",
            now_ms(),
        )?,
        None => Vec::new(),
    };
    identity::log(
        &tx,
        &LogEntry {
            kind: log_kinds::SIGNIN_UNLINKED,
            principal: Some(&handle),
            detail: Some(&provider),
            ..LogEntry::default()
        },
    )?;
    tx.commit()?;
    Ok(SignInUnlinked {
        person: handle,
        provider,
        sessions,
    })
}
