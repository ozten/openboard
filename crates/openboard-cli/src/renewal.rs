//! Renewing the token in `BOARD_TOKEN`.
//!
//! A renewable token gets a new secret at each renewal. Until the new one is
//! first used, the one before can still renew, and do nothing else: that is
//! how a renewal whose answer never arrived, or was never saved, is made
//! again. Once the new one has been used, the one before is never accepted
//! again, and used a minute or more after that first use it revokes the
//! credential. So the new secret is used only after it is on disk, and then
//! at once, which leaves a copy of the old one worth nothing. An environment
//! variable cannot be changed for the processes
//! that already have it, so the current secret is kept in
//! `<config dir>/renewed/<start of the SHA-256 of BOARD_TOKEN>.json`, read
//! before every request by every command that has the same `BOARD_TOKEN`.
//! Once that file exists, `BOARD_TOKEN` is never sent again: a file that is
//! there and cannot be used fails the command.
//!
//! One process renews at a time, under a lock file beside it. A board that
//! does not say a token is due (see [`openboard_api::RENEW_HEADER`]) makes
//! nothing here write anything, so a fixed token makes no file.
//!
//! Until the board has accepted the new secret, the file also keeps the one it
//! replaced, as `previous`: another renewal with that one may have overtaken
//! the saved secret, and it is then the only way back. It is sent to the
//! renew route and nowhere else.
//!
//! Stored logins are never renewed.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use openboard_api::auth::token_audience;
use openboard_api::ErrorBody;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{RwLock, RwLockReadGuard};

use crate::error::{codes, Failure};
use crate::logins::{self, Secret};

const DIR_NAME: &str = "renewed";
const VERSION: u32 = 1;
/// More than a kept secret ever takes, so that reserving it proves there is
/// room.
const RESERVED_BYTES: usize = 4096;
/// How long a command waits for another one that is renewing. Longer than
/// [`crate::client::RENEW_TIMEOUT`] and [`crate::client::CONFIRM_TIMEOUT`]
/// together, so that it outlasts both requests.
pub const WAIT_FOR_RENEWAL: Duration = Duration::from_secs(30);
const LOCK_POLL: Duration = Duration::from_millis(20);

/// Held while a renewal is under way. One dropped half way, after the board
/// replaced the secret and before the new one is written, would have to be
/// made again, so it runs in a task of its own and the process does not exit
/// until [`settle`] says it is done.
static IN_FLIGHT: RwLock<()> = RwLock::const_new(());

/// Held by the task that renews.
pub async fn in_flight() -> RwLockReadGuard<'static, ()> {
    IN_FLIGHT.read().await
}

/// Waits for any renewal under way. Called before the process exits.
pub async fn settle() {
    drop(IN_FLIGHT.write().await);
}

#[derive(Serialize, Deserialize)]
struct Kept {
    version: u32,
    token: Secret,
    expires_at: String,
    #[serde(default)]
    renewable_until: Option<String>,
    /// The secret `token` was renewed from, until the board has accepted
    /// `token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<Secret>,
}

/// Which secret a renewal presents to the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Present {
    /// The one in use, which the board says is due.
    Current,
    /// The one before it, when the board refuses the one in use without
    /// saying it is due.
    Previous,
}

/// What `POST /v1/tokens/renew` answers, as far as this needs it.
#[derive(Deserialize)]
struct Minted {
    token: Secret,
    credential: MintedCredential,
}

#[derive(Deserialize)]
struct MintedCredential {
    expires_at: String,
    #[serde(default)]
    renewable_until: Option<String>,
}

/// `Authorization: Bearer <token>`.
pub fn bearer(token: &Secret) -> reqwest::header::HeaderValue {
    let mut value = reqwest::header::HeaderValue::try_from(format!("Bearer {}", token.expose()))
        // A token with characters no header can carry is no token; the board
        // will answer `unauthenticated`.
        .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("Bearer invalid"));
    value.set_sensitive(true);
    value
}

/// The current secret of one `BOARD_TOKEN`.
#[derive(Clone)]
pub struct Keeper {
    /// `BOARD_TOKEN` itself.
    original: Secret,
    /// The kept secret.
    path: PathBuf,
    lock_path: PathBuf,
}

/// Opens the lock file and takes it, shared or not, trying for `wait`.
/// `None` when someone else still holds it then.
async fn lock(
    mut options: OpenOptions,
    path: &std::path::Path,
    shared: bool,
    wait: Duration,
) -> std::io::Result<Option<File>> {
    logins::private(&mut options);
    let file = options.open(path)?;
    let deadline = Instant::now() + wait;
    loop {
        let taken = if shared {
            file.try_lock_shared()
        } else {
            file.try_lock()
        };
        match taken {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                tokio::time::sleep(LOCK_POLL).await;
            }
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

impl Keeper {
    /// `None` when there is no configuration directory to keep a secret in,
    /// so none can have been kept.
    pub fn new(original: Secret) -> Option<Self> {
        let dir = logins::config_dir().ok()?.join(DIR_NAME);
        Some(Self::at(dir, original))
    }

    fn at(dir: PathBuf, original: Secret) -> Self {
        let name: String = Sha256::digest(original.expose().as_bytes())
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            original,
            path: dir.join(format!("{name}.json")),
            lock_path: dir.join(format!("{name}.lock")),
        }
    }

    /// The secret to send now: the kept one, else `BOARD_TOKEN`. Read every
    /// time, because another process may have renewed since.
    pub fn current(&self) -> Result<Secret, Failure> {
        Ok(match self.kept()? {
            Some(kept) => kept.token,
            None => self.original.clone(),
        })
    }

    /// The secret before the one in use, while the board has yet to accept
    /// that one.
    pub fn previous(&self) -> Option<Secret> {
        self.kept().ok()??.previous
    }

    /// What is kept, if anything is.
    fn kept(&self) -> Result<Option<Kept>, Failure> {
        // No file can be where part of the path is not a directory. A file
        // that is there and cannot be read is another matter, and fails.
        match std::fs::metadata(&self.path) {
            Err(error)
                if matches!(
                    error.kind(),
                    // A directory this user may not even search is not one
                    // this user kept anything in: a fixed token works with
                    // another user's HOME.
                    ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::PermissionDenied
                ) =>
            {
                return Ok(None)
            }
            _ => {}
        }
        let then = "ask the token's owner to revoke it and connect this machine again";
        let Some(text) = logins::read_private(&self.path, "renewed token file", then)? else {
            return Ok(None);
        };
        match serde_json::from_str::<Kept>(&text) {
            Ok(kept) if kept.version == VERSION => Ok(Some(kept)),
            // Nothing of the file is quoted: it holds a token.
            _ => Err(Failure::new(
                codes::LOGIN_FILE,
                format!(
                    "the renewed token file {} is not what this version writes, and BOARD_TOKEN \
                     was replaced by the one in it",
                    self.path.display()
                ),
            )
            .next(
                "use the newer openboard that wrote it, or ask the token's owner to connect this \
                 machine again",
            )),
        }
    }

    /// The board accepted `sent`: if that is the kept secret, the one before
    /// it is of no more use. Does nothing while another process holds the
    /// lock, and a failure leaves it for the next request.
    pub async fn accepted(&self, sent: &Secret) {
        let pending = |kept: &Kept| kept.token == *sent && kept.previous.is_some();
        if !matches!(self.kept(), Ok(Some(kept)) if pending(&kept)) {
            return;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        let Ok(Some(_lock)) = lock(options, &self.lock_path, false, Duration::ZERO).await else {
            return;
        };
        if let Ok(Some(kept)) = self.kept() {
            if pending(&kept) {
                self.forget_previous(kept);
            }
        }
    }

    /// Writes `kept` again without `previous`. The caller holds the lock.
    fn forget_previous(&self, mut kept: Kept) {
        kept.previous = None;
        if let (Ok(body), Ok(replacement)) = (
            serde_json::to_vec(&kept),
            logins::Replacement::begin(&self.path),
        ) {
            let _ = replacement.commit(body);
        }
    }

    fn remove_leftovers(&self) {
        let (Some(dir), Some(name)) = (self.path.parent(), self.path.file_name()) else {
            return;
        };
        let start = format!(".{}.", name.to_string_lossy());
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let file = entry.file_name();
            let file = file.to_string_lossy();
            if file.starts_with(&start) && file.ends_with(".tmp") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Waits for a renewal that another process is making, if one is.
    pub async fn wait_for_renewal(&self) {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        // Without the file nothing has ever renewed, and none is made.
        let _ = lock(options, &self.lock_path, true, WAIT_FOR_RENEWAL).await;
    }

    /// Sends `request`, a `POST` to renew with no token on it yet, keeps the
    /// answer, and then sends `confirm`, any cheap request, with the new
    /// secret. `sent` is the secret in use, and `present` says whether the
    /// renewal is asked with it or with the one before. Returns the secret to use from
    /// now on: the new one, or one another process got first. `None` when
    /// another process still holds the lock after `wait`. The error says why
    /// the token was not renewed, and holds no secret.
    pub async fn renew(
        &self,
        http: &reqwest::Client,
        mut request: reqwest::Request,
        mut confirm: reqwest::Request,
        sent: &Secret,
        present: Present,
        wait: Duration,
    ) -> Result<Option<Secret>, String> {
        let why = |failure: Failure| failure.message;
        let dir = self.path.parent().unwrap_or(&self.path);
        // A relative directory is another directory to a process started
        // elsewhere, which would go on sending the replaced secret.
        if !dir.is_absolute() {
            return Err(format!(
                "the configuration directory {} is a relative path",
                dir.display()
            ));
        }
        logins::create_private_dir(dir).map_err(why)?;
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        // Without lock support two processes would renew at once.
        let Some(_lock) = lock(options, &self.lock_path, false, wait)
            .await
            .map_err(|error| format!("cannot lock {}: {error}", self.lock_path.display()))?
        else {
            return Ok(None);
        };
        let current = self.current().map_err(why)?;
        if current != *sent {
            return Ok(Some(current));
        }
        let presented = match present {
            Present::Current => current,
            // Read again under the lock: the board may have accepted the
            // current one since.
            Present::Previous => match self.previous() {
                Some(previous) => previous,
                None => return Ok(None),
            },
        };
        // What a command that was killed while renewing left behind. Under
        // the lock nobody else is writing one.
        self.remove_leftovers();
        // Before the board replaces the secret, be sure the new one can be
        // written.
        let mut replacement = logins::Replacement::begin(&self.path).map_err(why)?;
        replacement.reserve(RESERVED_BYTES).map_err(why)?;
        request
            .headers_mut()
            .insert(reqwest::header::AUTHORIZATION, bearer(&presented));
        let unanswered = |_| "the board did not answer the renewal".to_owned();
        let response = http.execute(request).await.map_err(unanswered)?;
        let status = response.status();
        let body = response.bytes().await.map_err(unanswered)?;
        if !status.is_success() {
            return Err(match serde_json::from_slice::<ErrorBody>(&body) {
                Ok(body) => format!("the board refused: {}", body.error.message),
                Err(_) => format!("the board answered HTTP {status}"),
            });
        }
        // The body holds the token, so a parse error is never quoted.
        let minted: Minted = serde_json::from_slice(&body)
            .map_err(|_| "the board's answer to the renewal cannot be read".to_owned())?;
        // A token for some other board, or for none, is not this one's next.
        let named = token_audience(minted.token.expose());
        if named.is_none() || named != token_audience(presented.expose()) {
            return Err(
                "the board answered with a token that does not name the board this one \
                 names, so it was not kept"
                    .to_owned(),
            );
        }
        let kept = Kept {
            version: VERSION,
            token: minted.token.clone(),
            expires_at: minted.credential.expires_at,
            renewable_until: minted.credential.renewable_until,
            previous: Some(presented),
        };
        let body =
            serde_json::to_vec(&kept).map_err(|_| "the new token cannot be encoded".to_owned())?;
        replacement.commit(body).map_err(|failure| {
            format!(
                "the new token could not be saved, so it is renewed again next time: {}",
                failure.message
            )
        })?;
        // Saved for good, so it may be used: from then on the old one renews
        // nothing. After a failure the next request that succeeds with the
        // new one does what is left.
        confirm
            .headers_mut()
            .insert(reqwest::header::AUTHORIZATION, bearer(&minted.token));
        if http
            .execute(confirm)
            .await
            .is_ok_and(|answer| answer.status().is_success())
        {
            self.forget_previous(kept);
        }
        Ok(Some(minted.token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_secret_replaces_the_token_and_a_bad_file_never_falls_back_to_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let keeper = Keeper::at(dir.path().join(DIR_NAME), Secret::new("obt_first".into()));
        assert_eq!(keeper.current().unwrap().expose(), "obt_first");
        logins::create_private_dir(keeper.path.parent().unwrap()).unwrap();
        let write = |text: &str| {
            logins::Replacement::begin(&keeper.path)
                .unwrap()
                .commit(text.as_bytes().to_vec())
                .unwrap();
        };
        write(r#"{"version":1,"token":"obt_second","expires_at":"2027-01-01T00:00:00.000Z"}"#);
        assert_eq!(keeper.current().unwrap().expose(), "obt_second");
        for bad in [
            "",
            "obt_leaked",
            r#"{"version":2,"token":"obt_leaked","expires_at":""}"#,
        ] {
            write(bad);
            let failure = keeper.current().unwrap_err();
            assert_eq!(failure.code, codes::LOGIN_FILE, "{bad}");
            assert!(!format!("{failure:?}").contains("leaked"), "{failure:?}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&keeper.path, std::fs::Permissions::from_mode(0o640)).unwrap();
            let failure = keeper.current().unwrap_err();
            assert_eq!(failure.code, codes::INSECURE_LOGIN_FILE);
        }
    }

    #[test]
    fn the_file_is_named_after_the_tokens_digest() {
        // The TypeScript SDK's tests expect the same name.
        let keeper = Keeper::at(PathBuf::from("d"), Secret::new("obt_example".into()));
        assert_eq!(
            keeper.path,
            PathBuf::from("d").join("d4dcc9d24c52fe3f21b2caab68bb3e17.json")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_that_may_not_be_searched_holds_no_secret_but_an_unreadable_file_fails() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &std::path::Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let dir = tempfile::TempDir::new().unwrap();
        let home = dir.path().join("home");
        let keeper = Keeper::at(home.join(DIR_NAME), Secret::new("obt_first".into()));
        logins::create_private_dir(keeper.path.parent().unwrap()).unwrap();
        std::fs::write(&keeper.path, "").unwrap();
        mode(&keeper.path, 0o000);
        // Root may read and search anything, so then there is nothing to see.
        if std::fs::File::open(&keeper.path).is_ok() {
            return;
        }
        assert_eq!(keeper.current().unwrap_err().code, codes::LOGIN_FILE);
        mode(&home, 0o000);
        let current = keeper.current();
        mode(&home, 0o700);
        assert_eq!(current.unwrap().expose(), "obt_first");
    }

    #[test]
    fn a_configuration_directory_that_cannot_exist_holds_no_secret() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("a-file");
        std::fs::write(&file, "").unwrap();
        let keeper = Keeper::at(file.join(DIR_NAME), Secret::new("obt_first".into()));
        assert_eq!(keeper.current().unwrap().expose(), "obt_first");
    }
}
