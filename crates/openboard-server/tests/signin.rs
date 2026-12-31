mod common;

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use openboard_server::operator::{self, InviteOptions, NewSignInProvider, SignInProviderChange};
use openboard_server::Config;
use reqwest::{header, Client, StatusCode};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P384_SHA384_FIXED_SIGNING};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

const AUD: &str = "https://board.example";
const START: &str = "/v1/web/signin";
const REDEEM: &str = "/v1/web/signin/redeem";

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
        let signer = signer();
        write_settings(dir.path(), &signer, json!({ "88": "ops@example.com" }));
        Self::serve(dir, signer).await
    }

    async fn serve(dir: TempDir, signer: EcdsaKeyPair) -> Self {
        let config = config(dir.path());
        Self::serve_with(dir, signer, config).await
    }

    async fn serve_with(dir: TempDir, signer: EcdsaKeyPair, config: Config) -> Self {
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
        self.challenge_at("github").await
    }

    async fn challenge_at(&self, provider: &str) -> (String, String) {
        let response = self
            .post(START)
            .json(&json!({ "provider": provider }))
            .send()
            .await
            .unwrap();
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
            .or_else(|| {
                url.strip_prefix(&format!("https://signin.example/{provider}/start?nonce="))
            })
            .unwrap();
        (cookie, nonce.to_owned())
    }

    fn sign(&self, claims: Value) -> String {
        sign(&self.signer, claims)
    }

    /// Adds an OIDC provider and returns the key its helper signs with.
    fn add_oidc(&self, name: &str, session_ttl_secs: Option<u64>) -> EcdsaKeyPair {
        let signer = signer();
        operator::add_signin_provider(self.dir.path(), &oidc(name, &signer, session_ttl_secs))
            .unwrap();
        signer
    }

    /// Signs in through the OIDC provider `name` as the account `subject`.
    async fn oidc_sign_in(
        &self,
        name: &str,
        signer: &EcdsaKeyPair,
        subject: &str,
        email: &str,
    ) -> reqwest::Response {
        let (cookie, nonce) = self.challenge_at(name).await;
        let assertion = sign(signer, oidc_claims(name, &nonce, subject, email));
        self.redeem(&cookie, &assertion).await
    }

    async fn get(&self, path: &str, name: header::HeaderName, value: &str) -> reqwest::Response {
        self.http
            .get(format!("{}{path}", self.url))
            .header(header::HOST, "board.example")
            .header(name, value)
            .send()
            .await
            .unwrap()
    }

    async fn providers(&self) -> Value {
        self.get(START, header::ACCEPT, "application/json")
            .await
            .json()
            .await
            .unwrap()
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

fn signer() -> EcdsaKeyPair {
    let random = SystemRandom::new();
    let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &random).unwrap();
    EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, der.as_ref(), &random).unwrap()
}

fn public_key(signer: &EcdsaKeyPair) -> String {
    URL_SAFE_NO_PAD.encode(signer.public_key().as_ref())
}

fn sign(signer: &EcdsaKeyPair, claims: Value) -> String {
    let compact = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signature = signer
        .sign(&SystemRandom::new(), compact.as_bytes())
        .unwrap();
    format!("{compact}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
}

fn write_settings(dir: &Path, signer: &EcdsaKeyPair, prelinks: Value) {
    std::fs::write(
        dir.join("github-signin.json"),
        json!({
            "helper_url": "https://signin.example",
            "public_key": public_key(signer),
            "prelinks": prelinks
        })
        .to_string(),
    )
    .unwrap();
}

fn config(dir: &Path) -> Config {
    let mut config = Config::new(dir);
    config.port = 0;
    config.network = true;
    config.public_url = Some(AUD.into());
    config
}

fn oidc(name: &str, signer: &EcdsaKeyPair, session_ttl_secs: Option<u64>) -> NewSignInProvider {
    NewSignInProvider {
        name: name.into(),
        issuer: Some(format!("https://{name}.id.example/")),
        helper_url: format!("https://signin.example/{name}"),
        public_key: public_key(signer),
        label: None,
        session_ttl_secs,
    }
}

fn oidc_claims(provider: &str, nonce: &str, subject: &str, email: &str) -> Value {
    let mut claims = claims(nonce, subject, email);
    claims["provider"] = json!(provider);
    claims["iss"] = json!(format!("https://{provider}.id.example/"));
    claims
}

fn cookie_of(response: &reqwest::Response) -> String {
    response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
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
         DROP TABLE person_invites; DROP TABLE signin_linked_addresses; DROP TABLE signin_providers; DROP TABLE signin_prelinks;
         ALTER TABLE credentials DROP COLUMN signin_issuer;
         ALTER TABLE invites DROP COLUMN signin_issuer;
         DROP INDEX grants_by_creation; DROP INDEX grants_by_removal; DROP INDEX grants_by_replaced; DROP INDEX grants_by_pattern;
         ALTER TABLE grants DROP COLUMN replaces;
         DROP INDEX tasks_by_not_before;
         ALTER TABLE tasks DROP COLUMN not_before_ms;
         ALTER TABLE tasks DROP COLUMN max_attempts;
         ALTER TABLE tasks DROP COLUMN attempts;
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
         DROP TABLE person_invites; DROP TABLE signin_linked_addresses; DROP TABLE signin_providers; DROP TABLE signin_prelinks;
         ALTER TABLE credentials DROP COLUMN signin_issuer;
         ALTER TABLE invites DROP COLUMN signin_issuer;
         DROP INDEX grants_by_creation; DROP INDEX grants_by_removal; DROP INDEX grants_by_replaced; DROP INDEX grants_by_pattern;
         ALTER TABLE grants DROP COLUMN replaces;
         DROP INDEX tasks_by_not_before;
         ALTER TABLE tasks DROP COLUMN not_before_ms;
         ALTER TABLE tasks DROP COLUMN max_attempts;
         ALTER TABLE tasks DROP COLUMN attempts;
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
async fn provider_sign_in_replaces_the_same_persons_browser_session() {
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
async fn starting_a_sign_in_uses_its_own_rate_limit() {
    let board = TestBoard::start().await;
    assert_eq!(
        board.post(START).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let github = json!({ "provider": "github" });
    for _ in 0..openboard_server::Limits::default().joins_per_minute {
        assert_eq!(
            board
                .post(START)
                .json(&github)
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
            .json(&github)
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

#[tokio::test]
async fn an_unknown_provider_is_not_found() {
    let board = TestBoard::start().await;
    let response = board
        .post(START)
        .json(&json!({ "provider": "nobody" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn each_provider_is_trusted_only_for_itself() {
    let board = TestBoard::start().await;
    let corp = board.add_oidc("corp", None);
    let lab = board.add_oidc("lab", None);
    assert_eq!(
        board.providers().await,
        json!({ "providers": [
            { "name": "corp", "label": "corp" },
            { "name": "github", "label": "GitHub" },
            { "name": "lab", "label": "lab" },
        ] })
    );
    board.invite("ada@example.com");
    board.invite("bob@example.com");

    let (cookie, nonce) = board.challenge().await;
    let as_github = sign(&corp, claims(&nonce, "42", "ada@example.com"));
    assert_eq!(
        board.redeem(&cookie, &as_github).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let (cookie, nonce) = board.challenge_at("lab").await;
    let as_lab = sign(&corp, oidc_claims("lab", &nonce, "s", "ada@example.com"));
    assert_eq!(
        board.redeem(&cookie, &as_lab).await.status(),
        StatusCode::UNAUTHORIZED
    );

    let ada = board
        .oidc_sign_in("corp", &corp, "same subject", "ada@example.com")
        .await;
    let bob = board
        .oidc_sign_in("lab", &lab, "same subject", "bob@example.com")
        .await;
    let ada: Value = ada.json().await.unwrap();
    let bob: Value = bob.json().await.unwrap();
    assert_eq!(ada["actor"]["handle"], "ada@example.com");
    assert_eq!(bob["actor"]["handle"], "bob@example.com");
}

#[tokio::test]
async fn an_oidc_assertion_must_name_its_issuer() {
    let board = TestBoard::start().await;
    let corp = board.add_oidc("corp", None);
    board.invite("ada@example.com");
    let (cookie, nonce) = board.challenge_at("corp").await;
    let good = oidc_claims("corp", &nonce, "s", "ada@example.com");
    let mut missing = good.clone();
    missing.as_object_mut().unwrap().remove("iss");
    let mut wrong = good.clone();
    wrong["iss"] = json!("https://corp.id.example");
    let mut bad_subject = good.clone();
    bad_subject["subject"] = json!("s".repeat(256));
    for bad in [missing, wrong, bad_subject] {
        assert_eq!(
            board.redeem(&cookie, &sign(&corp, bad)).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let mut foreign = claims(&nonce, "42", "ada@example.com");
    foreign["iss"] = json!("https://corp.id.example/");
    let (github_cookie, github_nonce) = board.challenge().await;
    foreign["nonce"] = json!(github_nonce);
    assert_eq!(
        board
            .redeem(&github_cookie, &board.sign(foreign))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        board.redeem(&cookie, &sign(&corp, good)).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_session_lasts_as_long_as_its_provider_says() {
    let board = TestBoard::start().await;
    let corp = board.add_oidc("corp", Some(600));
    board.invite("ada@example.com");
    let response = board
        .oidc_sign_in("corp", &corp, "s", "ada@example.com")
        .await;
    let set_cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(set_cookie.contains("Max-Age=600"), "{set_cookie}");
    let credential = operator::list_credentials(board.dir.path())
        .unwrap()
        .pop()
        .unwrap();
    let session: Value = response.json().await.unwrap();
    assert_eq!(session["credential"]["expires_at"], credential.expires_at);
    let seconds = |at: &str| {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.query_row("SELECT unixepoch(?1)", [at], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(
        seconds(&credential.expires_at) - seconds(&credential.created_at),
        600
    );
}

#[tokio::test]
async fn a_link_by_email_is_reserved_and_spent_once() {
    let board = TestBoard::start().await;
    let corp = board.add_oidc("corp", None);
    board.invite("dev@example.com");
    operator::link_signin(
        board.dir.path(),
        "dev@example.com",
        "corp",
        "Dev.Alias@corp.example",
    )
    .unwrap();
    let waiting = || {
        let providers = operator::list_signin_providers(board.dir.path()).unwrap();
        (providers[0].linked_people, providers[0].waiting_links)
    };
    assert_eq!(waiting(), (0, 1));
    let reserved = board
        .oidc_sign_in("corp", &corp, "other", "dev@example.com")
        .await;
    assert_eq!(reserved.status(), StatusCode::UNAUTHORIZED);
    let linked = board
        .oidc_sign_in("corp", &corp, "s1", "dev.alias@corp.example")
        .await;
    assert_eq!(linked.status(), StatusCode::OK);
    let linked: Value = linked.json().await.unwrap();
    assert_eq!(linked["actor"]["handle"], "dev@example.com");
    assert_eq!(waiting(), (1, 0));
    let again = board
        .oidc_sign_in("corp", &corp, "s2", "dev.alias@corp.example")
        .await;
    assert_eq!(again.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_change_applies_without_a_restart() {
    let board = TestBoard::start().await;
    board.add_oidc("corp", None);
    board.invite("ada@example.com");
    let new = signer();
    operator::set_signin_provider(
        board.dir.path(),
        "corp",
        &SignInProviderChange {
            public_key: Some(public_key(&new)),
            label: Some(" Example Corp ".into()),
            ..SignInProviderChange::default()
        },
    )
    .unwrap();
    assert_eq!(
        board.providers().await["providers"][0]["label"],
        "Example Corp"
    );
    let signed_in = board
        .oidc_sign_in("corp", &new, "s", "ada@example.com")
        .await;
    assert_eq!(signed_in.status(), StatusCode::OK);
}

#[tokio::test]
async fn removing_a_provider_ends_its_sessions_and_logins_but_not_agents() {
    let board = TestBoard::start().await;
    let corp = board.add_oidc("corp", None);
    board.invite("ada@example.com");
    operator::grant(
        board.dir.path(),
        "general",
        "build/",
        "ada@example.com",
        "read,post",
        None,
    )
    .unwrap();
    let response = board
        .oidc_sign_in("corp", &corp, "s", "ada@example.com")
        .await;
    let session = cookie_of(&response);
    let body: Value = response.json().await.unwrap();
    let csrf = body["csrf_token"].as_str().unwrap().to_owned();
    let as_session = |path: &str| {
        board
            .post(path)
            .header(header::COOKIE, &session)
            .header("x-openboard-csrf", &csrf)
    };
    let encoded: String = as_session("/v1/web/cli-invite")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let invite = openboard_api::auth::Invite::decode(&encoded).unwrap();
    let joined: Value = board
        .post("/v1/join")
        .json(&json!({ "code": invite.code }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let minted: Value = as_session("/v1/tokens")
        .json(&json!({ "board": "general", "can": ["build/=read"], "profile": "worker" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bearer = |token: &Value| format!("Bearer {}", token.as_str().unwrap());
    let cli = bearer(&joined["token"]);
    let agent = bearer(&minted["token"]);
    let code = board.invite("ada@example.com");
    let by_code = board
        .post("/v1/web/login")
        .json(&json!({ "code": code }))
        .send()
        .await
        .unwrap();
    let by_code = cookie_of(&by_code);

    let removed = operator::remove_signin_provider(board.dir.path(), "corp").unwrap();
    assert_eq!(removed.sessions.len(), 1);
    for (name, value, status) in [
        (header::COOKIE, &session, StatusCode::UNAUTHORIZED),
        (header::AUTHORIZATION, &cli, StatusCode::UNAUTHORIZED),
        (header::AUTHORIZATION, &agent, StatusCode::OK),
        (header::COOKIE, &by_code, StatusCode::OK),
    ] {
        let response = board.get("/v1/whoami", name, value).await;
        assert_eq!(response.status(), status, "{value}");
    }
    assert_eq!(board.providers().await["providers"][0]["name"], "github");
    let gone = board
        .post(START)
        .json(&json!({ "provider": "corp" }))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn adding_a_provider_again_does_not_revive_a_revoked_person() {
    let board = TestBoard::start().await;
    let corp = board.add_oidc("corp", None);
    board.invite("ada@example.com");
    let first = board
        .oidc_sign_in("corp", &corp, "s", "ada@example.com")
        .await;
    assert_eq!(first.status(), StatusCode::OK);
    operator::revoke_principal(board.dir.path(), "ada@example.com").unwrap();
    operator::remove_signin_provider(board.dir.path(), "corp").unwrap();
    let corp = board.add_oidc("corp", None);
    board.invite("ada@example.com");
    for subject in ["s", "new"] {
        let again = board
            .oidc_sign_in("corp", &corp, subject, "ada@example.com")
            .await;
        assert_eq!(again.status(), StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn the_settings_file_moves_into_the_database() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    assert!(!dir.join("github-signin.json").exists());
    assert!(dir.join("github-signin.json.imported").exists());
    let github = &operator::list_signin_providers(dir).unwrap()[0];
    assert_eq!(github.issuer, "https://github.com");
    assert_eq!(github.session_ttl_secs, 86_400);
    assert_eq!(github.waiting_links, 1);

    board.invite("ops@example.com");
    let (cookie, nonce) = board.challenge().await;
    let assertion = board.sign(claims(&nonce, "88", "ops@example.com"));
    assert_eq!(
        board.redeem(&cookie, &assertion).await.status(),
        StatusCode::OK
    );
    operator::set_signin_provider(
        dir,
        "github",
        &SignInProviderChange {
            label: Some("Code".into()),
            session_ttl_secs: Some(3600),
            ..SignInProviderChange::default()
        },
    )
    .unwrap();

    let TestBoard { dir, _stop, .. } = board;
    drop(_stop);
    let new = signer();
    write_settings(
        dir.path(),
        &new,
        json!({ "89": "ops@example.com", "90": "dev@example.com" }),
    );
    let board = loop {
        match openboard_server::bind(config(dir.path())).await {
            Ok(server) => break server,
            Err(openboard_server::ServeError::DataDirInUse(_)) => tokio::task::yield_now().await,
            Err(error) => panic!("{error}"),
        }
    };
    drop(board);
    let providers = operator::list_signin_providers(dir.path()).unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].label, "Code");
    assert_eq!(providers[0].session_ttl_secs, 3600);
    assert_eq!(providers[0].linked_people, 1);
    assert_eq!(providers[0].waiting_links, 1);
}

#[tokio::test]
async fn an_invalid_settings_file_stops_the_start_and_is_left_alone() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("github-signin.json");
    std::fs::write(&file, "{}").unwrap();
    let error = openboard_server::bind(config(dir.path()))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("github-signin.json"), "{error}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}");
}

#[tokio::test]
async fn a_board_without_its_public_url_starts_and_offers_no_providers() {
    let dir = TempDir::new().unwrap();
    drop(openboard_server::bind(config(dir.path())).await.unwrap());
    let signer = signer();
    operator::add_signin_provider(dir.path(), &oidc("corp", &signer, None)).unwrap();
    let mut without = config(dir.path());
    without.public_url = None;
    let board = TestBoard::serve_with(dir, signer, without).await;
    assert_eq!(board.providers().await, json!({ "providers": [] }));
    let response = board
        .post(START)
        .json(&json!({ "provider": "corp" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn another_persons_invited_address_cannot_be_linked() {
    let board = TestBoard::start().await;
    board.add_oidc("corp", None);
    board.invite("dev@example.com");
    board.invite("ops@example.com");
    let link =
        |account: &str| operator::link_signin(board.dir.path(), "dev@example.com", "corp", account);
    let error = link("Ops@Example.com").unwrap_err().to_string();
    assert!(error.contains("another person"), "{error}");
    let providers = operator::list_signin_providers(board.dir.path()).unwrap();
    assert_eq!(providers[0].waiting_links, 0);
    link("dev@example.com").unwrap();
}

#[tokio::test]
async fn another_host_is_offered_nothing() {
    let board = TestBoard::start().await;
    let other = |request: reqwest::RequestBuilder| {
        request
            .header(header::HOST, "other.example")
            .header(header::ORIGIN, "https://other.example")
    };
    let list: Value = other(board.http.get(format!("{}{START}", board.url)))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list, json!({ "providers": [] }));
    for (path, body) in [
        (START, json!({ "provider": "github" })),
        (REDEEM, json!({ "assertion": "a.b" })),
    ] {
        let response = other(board.http.post(format!("{}{path}", board.url)))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

/// A CLI login made from the browser session `signed_in` answered with.
async fn cli_login(board: &TestBoard, signed_in: reqwest::Response) -> (String, String, String) {
    let session = cookie_of(&signed_in);
    let body: Value = signed_in.json().await.unwrap();
    let csrf = body["csrf_token"].as_str().unwrap().to_owned();
    let code = setup_code(board, &session, &csrf).await;
    (session, csrf, join(board, &code).await.unwrap())
}

async fn setup_code(board: &TestBoard, session: &str, csrf: &str) -> String {
    let encoded: String = board
        .post("/v1/web/cli-invite")
        .header(header::COOKIE, session)
        .header("x-openboard-csrf", csrf)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    openboard_api::auth::Invite::decode(&encoded).unwrap().code
}

/// The bearer header the setup code turns into.
async fn join(board: &TestBoard, code: &str) -> Option<String> {
    let response = board
        .post("/v1/join")
        .json(&json!({ "code": code }))
        .send()
        .await
        .unwrap();
    if response.status() != StatusCode::OK {
        return None;
    }
    let joined: Value = response.json().await.unwrap();
    Some(format!("Bearer {}", joined["token"].as_str().unwrap()))
}

async fn code_login(board: &TestBoard, person: &str, replaces: &str) -> reqwest::Response {
    let code = board.invite(person);
    board
        .post("/v1/web/login")
        .header(header::COOKIE, replaces)
        .json(&json!({ "code": code }))
        .send()
        .await
        .unwrap()
}

async fn status_of(board: &TestBoard, name: header::HeaderName, value: &str) -> StatusCode {
    board.get("/v1/whoami", name, value).await.status()
}

#[tokio::test]
async fn a_cli_login_remembers_its_provider_after_moving_to_another_session() {
    let board = TestBoard::start().await;
    let corp = board.add_oidc("corp", None);
    board.invite("ada@example.com");
    let signed_in = board
        .oidc_sign_in("corp", &corp, "s", "ada@example.com")
        .await;
    let (session, csrf, cli) = cli_login(&board, signed_in).await;
    let pending = setup_code(&board, &session, &csrf).await;
    let by_code = code_login(&board, "ada@example.com", &session).await;
    let by_code = cookie_of(&by_code);
    assert_eq!(
        status_of(&board, header::AUTHORIZATION, &cli).await,
        StatusCode::OK
    );

    let removed = operator::remove_signin_provider(board.dir.path(), "corp").unwrap();
    assert!(removed.sessions.is_empty());
    assert_eq!(
        status_of(&board, header::AUTHORIZATION, &cli).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(join(&board, &pending).await, None);
    assert_eq!(
        status_of(&board, header::COOKIE, &by_code).await,
        StatusCode::OK
    );
    let conn =
        rusqlite::Connection::open(board.dir.path().join(openboard_server::DB_FILE_NAME)).unwrap();
    let twice: i64 = conn
        .query_row(
            "SELECT count(*) FROM (SELECT credential_id FROM security_log
              WHERE kind = 'credential.revoked' GROUP BY credential_id HAVING count(*) > 1)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(twice, 0);
}

#[tokio::test]
async fn an_address_alone_links_only_someone_linked_nowhere() {
    let board = TestBoard::start().await;
    let corp = board.add_oidc("corp", None);
    let lab = board.add_oidc("lab", None);
    board.invite("ada@example.com");
    let first = board
        .oidc_sign_in("corp", &corp, "s", "ada@example.com")
        .await;
    assert_eq!(first.status(), StatusCode::OK);
    let second = board
        .oidc_sign_in("lab", &lab, "s", "ada@example.com")
        .await;
    assert_eq!(second.status(), StatusCode::UNAUTHORIZED);

    let error = operator::link_signin(
        board.dir.path(),
        "ada@example.com",
        "corp",
        "ada@example.com",
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("admin signin unlink"), "{error}");
    operator::link_signin(
        board.dir.path(),
        "ada@example.com",
        "lab",
        "ada@example.com",
    )
    .unwrap();
    let linked = board
        .oidc_sign_in("lab", &lab, "s", "ada@example.com")
        .await;
    assert_eq!(linked.status(), StatusCode::OK);
}

#[tokio::test]
async fn waiting_links_outlive_their_provider() {
    let board = TestBoard::start().await;
    board.add_oidc("corp", None);
    board.invite("dev@example.com");
    operator::link_signin(
        board.dir.path(),
        "dev@example.com",
        "corp",
        "alias@corp.example",
    )
    .unwrap();
    operator::remove_signin_provider(board.dir.path(), "corp").unwrap();

    let invite = || {
        operator::create_person_invite(
            board.dir.path(),
            "Alias@corp.example",
            &InviteOptions::default(),
        )
    };
    let error = invite().unwrap_err().to_string();
    assert!(error.contains("signin unlink"), "{error}");

    let corp = board.add_oidc("corp", None);
    let linked: Value = board
        .oidc_sign_in("corp", &corp, "s", "alias@corp.example")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(linked["actor"]["handle"], "dev@example.com");
    invite().unwrap();
}

#[tokio::test]
async fn unlinking_forgets_the_account_and_ends_what_came_through_it() {
    let board = TestBoard::start().await;
    let corp = board.add_oidc("corp", None);
    board.invite("ada@example.com");
    board.invite("bob@example.com");
    let bob = board
        .oidc_sign_in("corp", &corp, "bob", "bob@example.com")
        .await;
    let bob = cookie_of(&bob);
    let signed_in = board
        .oidc_sign_in("corp", &corp, "s", "ada@example.com")
        .await;
    let (session, csrf, cli) = cli_login(&board, signed_in).await;
    let pending = setup_code(&board, &session, &csrf).await;
    let by_code = code_login(&board, "ada@example.com", "").await;
    let by_code = cookie_of(&by_code);
    let unlink = || operator::unlink_signin(board.dir.path(), "Ada@example.com", "corp");

    assert_eq!(unlink().unwrap().sessions.len(), 1);
    for (name, value, status) in [
        (header::COOKIE, &session, StatusCode::UNAUTHORIZED),
        (header::AUTHORIZATION, &cli, StatusCode::UNAUTHORIZED),
        (header::COOKIE, &by_code, StatusCode::OK),
        (header::COOKIE, &bob, StatusCode::OK),
    ] {
        assert_eq!(status_of(&board, name, value).await, status, "{value}");
    }
    assert_eq!(join(&board, &pending).await, None);
    let error = unlink().unwrap_err().to_string();
    assert!(error.contains("no account"), "{error}");
    let again = board
        .oidc_sign_in("corp", &corp, "new", "ada@example.com")
        .await;
    assert_eq!(again.status(), StatusCode::OK);

    operator::revoke_principal(board.dir.path(), "ada@example.com").unwrap();
    unlink().unwrap();
    board.invite("ada@example.com");
    let after_revocation = board
        .oidc_sign_in("corp", &corp, "new", "ada@example.com")
        .await;
    assert_eq!(after_revocation.status(), StatusCode::OK);
    let logged = operator::security_log(board.dir.path(), None);
    assert!(format!("{logged:?}").contains("signin.person.unlinked"));
}

#[tokio::test]
async fn unlinking_removes_a_waiting_link_for_someone_never_invited() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let unlink = || operator::unlink_signin(dir, "Ops@example.com", "github");

    let unlinked = unlink().unwrap();
    assert_eq!(unlinked.person, "ops@example.com");
    assert!(unlinked.sessions.is_empty());
    let github = &operator::list_signin_providers(dir).unwrap()[0];
    assert_eq!(github.waiting_links, 0);
    let error = unlink().unwrap_err().to_string();
    assert!(error.contains("no account"), "{error}");
}

#[tokio::test]
async fn unlinking_takes_the_issuer_of_a_removed_provider() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    board.add_oidc("corp", None);
    let issuer = operator::list_signin_providers(dir)
        .unwrap()
        .into_iter()
        .find(|provider| provider.name == "corp")
        .unwrap()
        .issuer;
    board.invite("dev@example.com");
    operator::link_signin(dir, "dev@example.com", "corp", "alias@corp.example").unwrap();
    operator::remove_signin_provider(dir, "corp").unwrap();
    let invite =
        || operator::create_person_invite(dir, "alias@corp.example", &InviteOptions::default());

    let error = invite().unwrap_err().to_string();
    let command = format!("admin signin unlink dev@example.com {issuer}`");
    assert!(error.contains(&command), "{error}");
    let unlinked = operator::unlink_signin(dir, "dev@example.com", &issuer).unwrap();
    assert_eq!(unlinked.provider, issuer);
    let logged = operator::security_log(dir, None);
    assert!(format!("{logged:?}").contains(&issuer), "{logged:?}");
    invite().unwrap();
}

#[tokio::test]
async fn providers_are_added_only_to_a_board_given_its_public_url() {
    let dir = TempDir::new().unwrap();
    let mut without = config(dir.path());
    without.public_url = None;
    drop(openboard_server::bind(without).await.unwrap());
    let error = operator::add_signin_provider(dir.path(), &oidc("corp", &signer(), None))
        .unwrap_err()
        .to_string();
    assert!(error.contains("--public-url"), "{error}");
}

#[tokio::test]
async fn upgrading_from_schema_12_adds_providers() {
    let dir = TempDir::new().unwrap();
    drop(openboard_server::bind(config(dir.path())).await.unwrap());
    let conn = rusqlite::Connection::open(dir.path().join(openboard_server::DB_FILE_NAME)).unwrap();
    conn.execute_batch(
        "DROP TABLE person_invites; DROP TABLE signin_linked_addresses; DROP TABLE signin_providers; DROP TABLE signin_prelinks;
         ALTER TABLE credentials DROP COLUMN signin_issuer;
         ALTER TABLE invites DROP COLUMN signin_issuer;
         DROP INDEX grants_by_creation; DROP INDEX grants_by_removal; DROP INDEX grants_by_replaced; DROP INDEX grants_by_pattern;
         ALTER TABLE grants DROP COLUMN replaces;
         DROP INDEX tasks_by_not_before;
         ALTER TABLE tasks DROP COLUMN not_before_ms;
         ALTER TABLE tasks DROP COLUMN max_attempts;
         ALTER TABLE tasks DROP COLUMN attempts;
         PRAGMA user_version = 12;",
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        operator::list_signin_providers(dir.path()),
        Err(operator::OperatorError::SignInNeedsStart)
    ));
    drop(openboard_server::bind(config(dir.path())).await.unwrap());
    assert!(operator::list_signin_providers(dir.path())
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_linked_account_manages_only_while_its_provider_is_configured() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let corp = board.add_oidc("corp", None);
    // An invite that is soon over, so that only the account is left to count.
    let brief = InviteOptions {
        ttl_secs: 2,
        ..InviteOptions::default()
    };
    operator::create_person_invite(dir, "ada@example.com", &brief).unwrap();
    let signed_in = board
        .oidc_sign_in("corp", &corp, "s", "ada@example.com")
        .await;
    assert_eq!(signed_in.status(), StatusCode::OK);
    let invite = operator::create_invite(dir, "admin", &InviteOptions::default()).unwrap();
    let admin = join(&board, &invite.invite.code).await.unwrap();
    let grant = |who: &str| operator::grant(dir, "general", "*", who, "all", None).unwrap();
    grant("ada@example.com");
    let own = grant("admin").id;
    let unmanaged = || async {
        let response = board
            .post("/v1/boards/general/grants/preview")
            .header(header::AUTHORIZATION, &admin)
            .json(&json!({ "remove": { "id": own } }))
            .send()
            .await
            .unwrap();
        let preview: Value = response.json().await.unwrap();
        preview["leaves_unmanaged"].as_bool().unwrap()
    };

    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    assert!(!unmanaged().await);
    operator::remove_signin_provider(dir, "corp").unwrap();
    assert!(unmanaged().await);
    board.add_oidc("corp", None);
    assert!(!unmanaged().await);
}
