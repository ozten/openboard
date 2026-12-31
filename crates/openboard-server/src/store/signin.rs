use std::net::IpAddr;

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};

use super::{person_invites, replace_session, Result, Store, StoreError};
use crate::identity::{self, log_kinds, Credential, InviteKind, LogEntry};
use crate::signin::{
    Import, Provider, ProviderKind, VerifiedSignIn, CHALLENGE_LIFETIME, DEFAULT_SESSION_TTL_MS,
    GITHUB, GITHUB_ISSUER,
};
use crate::time::now_ms;

pub(super) const MIGRATE_V12_TO_V13: &str = "
CREATE TABLE signin_providers (
    name           TEXT NOT NULL PRIMARY KEY,
    kind           TEXT NOT NULL CHECK (kind IN ('github', 'oidc')),
    issuer         TEXT NOT NULL UNIQUE,
    label          TEXT NOT NULL,
    helper_url     TEXT NOT NULL,
    public_key     TEXT NOT NULL,
    session_ttl_ms INTEGER NOT NULL,
    created_ms     INTEGER NOT NULL
);
CREATE TABLE signin_prelinks (
    issuer     TEXT NOT NULL,
    account    TEXT NOT NULL,
    person_key TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    PRIMARY KEY (issuer, account),
    UNIQUE (issuer, person_key)
);
ALTER TABLE credentials ADD COLUMN signin_issuer TEXT;
ALTER TABLE invites ADD COLUMN signin_issuer TEXT;
";

const COLUMNS: &str =
    "name, kind, issuer, label, helper_url, public_key, session_ttl_ms, created_ms";

fn provider_from_row(row: &Row<'_>) -> rusqlite::Result<Provider> {
    let kind: String = row.get(1)?;
    Ok(Provider {
        name: row.get(0)?,
        kind: if kind == "github" {
            ProviderKind::Github
        } else {
            ProviderKind::Oidc
        },
        issuer: row.get(2)?,
        label: row.get(3)?,
        helper_url: row.get(4)?,
        public_key: row.get(5)?,
        session_ttl_ms: row.get(6)?,
        created_ms: row.get(7)?,
    })
}

pub(crate) fn find_provider(conn: &Connection, name: &str) -> rusqlite::Result<Option<Provider>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM signin_providers WHERE name = ?1"),
        [name],
        provider_from_row,
    )
    .optional()
}

pub(crate) fn providers(conn: &Connection) -> rusqlite::Result<Vec<Provider>> {
    conn.prepare(&format!(
        "SELECT {COLUMNS} FROM signin_providers ORDER BY name"
    ))?
    .query_map([], provider_from_row)?
    .collect()
}

pub(crate) fn save_provider(conn: &Connection, provider: &Provider) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO signin_providers
             (name, kind, issuer, label, helper_url, public_key, session_ttl_ms, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (name) DO UPDATE SET label = excluded.label,
             helper_url = excluded.helper_url, public_key = excluded.public_key,
             session_ttl_ms = excluded.session_ttl_ms",
        params![
            provider.name,
            provider.kind.as_str(),
            provider.issuer,
            provider.label,
            provider.helper_url,
            provider.public_key,
            provider.session_ttl_ms,
            provider.created_ms
        ],
    )?;
    Ok(())
}

/// Replaces whatever link the person was waiting for at this issuer.
pub(crate) fn save_prelink(
    conn: &Connection,
    issuer: &str,
    account: &str,
    person_key: &str,
    now_ms: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM signin_prelinks WHERE issuer = ?1 AND person_key = ?2",
        [issuer, person_key],
    )?;
    conn.execute(
        "INSERT INTO signin_prelinks (issuer, account, person_key, created_ms)
         VALUES (?1, ?2, ?3, ?4)",
        params![issuer, account, person_key, now_ms],
    )?;
    if account.contains('@') {
        conn.execute(
            "INSERT OR IGNORE INTO signin_linked_addresses (address) VALUES (?1)",
            [account],
        )?;
    }
    Ok(())
}

pub(crate) fn log_provider(conn: &Connection, kind: &str, name: &str) -> rusqlite::Result<()> {
    identity::log(
        conn,
        &LogEntry {
            kind,
            detail: Some(name),
            ..LogEntry::default()
        },
    )
}

impl Store {
    pub(crate) fn signin_providers(&self) -> Result<Vec<Provider>> {
        Ok(providers(&self.conn())?)
    }

    pub(crate) fn signin_provider(&self, name: &str) -> Result<Option<Provider>> {
        Ok(find_provider(&self.conn(), name)?)
    }

    pub(crate) fn import_github(&self, import: &Import) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        let existing = find_provider(&tx, GITHUB)?;
        let kind = if existing.is_some() {
            log_kinds::SIGNIN_PROVIDER_CHANGED
        } else {
            log_kinds::SIGNIN_PROVIDER_ADDED
        };
        let kept = existing.as_ref();
        save_provider(
            &tx,
            &Provider {
                name: GITHUB.to_owned(),
                kind: ProviderKind::Github,
                issuer: GITHUB_ISSUER.to_owned(),
                label: kept.map_or_else(|| "GitHub".to_owned(), |p| p.label.clone()),
                helper_url: import.helper_url.clone(),
                public_key: import.public_key.clone(),
                session_ttl_ms: kept.map_or(DEFAULT_SESSION_TTL_MS, |p| p.session_ttl_ms),
                created_ms: kept.map_or(now, |p| p.created_ms),
            },
        )?;
        tx.execute(
            "DELETE FROM signin_prelinks WHERE issuer = ?1",
            [GITHUB_ISSUER],
        )?;
        for (account, person_key) in &import.prelinks {
            let linked: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM person_identities i
                                  JOIN principals p ON p.id = i.person_id
                                 WHERE i.issuer = ?1 AND p.handle_key = ?2)",
                [GITHUB_ISSUER, person_key],
                |row| row.get(0),
            )?;
            if !linked {
                save_prelink(&tx, GITHUB_ISSUER, account, person_key, now)?;
                person_invites::end_address(
                    &tx,
                    person_key,
                    person_invites::Reason::AddressTaken,
                    super::grants::OPERATOR,
                    now,
                )?;
            }
        }
        log_provider(&tx, kind, GITHUB)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn provider_login(
        &self,
        sign_in: &VerifiedSignIn,
        client: Option<IpAddr>,
        replaces: Option<&str>,
    ) -> Result<Option<(String, Credential)>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_ms();
        if sign_in.expires_ms <= now {
            return Ok(None);
        }
        // Read again under the write lock, so a removal or key change that landed first wins.
        let Some(provider) = find_provider(&tx, &sign_in.provider)?.filter(|provider| {
            provider.issuer == sign_in.issuer && provider.public_key == sign_in.public_key
        }) else {
            return Ok(None);
        };
        let issuer = provider.issuer.as_str();
        tx.execute("DELETE FROM signin_nonces WHERE expires_ms <= ?1", [now])?;
        if tx.execute(
            "INSERT INTO signin_nonces (nonce, expires_ms) VALUES (?1, ?2)
             ON CONFLICT (nonce) DO NOTHING",
            params![sign_in.nonce, now + CHALLENGE_LIFETIME * 1000],
        )? == 0
        {
            return Ok(None);
        }
        let linked: Option<(String, bool)> = tx
            .query_row(
                "SELECT person_id, disabled FROM person_identities
                 WHERE issuer = ?1 AND subject = ?2",
                [issuer, &sign_in.subject],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let person_id = match linked {
            Some((id, false)) => id,
            Some((_, true)) => return Ok(None),
            None => {
                let account = match provider.kind {
                    ProviderKind::Github => Some(sign_in.subject.as_str()),
                    ProviderKind::Oidc => sign_in.email_handle.as_deref(),
                };
                let prelinked: Option<String> = tx
                    .query_row(
                        "SELECT person_key FROM signin_prelinks
                         WHERE issuer = ?1 AND account = ?2",
                        params![issuer, account],
                        |row| row.get(0),
                    )
                    .optional()?;
                let handle = match &prelinked {
                    Some(handle) => handle,
                    None => {
                        let Some(email) = &sign_in.email_handle else {
                            return Ok(None);
                        };
                        let reserved: bool = tx.query_row(
                            "SELECT EXISTS (SELECT 1 FROM signin_prelinks
                                             WHERE issuer = ?1 AND person_key = ?2)",
                            [issuer, email],
                            |row| row.get(0),
                        )?;
                        if reserved {
                            return Ok(None);
                        }
                        email
                    }
                };
                // A principal can outlive revocation or expiry of all its
                // credentials and invites, including on older schemas.
                // An address alone links only someone with no account anywhere.
                let person: Option<(String, String)> = tx
                    .query_row(
                        "SELECT id, handle FROM principals
                         WHERE handle_key = ?1 AND kind = 'person'
                           AND NOT EXISTS (
                               SELECT 1 FROM person_identities
                                WHERE person_id = principals.id AND (issuer = ?3 OR ?4)
                           )
                           AND (
                               EXISTS (SELECT 1 FROM invites WHERE principal_id = principals.id
                                       AND used_ms IS NULL AND revoked_ms IS NULL AND expires_ms > ?2)
                               OR EXISTS (SELECT 1 FROM credentials WHERE principal_id = principals.id
                                          AND parent_id IS NULL AND revoked_ms IS NULL AND expires_ms > ?2)
                           )",
                        params![handle, now, issuer, prelinked.is_none()],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let (id, person) = match person {
                    Some(found) => found,
                    None => {
                        if prelinked.is_some() || identity::find_principal(&tx, handle)?.is_some() {
                            return Ok(None);
                        }
                        let Some(accepted) = person_invites::accept(&tx, &provider, handle, now)?
                        else {
                            // Keeps what was ended, and leaves the challenge unspent
                            // as for any refusal.
                            tx.execute(
                                "DELETE FROM signin_nonces WHERE nonce = ?1",
                                [&sign_in.nonce],
                            )?;
                            tx.commit()?;
                            return Ok(None);
                        };
                        (accepted, handle.clone())
                    }
                };
                tx.execute(
                    "INSERT INTO person_identities (issuer, subject, person_id) VALUES (?1, ?2, ?3)",
                    params![issuer, sign_in.subject, id],
                )?;
                if prelinked.is_some() {
                    tx.execute(
                        "DELETE FROM signin_prelinks WHERE issuer = ?1 AND account = ?2",
                        params![issuer, account],
                    )?;
                }
                identity::log(
                    &tx,
                    &LogEntry {
                        kind: log_kinds::SIGNIN_LINKED,
                        principal: Some(&person),
                        client,
                        detail: Some(&provider.name),
                        ..LogEntry::default()
                    },
                )?;
                id
            }
        };
        let (secret, credential) = identity::issue_credential(
            &tx,
            InviteKind::Person,
            &person_id,
            now,
            provider.session_ttl_ms,
        )
        .map_err(StoreError::Other)?;
        tx.execute(
            "UPDATE credentials SET signin_issuer = ?1 WHERE id = ?2",
            params![issuer, credential.id],
        )?;
        identity::log(
            &tx,
            &LogEntry {
                kind: log_kinds::WEB_LOGIN_SUCCEEDED,
                principal: Some(&credential.handle),
                credential_id: Some(&credential.id),
                client,
                detail: Some(&provider.name),
            },
        )?;
        replace_session(&tx, &credential, replaces, client, now)?;
        tx.commit()?;
        Ok(Some((secret, credential)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::handle_key;

    fn provider(public_key: &str) -> Provider {
        Provider {
            name: "corp".to_owned(),
            kind: ProviderKind::Oidc,
            issuer: "https://id.example".to_owned(),
            label: "Corp".to_owned(),
            helper_url: "https://signin.example".to_owned(),
            public_key: public_key.to_owned(),
            session_ttl_ms: 3_600_000,
            created_ms: now_ms(),
        }
    }

    #[test]
    fn a_key_change_or_removal_that_lands_first_refuses_the_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let person = "ada@example.com";
        {
            let conn = store.conn();
            conn.execute(
                "INSERT INTO principals (id, kind, handle, handle_key, created_ms)
                 VALUES ('prn_ada', 'person', ?1, ?2, ?3)",
                params![person, handle_key(person), now_ms()],
            )
            .unwrap();
            identity::issue_credential(&conn, InviteKind::Person, "prn_ada", now_ms(), 3_600_000)
                .unwrap();
            save_provider(&conn, &provider("first")).unwrap();
        }
        let verified = VerifiedSignIn {
            provider: "corp".to_owned(),
            issuer: "https://id.example".to_owned(),
            public_key: "first".to_owned(),
            subject: "s".to_owned(),
            email_handle: Some(handle_key(person)),
            nonce: "n".to_owned(),
            expires_ms: now_ms() + 60_000,
        };
        save_provider(&store.conn(), &provider("second")).unwrap();
        assert!(store
            .provider_login(&verified, None, None)
            .unwrap()
            .is_none());
        store
            .conn()
            .execute("DELETE FROM signin_providers", [])
            .unwrap();
        assert!(store
            .provider_login(&verified, None, None)
            .unwrap()
            .is_none());
        save_provider(&store.conn(), &provider("first")).unwrap();
        assert!(store
            .provider_login(&verified, None, None)
            .unwrap()
            .is_some());
    }
}
