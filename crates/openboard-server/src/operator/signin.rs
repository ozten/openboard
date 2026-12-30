use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::{open, open_network, OperatorError, Result};
use crate::identity::{self, log_kinds, LogEntry};
use crate::names::{handle_key, validate_email};
use crate::signin::{self, Provider, ProviderKind};
use crate::store::{signin as queries, SCHEMA_VERSION};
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

fn refused(reason: impl Into<String>) -> OperatorError {
    OperatorError::SignIn(reason.into())
}

fn require_current(conn: &Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < SCHEMA_VERSION {
        return Err(OperatorError::SignInNeedsStart);
    }
    Ok(())
}

fn open_current(data_dir: &Path, write: bool) -> Result<Connection> {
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

/// Adds a sign-in provider. A running server offers it from its next request.
pub fn add_signin_provider(data_dir: &Path, new: &NewSignInProvider) -> Result<SignInProviderInfo> {
    signin::validate_name(&new.name).map_err(refused)?;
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
            "{handle} already has an account linked at {}{revoked}",
            provider.name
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

/// Removes a provider and its waiting links, and ends the browser sessions
/// signed in through it, with the CLI logins made from them. Linked accounts
/// stay recorded, so a revoked person stays revoked if it is added again.
pub fn remove_signin_provider(data_dir: &Path, name: &str) -> Result<SignInRemoved> {
    let mut conn = open_current(data_dir, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let provider = existing(&tx, name)?;
    let now = now_ms();
    let sessions: Vec<String> = tx
        .prepare(
            "SELECT id FROM credentials
             WHERE signin_issuer = ?1 AND revoked_ms IS NULL AND expires_ms > ?2
             ORDER BY created_ms, id",
        )?
        .query_map(params![provider.issuer, now], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in &sessions {
        if let Some((credential, true)) = identity::revoke_credential(&tx, id, now)? {
            identity::log(
                &tx,
                &LogEntry {
                    kind: log_kinds::CREDENTIAL_REVOKED,
                    principal: Some(&credential.handle),
                    credential_id: Some(&credential.id),
                    detail: Some("by operator, with its sign-in provider"),
                    ..LogEntry::default()
                },
            )?;
        }
    }
    tx.execute(
        "DELETE FROM signin_prelinks WHERE issuer = ?1",
        [&provider.issuer],
    )?;
    tx.execute("DELETE FROM signin_providers WHERE name = ?1", [name])?;
    queries::log_provider(&tx, log_kinds::SIGNIN_PROVIDER_REMOVED, name)?;
    tx.commit()?;
    Ok(SignInRemoved {
        name: name.to_owned(),
        sessions,
    })
}
