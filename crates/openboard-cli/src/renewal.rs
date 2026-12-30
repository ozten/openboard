use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use openboard_api::auth::token_audience;
use openboard_api::ErrorBody;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{RwLock, RwLockReadGuard};

use crate::client::{CONFIRM_TIMEOUT, RENEW_TIMEOUT};
use crate::error::{codes, Failure};
use crate::logins::{self, Secret};

const DIR_NAME: &str = "renewed";
const VERSION: u32 = 1;
const RESERVED_BYTES: usize = 4096;
pub const WAIT_FOR_RENEWAL: Duration =
    Duration::from_secs(RENEW_TIMEOUT.as_secs() + CONFIRM_TIMEOUT.as_secs() + 5);
const LOCK_POLL: Duration = Duration::from_millis(20);

static RENEWALS_IN_FLIGHT: RwLock<()> = RwLock::const_new(());

pub async fn hold_off_exit() -> RwLockReadGuard<'static, ()> {
    RENEWALS_IN_FLIGHT.read().await
}

pub async fn finish_renewals() {
    drop(RENEWALS_IN_FLIGHT.write().await);
}

#[derive(Serialize, Deserialize)]
struct Kept {
    version: u32,
    token: Secret,
    expires_at: String,
    #[serde(default)]
    renewable_until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<Secret>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Present {
    Current,
    Previous,
}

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

pub fn bearer(token: &Secret) -> reqwest::header::HeaderValue {
    let mut value = reqwest::header::HeaderValue::try_from(format!("Bearer {}", token.expose()))
        // A token with characters no header can carry is no token; the
        // board will answer `unauthenticated`.
        .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("Bearer invalid"));
    value.set_sensitive(true);
    value
}

#[derive(Clone)]
pub struct Keeper {
    board_token: Secret,
    path: PathBuf,
    lock_path: PathBuf,
}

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
    pub fn new(board_token: Secret) -> Option<Self> {
        let dir = logins::config_dir().ok()?.join(DIR_NAME);
        Some(Self::at(dir, board_token))
    }

    fn at(dir: PathBuf, board_token: Secret) -> Self {
        let name: String = Sha256::digest(board_token.expose().as_bytes())
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            board_token,
            path: dir.join(format!("{name}.json")),
            lock_path: dir.join(format!("{name}.lock")),
        }
    }

    pub fn current(&self) -> Result<Secret, Failure> {
        Ok(match self.kept()? {
            Some(kept) => kept.token,
            None => self.board_token.clone(),
        })
    }

    pub fn previous(&self) -> Option<Secret> {
        self.kept().ok()??.previous
    }

    fn kept(&self) -> Result<Option<Kept>, Failure> {
        // PermissionDenied is safe here: this user cannot have kept a secret it cannot reach.
        match std::fs::metadata(&self.path) {
            Err(error)
                if matches!(
                    error.kind(),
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

    pub async fn forget_previous_once_accepted(&self, sent: &Secret) {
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

    fn forget_previous(&self, mut kept: Kept) {
        kept.previous = None;
        if let (Ok(body), Ok(replacement)) = (
            serde_json::to_vec(&kept),
            logins::Replacement::begin(&self.path),
        ) {
            let _ = replacement.commit(body);
        }
    }

    fn remove_abandoned_temp_files(&self) {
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

    pub async fn wait_for_renewal(&self) {
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        let _ = lock(options, &self.lock_path, true, WAIT_FOR_RENEWAL).await;
    }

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
        if !dir.is_absolute() {
            return Err(format!(
                "the configuration directory {} is a relative path",
                dir.display()
            ));
        }
        logins::create_private_dir(dir).map_err(why)?;
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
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
            Present::Previous => match self.previous() {
                Some(previous) => previous,
                None => return Ok(None),
            },
        };
        self.remove_abandoned_temp_files();
        let mut replacement = logins::Replacement::begin(&self.path).map_err(why)?;
        replacement
            .reserve_disk_space(RESERVED_BYTES)
            .map_err(why)?;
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
        // Never pass the parser's error on: it can quote the token.
        let minted: Minted = serde_json::from_slice(&body)
            .map_err(|_| "the board's answer to the renewal cannot be read".to_owned())?;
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
        // Only after the commit: using the new secret ends the old one.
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
