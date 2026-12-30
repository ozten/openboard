mod common;

use std::time::{SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use openboard_server::operator::{self, InviteOptions};
use openboard_server::Config;
use reqwest::{header, Client, StatusCode};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P384_SHA384_FIXED_SIGNING};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

const AUD: &str = "https://board.example";
const START: &str = "/v1/web/github";
const REDEEM: &str = "/v1/web/github/redeem";

struct TestBoard {
    dir: TempDir,
    http: Client,
    url: String,
    signer: EcdsaKeyPair,
    _stop: oneshot::Sender<()>,
}

impl TestBoard {
    async fn start() -> Self {
        Self::start_in(TempDir::new().unwrap()).await
    }

    async fn start_in(dir: TempDir) -> Self {
        let random = SystemRandom::new();
        let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &random).unwrap();
        let signer =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, der.as_ref(), &random)
                .unwrap();
        std::fs::write(
            dir.path().join("github-signin.json"),
            json!({
                "helper_url": "https://signin.example",
                "public_key": URL_SAFE_NO_PAD.encode(signer.public_key().as_ref()),
                "prelinks": { "88": "ops@example.com" }
            })
            .to_string(),
        )
        .unwrap();
        let mut config = Config::new(dir.path());
        config.port = 0;
        config.network = true;
        config.public_url = Some(AUD.into());
        let server = openboard_server::bind(config).await.unwrap();
        let url = format!("https://{}", server.local_addr());
        let http = common::pinned_client(server.fingerprint().unwrap());
        let (stop, stopped) = oneshot::channel();
        tokio::spawn(server.run(async {
            let _ = stopped.await;
        }));
        Self {
            dir,
            http,
            url,
            signer,
            _stop: stop,
        }
    }

    fn invite(&self, person: &str) -> String {
        operator::create_person_invite(self.dir.path(), person, &InviteOptions::default())
            .unwrap()
            .code
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}{path}", self.url))
            .header(header::HOST, "board.example")
            .header(header::ORIGIN, AUD)
    }

    async fn challenge(&self) -> (String, String) {
        let response = self.post(START).json(&json!({})).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let result: Value = response.json().await.unwrap();
        let url = result["url"].as_str().unwrap();
        let nonce = url
            .strip_prefix("https://signin.example/start?nonce=")
            .unwrap();
        (cookie, nonce.to_owned())
    }

    fn sign(&self, claims: Value) -> String {
        let compact = URL_SAFE_NO_PAD.encode(claims.to_string());
        let signature = self
            .signer
            .sign(&SystemRandom::new(), compact.as_bytes())
            .unwrap();
        format!("{compact}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
    }

    async fn redeem(&self, cookie: &str, assertion: &str) -> reqwest::Response {
        self.post(REDEEM)
            .header(header::COOKIE, cookie)
            .json(&json!({ "assertion": assertion }))
            .send()
            .await
            .unwrap()
    }
}

fn claims(nonce: &str, subject: &str, email: &str) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    json!({
        "provider": "github", "subject": subject, "login": "octocat", "email": email,
        "aud": AUD, "nonce": nonce, "iat": now, "exp": now + 60
    })
}

#[tokio::test]
async fn links_once_and_uses_the_stable_account() {
    let board = TestBoard::start().await;
    board.invite("dev@example.com");
    let (cookie, nonce) = board.challenge().await;
    let assertion = board.sign(claims(&nonce, "42", "dev@example.com"));
    let first = board.redeem(&cookie, &assertion).await;
    assert_eq!(first.status(), StatusCode::OK);
    let session_cookie = first.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(session_cookie.contains("Max-Age=86400"));
    let session: Value = board
        .http
        .get(format!("{}/v1/web/session", board.url))
        .header(header::HOST, "board.example")
        .header(header::COOKIE, session_cookie.split(';').next().unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["actor"]["handle"], "dev@example.com");
    assert_eq!(
        board.redeem(&cookie, &assertion).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let (cookie, nonce) = board.challenge().await;
    let same_account = board.sign(claims(&nonce, "42", "build--bot@example.com"));
    let first: Value = first.json().await.unwrap();
    let next: Value = board
        .redeem(&cookie, &same_account)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(first["actor"]["id"], next["actor"]["id"]);
    let (cookie, nonce) = board.challenge().await;
    let other_account = board.sign(claims(&nonce, "99", "dev@example.com"));
    assert_eq!(
        board.redeem(&cookie, &other_account).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn refuses_an_unsigned_uninvited_expired_cross_board_or_cross_browser_login() {
    let board = TestBoard::start().await;
    board.invite("dev@example.com");
    let (cookie, nonce) = board.challenge().await;
    let (other_browser, _) = board.challenge().await;
    let valid = board.sign(claims(&nonce, "42", "dev@example.com"));
    assert_eq!(
        board.redeem(&other_browser, &valid).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let mut wrong_aud = claims(&nonce, "42", "dev@example.com");
    wrong_aud["aud"] = json!("https://other.example");
    let mut expired = claims(&nonce, "42", "dev@example.com");
    expired["iat"] = json!(1);
    expired["exp"] = json!(61);
    let mut too_long = claims(&nonce, "42", "dev@example.com");
    too_long["exp"] = json!(too_long["iat"].as_u64().unwrap() + 61);
    for bad in [
        format!("{valid}a"),
        board.sign(wrong_aud),
        board.sign(expired),
        board.sign(too_long),
        board.sign(claims(&nonce, "42", "not-invited@example.com")),
    ] {
        assert_eq!(
            board.redeem(&cookie, &bad).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(board.redeem(&cookie, &valid).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn uses_an_operator_prelink_and_stops_sign_in_after_revocation() {
    let board = TestBoard::start().await;
    board.invite("ops@example.com");
    let (cookie, nonce) = board.challenge().await;
    let wrong_account = board.sign(claims(&nonce, "99", "ops@example.com"));
    assert_eq!(
        board.redeem(&cookie, &wrong_account).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let right_account = board.sign(claims(&nonce, "88", "build--bot@example.com"));
    assert_eq!(
        board.redeem(&cookie, &right_account).await.status(),
        StatusCode::OK
    );
    operator::revoke_principal(board.dir.path(), "ops@example.com").unwrap();
    let (cookie, nonce) = board.challenge().await;
    let revoked = board.sign(claims(&nonce, "88", "other@example.com"));
    assert_eq!(
        board.redeem(&cookie, &revoked).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let code = board.invite("ops@example.com");
    let response = board
        .post("/v1/web/login")
        .json(&json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (cookie, nonce) = board.challenge().await;
    let still_revoked = board.sign(claims(&nonce, "88", "other@example.com"));
    assert_eq!(
        board.redeem(&cookie, &still_revoked).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn upgrading_does_not_restore_expired_or_revoked_invites() {
    let dir = TempDir::new().unwrap();
    let mut config = Config::new(dir.path());
    config.port = 0;
    config.network = true;
    config.public_url = Some(AUD.into());
    drop(openboard_server::bind(config).await.unwrap());
    // Back to schema 6, before any sign-in or session columns.
    let conn = rusqlite::Connection::open(dir.path().join(openboard_server::DB_FILE_NAME)).unwrap();
    conn.execute_batch(
        "DROP TABLE signin_nonces; DROP TABLE person_identities;
         DROP INDEX credentials_by_session; DROP INDEX invites_by_session;
         DROP INDEX credentials_by_agent;
         ALTER TABLE credentials DROP COLUMN agent_id;
         ALTER TABLE credentials DROP COLUMN machine;
         DROP TABLE agents;
         DROP TABLE replaced_secrets;
         ALTER TABLE credentials DROP COLUMN renewable_until_ms;
         ALTER TABLE credentials DROP COLUMN renew_ttl_ms;
         ALTER TABLE credentials DROP COLUMN previous_hash;
         DROP TABLE agent_manifests;
         DROP TABLE agent_skills;
         DROP TABLE task_skills;
         ALTER TABLE principals DROP COLUMN contact;
         ALTER TABLE credentials DROP COLUMN owned;
         ALTER TABLE credentials DROP COLUMN session_id;
         ALTER TABLE invites DROP COLUMN session_id;
         PRAGMA user_version = 6;",
    )
    .unwrap();
    for person in ["expired@example.com", "revoked@example.com"] {
        operator::create_person_invite(dir.path(), person, &InviteOptions::default()).unwrap();
    }
    conn.execute(
        "UPDATE invites SET expires_ms = 0 WHERE principal_id =
         (SELECT id FROM principals WHERE handle_key = 'expired@example.com')",
        [],
    )
    .unwrap();
    drop(conn);
    operator::revoke_principal(dir.path(), "revoked@example.com").unwrap();

    let board = TestBoard::start_in(dir).await;
    for (subject, person) in [("42", "expired@example.com"), ("43", "revoked@example.com")] {
        let (cookie, nonce) = board.challenge().await;
        let assertion = board.sign(claims(&nonce, subject, person));
        assert_eq!(
            board.redeem(&cookie, &assertion).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    board.invite("revoked@example.com");
    let (cookie, nonce) = board.challenge().await;
    let assertion = board.sign(claims(&nonce, "43", "revoked@example.com"));
    assert_eq!(
        board.redeem(&cookie, &assertion).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn upgrading_keeps_github_links_and_their_revocation() {
    let dir = TempDir::new().unwrap();
    let mut config = Config::new(dir.path());
    config.port = 0;
    config.network = true;
    config.public_url = Some(AUD.into());
    drop(openboard_server::bind(config).await.unwrap());
    for person in ["linked@example.com", "revoked@example.com"] {
        operator::create_person_invite(dir.path(), person, &InviteOptions::default()).unwrap();
    }
    // Schema 7, as the first release of GitHub sign-in wrote it.
    let conn = rusqlite::Connection::open(dir.path().join(openboard_server::DB_FILE_NAME)).unwrap();
    conn.execute_batch(
        "DROP TABLE person_identities;
         ALTER TABLE signin_nonces RENAME TO github_nonces;
         DROP INDEX credentials_by_session; DROP INDEX invites_by_session;
         DROP INDEX credentials_by_agent;
         ALTER TABLE credentials DROP COLUMN agent_id;
         ALTER TABLE credentials DROP COLUMN machine;
         DROP TABLE agents;
         DROP TABLE replaced_secrets;
         ALTER TABLE credentials DROP COLUMN renewable_until_ms;
         ALTER TABLE credentials DROP COLUMN renew_ttl_ms;
         ALTER TABLE credentials DROP COLUMN previous_hash;
         DROP TABLE agent_manifests;
         DROP TABLE agent_skills;
         DROP TABLE task_skills;
         ALTER TABLE principals DROP COLUMN contact;
         ALTER TABLE credentials DROP COLUMN owned;
         ALTER TABLE credentials DROP COLUMN session_id;
         ALTER TABLE invites DROP COLUMN session_id;
         CREATE TABLE github_people (
             person_id TEXT NOT NULL PRIMARY KEY REFERENCES principals(id),
             subject   TEXT NOT NULL UNIQUE,
             disabled  INTEGER NOT NULL DEFAULT 0
         );
         INSERT INTO github_people SELECT id, '42', 0 FROM principals
          WHERE handle_key = 'linked@example.com';
         INSERT INTO github_people SELECT id, '43', 0 FROM principals
          WHERE handle_key = 'revoked@example.com';
         PRAGMA user_version = 7;",
    )
    .unwrap();
    drop(conn);
    // The operator's tools also work before the server has migrated.
    operator::revoke_principal(dir.path(), "revoked@example.com").unwrap();

    let board = TestBoard::start_in(dir).await;
    for (subject, status) in [("42", StatusCode::OK), ("43", StatusCode::UNAUTHORIZED)] {
        let (cookie, nonce) = board.challenge().await;
        // The address no longer matches, so only the stored link can work.
        let assertion = board.sign(claims(&nonce, subject, "moved@example.com"));
        assert_eq!(board.redeem(&cookie, &assertion).await.status(), status);
    }
}

#[tokio::test]
async fn github_sign_in_replaces_the_same_persons_browser_session() {
    let board = TestBoard::start().await;
    let code = board.invite("dev@example.com");
    let response = board
        .post("/v1/web/login")
        .json(&json!({ "code": code }))
        .send()
        .await
        .unwrap();
    let earlier = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let (cookie, nonce) = board.challenge().await;
    let assertion = board.sign(claims(&nonce, "42", "dev@example.com"));
    let next = board
        .redeem(&format!("{earlier}; {cookie}"), &assertion)
        .await;
    assert_eq!(next.status(), StatusCode::OK);
    let response = board
        .http
        .get(format!("{}/v1/web/session", board.url))
        .header(header::HOST, "board.example")
        .header(header::COOKIE, earlier)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn github_start_uses_its_own_rate_limit() {
    let board = TestBoard::start().await;
    assert_eq!(
        board.post(START).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    for _ in 0..openboard_server::Limits::default().joins_per_minute {
        assert_eq!(
            board
                .post(START)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        board
            .post(START)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        board.redeem("", "invalid").await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn only_one_request_can_spend_a_challenge() {
    let board = TestBoard::start().await;
    board.invite("dev@example.com");
    let (cookie, nonce) = board.challenge().await;
    let assertion = board.sign(claims(&nonce, "42", "dev@example.com"));
    let (first, second) = tokio::join!(
        board.redeem(&cookie, &assertion),
        board.redeem(&cookie, &assertion),
    );
    let statuses = [first.status(), second.status()];
    assert!(statuses.contains(&StatusCode::OK));
    assert!(statuses.contains(&StatusCode::UNAUTHORIZED));
}
