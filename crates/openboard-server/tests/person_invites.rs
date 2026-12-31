//! Invites a board's manager makes, from the request to the first sign-in,
//! end to end over HTTPS. `docs/permissions.md`, "Inviting people", is the
//! specification.

mod common;

use std::time::{SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use openboard_api::codes;
use openboard_server::operator::{
    self, InviteOptions, ManagerInvitesChange, NewSignInProvider, OperatorError,
};
use openboard_server::Config;
use reqwest::{header, Client, Method, StatusCode};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P384_SHA384_FIXED_SIGNING};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::oneshot;

const AUD: &str = "https://board.example";
const MIA: &str = "mia@example.com";
const NEW: &str = "new@example.com";

struct TestBoard {
    dir: TempDir,
    http: Client,
    url: String,
    signer: EcdsaKeyPair,
    stop: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

/// A browser session.
#[derive(Clone)]
struct Session {
    cookie: String,
    csrf: String,
}

fn signer() -> EcdsaKeyPair {
    let random = SystemRandom::new();
    let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &random).unwrap();
    EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, der.as_ref(), &random).unwrap()
}

fn provider(name: &str, issuer: &str, signer: &EcdsaKeyPair) -> NewSignInProvider {
    NewSignInProvider {
        name: name.into(),
        issuer: Some(issuer.into()),
        helper_url: format!("https://signin.example/{name}"),
        public_key: URL_SAFE_NO_PAD.encode(signer.public_key().as_ref()),
        label: Some("Company".into()),
        session_ttl_secs: None,
    }
}

fn issuer_of(name: &str) -> String {
    format!("https://{name}.id.example/")
}

fn assertion(signer: &EcdsaKeyPair, name: &str, nonce: &str, subject: &str, email: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({
        "provider": name, "iss": issuer_of(name), "subject": subject, "login": "someone",
        "email": email, "aud": AUD, "nonce": nonce, "iat": now, "exp": now + 60
    });
    let compact = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signature = signer
        .sign(&SystemRandom::new(), compact.as_bytes())
        .unwrap();
    format!("{compact}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
}

fn config(dir: &std::path::Path, tries: u32) -> Config {
    let mut config = Config::new(dir);
    config.port = 0;
    config.network = true;
    config.public_url = Some(AUD.into());
    config.limits.person_invite_tries_per_hour = tries;
    config.limits.joins_per_minute = 100_000;
    config.limits.auth_failures_per_minute = 100_000;
    config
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

async fn session_of(response: reqwest::Response) -> Session {
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = cookie_of(&response);
    let body: Value = response.json().await.unwrap();
    Session {
        cookie,
        csrf: body["csrf_token"].as_str().unwrap().to_owned(),
    }
}

async fn answer(response: reqwest::Response) -> (StatusCode, Value) {
    let status = response.status();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or_default()
}

fn change(
    provider: Option<&str>,
    domains: Option<&[&str]>,
    boards: Option<&[&str]>,
) -> ManagerInvitesChange {
    let owned = |list: &[&str]| list.iter().map(|item| item.to_string()).collect();
    ManagerInvitesChange {
        provider: provider.map(str::to_owned),
        domains: domains.map(owned),
        boards: boards.map(owned),
    }
}

impl TestBoard {
    /// Boards `ops` and `web`, both managed by mia, invites on for both
    /// through the provider `corp` for example.com.
    async fn start() -> Self {
        Self::start_with(100_000).await
    }

    async fn start_with(tries: u32) -> Self {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut board = Self {
            dir: TempDir::new().unwrap(),
            http: Client::new(),
            url: String::new(),
            signer: signer(),
            stop: None,
            task: None,
        };
        board.serve(tries).await;
        let dir = board.dir.path();
        operator::add_signin_provider(dir, &provider("corp", &issuer_of("corp"), &board.signer))
            .unwrap();
        operator::create_person_invite(dir, MIA, &InviteOptions::default()).unwrap();
        for name in ["ops", "web"] {
            board.grant(name, "*", MIA, "all");
        }
        board.turn_on(&["example.com"], &["ops", "web"]);
        board
    }

    async fn serve(&mut self, tries: u32) {
        let server = openboard_server::bind(config(self.dir.path(), tries))
            .await
            .unwrap();
        self.url = format!("https://{}", server.local_addr());
        self.http = common::pinned_client(server.fingerprint().unwrap());
        let (stop, stopped) = oneshot::channel();
        self.stop = Some(stop);
        self.task = Some(tokio::spawn(async move {
            server
                .run(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        }));
    }

    async fn stop(&mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        self.task.take().unwrap().await.unwrap();
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.dir.path().join(openboard_server::DB_FILE_NAME)).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.db().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    /// Why each invite for `email` ended, oldest first; `open` for one that
    /// has not.
    fn endings(&self, email: &str) -> Vec<String> {
        self.db()
            .prepare(
                "SELECT coalesce(end_reason, 'open') FROM person_invites
                  WHERE email_key = ?1 ORDER BY created_ms, rowid",
            )
            .unwrap()
            .query_map([email], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn grant(&self, board: &str, pattern: &str, who: &str, verbs: &str) -> String {
        operator::grant(self.dir.path(), board, pattern, who, verbs, None)
            .unwrap()
            .id
    }

    fn ungrant_all(&self, board: &str, who: &str) {
        let dir = self.dir.path();
        for grant in operator::list_grants(dir, Some(board)).unwrap() {
            if grant.grantee == who {
                operator::ungrant(dir, &grant.id).unwrap();
            }
        }
    }

    fn turn_on(&self, domains: &[&str], boards: &[&str]) {
        operator::set_manager_invites(
            self.dir.path(),
            &change(Some("corp"), Some(domains), Some(boards)),
            true,
        )
        .unwrap();
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.url))
            .header(header::HOST, "board.example")
            .header(header::ORIGIN, AUD)
    }

    fn as_session(&self, session: &Session, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.request(method, path)
            .header(header::COOKIE, &session.cookie)
            .header("x-openboard-csrf", &session.csrf)
    }

    /// A browser session by the operator's sign-in link.
    async fn link_login(&self, person: &str) -> Session {
        let link =
            operator::create_person_invite(self.dir.path(), person, &InviteOptions::default())
                .unwrap();
        let response = self
            .request(Method::POST, "/v1/web/login")
            .json(&json!({ "code": link.code }))
            .send()
            .await
            .unwrap();
        session_of(response).await
    }

    async fn challenge(&self, name: &str) -> (String, String) {
        let response = self
            .request(Method::POST, "/v1/web/signin")
            .json(&json!({ "provider": name }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = cookie_of(&response);
        let body: Value = response.json().await.unwrap();
        let (_, nonce) = body["url"].as_str().unwrap().split_once("nonce=").unwrap();
        (cookie, nonce.to_owned())
    }

    async fn redeem(&self, cookie: &str, assertion: &str) -> reqwest::Response {
        self.request(Method::POST, "/v1/web/signin/redeem")
            .header(header::COOKIE, cookie)
            .json(&json!({ "assertion": assertion }))
            .send()
            .await
            .unwrap()
    }

    async fn sign_in_at(
        &self,
        name: &str,
        signer: &EcdsaKeyPair,
        subject: &str,
        email: &str,
    ) -> reqwest::Response {
        let (cookie, nonce) = self.challenge(name).await;
        self.redeem(&cookie, &assertion(signer, name, &nonce, subject, email))
            .await
    }

    async fn sign_in(&self, subject: &str, email: &str) -> reqwest::Response {
        self.sign_in_at("corp", &self.signer, subject, email).await
    }

    async fn invite(&self, by: &Session, board: &str, body: Value) -> (StatusCode, Value) {
        answer(
            self.as_session(
                by,
                Method::POST,
                &format!("/v1/boards/{board}/person-invites"),
            )
            .json(&body)
            .send()
            .await
            .unwrap(),
        )
        .await
    }

    async fn invited(&self, by: &Session, board: &str, email: &str) -> String {
        let (status, body) = self.invite(by, board, ask(email)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["invite"]["id"].as_str().unwrap().to_owned()
    }

    async fn listing(&self, by: &Session, board: &str) -> (StatusCode, Value) {
        answer(
            self.as_session(
                by,
                Method::GET,
                &format!("/v1/boards/{board}/person-invites"),
            )
            .send()
            .await
            .unwrap(),
        )
        .await
    }

    async fn cancel(&self, by: &Session, board: &str, id: &str) -> StatusCode {
        self.as_session(
            by,
            Method::DELETE,
            &format!("/v1/boards/{board}/person-invites/{id}"),
        )
        .send()
        .await
        .unwrap()
        .status()
    }

    async fn web_grant(&self, by: &Session, board: &str, who: &str, verbs: &str) -> String {
        let response = self
            .as_session(by, Method::POST, &format!("/v1/boards/{board}/grants"))
            .json(&json!({ "pattern": "*", "grantee": who, "verbs": verbs }))
            .send()
            .await
            .unwrap();
        let (status, body) = answer(response).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["grant"]["id"].as_str().unwrap().to_owned()
    }

    fn grants_of(&self, who: &str) -> Vec<(String, String, String, String)> {
        operator::list_grants(self.dir.path(), None)
            .unwrap()
            .into_iter()
            .filter(|grant| grant.grantee == who)
            .map(|grant| (grant.board, grant.pattern, grant.verbs, grant.created_by))
            .collect()
    }

    fn has_person(&self, email: &str) -> bool {
        operator::list_people(self.dir.path())
            .unwrap()
            .iter()
            .any(|person| person.handle == email)
    }
}

fn ask(email: &str) -> Value {
    json!({ "email": email, "pattern": "build/", "verbs": "read,post" })
}

async fn refused(response: reqwest::Response) -> (StatusCode, Value) {
    let (status, body) = answer(response).await;
    assert_ne!(status, StatusCode::OK, "{body}");
    (status, body)
}

#[tokio::test]
async fn an_invited_person_signs_in_to_exactly_the_access_given() {
    let board = TestBoard::start().await;
    let mia = board.link_login(MIA).await;
    let (status, made) = board
        .invite(
            &mia,
            "ops",
            json!({
                "email": "New@Example.com", "pattern": "build/", "verbs": "read,post",
                "expires_in_secs": 3600
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["provider"], "Company");
    assert_eq!(made["url"], AUD);
    assert_eq!(made["invite"]["email"], NEW);
    assert_eq!(made["invite"]["invited_by"], MIA);
    assert!(!board.has_person(NEW));

    let (_, listed) = board.listing(&mia, "ops").await;
    assert_eq!(listed["may_invite"], true);
    assert_eq!(listed["provider"], "Company");
    assert_eq!(listed["url"], AUD);
    assert_eq!(listed["invites"][0], made["invite"]);

    let pending = operator::list_invites(board.dir.path()).unwrap();
    let pending = pending
        .iter()
        .find(|invite| invite.principal == NEW)
        .unwrap();
    assert_eq!(pending.manager_invite.as_ref().unwrap().inviter, MIA);

    let person = session_of(board.sign_in("s-new", NEW).await).await;
    let grants = board.grants_of(NEW);
    assert_eq!(
        grants,
        [(
            "ops".into(),
            "build/".into(),
            "read,post".into(),
            MIA.into()
        )]
    );
    let held = operator::list_grants(board.dir.path(), Some("ops")).unwrap();
    let held = held.iter().find(|grant| grant.grantee == NEW).unwrap();
    assert_eq!(
        held.expires_at.as_deref(),
        made["invite"]["grant_expires_at"].as_str()
    );
    let me = board
        .as_session(&person, Method::GET, "/v1/whoami")
        .send()
        .await
        .unwrap();
    assert_eq!(answer(me).await.1["actor"]["handle"], NEW);

    assert_eq!(board.endings(NEW), ["used"]);
    let people = operator::list_people(board.dir.path()).unwrap();
    let new = people.iter().find(|person| person.handle == NEW).unwrap();
    assert_eq!(new.invited_by[0].inviter, MIA);
    assert_eq!(new.invited_by[0].board, "ops");
    let log = format!(
        "{:?}",
        operator::security_log(board.dir.path(), None).unwrap()
    );
    assert!(log.contains("person_invite.created"), "{log}");
    assert!(log.contains(": used"), "{log}");

    session_of(board.sign_in("s-new", NEW).await).await;
}

async fn join(board: &TestBoard, code: String) -> String {
    let response = board
        .request(Method::POST, "/v1/join")
        .json(&json!({ "code": code }))
        .send()
        .await
        .unwrap();
    let (status, body) = answer(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    format!("Bearer {}", body["token"].as_str().unwrap())
}

#[tokio::test]
async fn only_a_whole_board_manager_in_a_browser_may_invite() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let person = |email: &str| {
        operator::create_person_invite(dir, email, &InviteOptions::default()).unwrap();
    };
    person("area@example.com");
    board.grant("ops", "build/", "area@example.com", "all");
    person("grouped@example.com");
    board.grant("web", "*", "people", "read,grant.manage");
    person("plain@example.com");
    board.grant("ops", "*", "plain@example.com", "read,post,create");
    for (email, at) in [
        ("area@example.com", "ops"),
        ("grouped@example.com", "web"),
        ("plain@example.com", "ops"),
    ] {
        let session = board.link_login(email).await;
        let (status, body) = board.invite(&session, at, ask(NEW)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{email}");
        assert_eq!(code(&body), codes::NO_AUTHORITY, "{email}: {body}");
    }

    let mia = board.link_login(MIA).await;
    let cli = board
        .as_session(&mia, Method::POST, "/v1/web/cli-invite")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    let cli =
        openboard_api::auth::Invite::decode(cli.json::<String>().await.unwrap().as_str()).unwrap();
    let cli = join(&board, cli.code).await;
    let agent = operator::create_invite(dir, "helper", &InviteOptions::default()).unwrap();
    let agent = join(&board, agent.invite.code).await;
    board.grant("ops", "*", "helper", "all");
    let minted = board
        .as_session(&mia, Method::POST, "/v1/tokens")
        .json(&json!({ "board": "ops", "can": ["*=read,post"], "profile": "worker" }))
        .send()
        .await
        .unwrap();
    let (status, minted) = answer(minted).await;
    assert!(status.is_success(), "{minted}");
    let minted = format!("Bearer {}", minted["token"].as_str().unwrap());
    for token in [cli, agent, minted] {
        let response = board
            .request(Method::POST, "/v1/boards/ops/person-invites")
            .header(header::AUTHORIZATION, &token)
            .json(&ask(MIA))
            .send()
            .await
            .unwrap();
        let (status, body) = answer(response).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(code(&body), codes::FORBIDDEN, "{body}");
    }
    assert_eq!(board.count("SELECT count(*) FROM person_invites"), 0);
}

#[tokio::test]
async fn every_address_that_cannot_be_invited_gets_one_answer() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let mia = board.link_login(MIA).await;
    operator::create_person_invite(dir, "known@example.com", &InviteOptions::default()).unwrap();
    operator::create_person_invite(dir, "gone@example.com", &InviteOptions::default()).unwrap();
    operator::revoke_principal(dir, "gone@example.com").unwrap();
    operator::create_person_invite(dir, "ada@example.com", &InviteOptions::default()).unwrap();
    operator::link_signin(dir, "ada@example.com", "corp", "ada.l@example.com").unwrap();
    board
        .db()
        .execute(
            "INSERT INTO signin_prelinks (issuer, account, person_key, created_ms)
             VALUES ('https://other.example/', '5', 'waiting@example.com', 0)",
            [],
        )
        .unwrap();

    let mut answers = Vec::new();
    for email in [
        MIA,
        "KNOWN@example.com",
        "gone@example.com",
        "ada.l@example.com",
        "waiting@example.com",
        "new@sub.example.com",
        "new@notexample.com",
        "new@example.com.other.test",
        "new@examp1e.com",
        "new@example.co",
        "a@b@example.com",
        "not an address",
    ] {
        let (status, body) = board.invite(&mia, "ops", ask(email)).await;
        assert_eq!(code(&body), codes::NOT_INVITABLE, "{email}: {body}");
        answers.push((status, body));
    }
    answers.dedup();
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0].0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn an_invite_gives_no_more_than_the_manager_holds_and_never_management() {
    let board = TestBoard::start().await;
    let mia = board.link_login(MIA).await;
    let lim = "lim@example.com";
    operator::create_person_invite(board.dir.path(), lim, &InviteOptions::default()).unwrap();
    board.grant("ops", "*", lim, "read,grant.manage");
    let lim = board.link_login(lim).await;

    let with = |verbs: &str| json!({ "email": NEW, "pattern": "*", "verbs": verbs });
    for (by, verbs, expected) in [
        (&mia, "read,grant.manage", codes::INVALID_GRANT),
        (&mia, "all", codes::INVALID_GRANT),
        (&mia, "none", codes::INVALID_GRANT),
        (&mia, "fly", codes::INVALID_GRANT),
        (&lim, "read,post", codes::NO_AUTHORITY),
    ] {
        let (_, body) = board.invite(by, "ops", with(verbs)).await;
        assert_eq!(code(&body), expected, "{verbs}: {body}");
    }
    let mut ended = ask(NEW);
    ended["expires_in_secs"] = json!(0);
    let (_, body) = board.invite(&mia, "ops", ended).await;
    assert_eq!(code(&body), codes::INVALID_GRANT, "{body}");
}

#[tokio::test]
async fn a_board_where_all_people_manage_cannot_invite() {
    let board = TestBoard::start().await;
    let mia = board.link_login(MIA).await;
    board.invited(&mia, "ops", NEW).await;
    board.grant("ops", "docs/", "people", "read,grant.manage");

    let (_, body) = board.invite(&mia, "ops", ask("other@example.com")).await;
    assert_eq!(code(&body), codes::INVITES_OFF, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("all people"));
    assert_eq!(board.listing(&mia, "ops").await.1["may_invite"], false);

    refused(board.sign_in("s", NEW).await).await;
    assert_eq!(board.endings(NEW), ["not_allowed"]);
    assert!(!board.has_person(NEW));
}

#[tokio::test]
async fn one_bad_invite_does_not_block_a_good_one() {
    let board = TestBoard::start().await;
    let mia = board.link_login(MIA).await;
    let wim = "wim@example.com";
    operator::create_person_invite(board.dir.path(), wim, &InviteOptions::default()).unwrap();
    board.grant("web", "*", wim, "all");
    let wim_session = board.link_login(wim).await;
    board.invited(&mia, "ops", NEW).await;
    board.invited(&wim_session, "web", NEW).await;
    board
        .db()
        .execute(
            "UPDATE grants SET expires_ms = 1 WHERE grantee =
                 (SELECT 'principal:' || id FROM principals WHERE handle = ?1)",
            [wim],
        )
        .unwrap();

    session_of(board.sign_in("s", NEW).await).await;
    assert_eq!(board.endings(NEW), ["used", "inviter_lost_access"]);
    let boards: Vec<String> = board
        .grants_of(NEW)
        .into_iter()
        .map(|grant| grant.0)
        .collect();
    assert_eq!(boards, ["ops"]);
}

#[tokio::test]
async fn an_invite_ends_with_its_inviter_and_does_not_come_back() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let ann = "ann@example.com";
    operator::create_person_invite(dir, ann, &InviteOptions::default()).unwrap();
    board.grant("web", "*", ann, "all");
    let mia = board.link_login(MIA).await;
    let ann_session = board.link_login(ann).await;

    board.invited(&mia, "ops", "a@example.com").await;
    board.ungrant_all("ops", MIA);
    assert_eq!(board.endings("a@example.com"), ["inviter_lost_access"]);
    board.grant("ops", "*", MIA, "all");
    refused(board.sign_in("a", "a@example.com").await).await;

    board.web_grant(&ann_session, "web", "people", "read").await;
    board.invited(&mia, "web", "b@example.com").await;
    board
        .db()
        .execute(
            "UPDATE grants SET expires_ms = 1 WHERE board_id =
                 (SELECT id FROM boards WHERE name = 'web')
               AND grantee = (SELECT 'principal:' || id FROM principals WHERE handle = ?1)",
            [MIA],
        )
        .unwrap();
    assert_eq!(board.endings("b@example.com"), ["open"]);
    let (_, listed) = board.listing(&ann_session, "web").await;
    assert_eq!(listed["invites"], json!([]));
    board.web_grant(&ann_session, "web", MIA, "all").await;
    assert_eq!(board.endings("b@example.com"), ["inviter_lost_access"]);
    refused(board.sign_in("b", "b@example.com").await).await;

    board.invited(&mia, "ops", "c@example.com").await;
    operator::revoke_principal_keeping_grants(dir, MIA).unwrap();
    assert_eq!(board.endings("c@example.com"), ["inviter_removed"]);
    refused(board.sign_in("c", "c@example.com").await).await;
}

#[tokio::test]
async fn an_invite_past_its_week_is_over() {
    let board = TestBoard::start().await;
    let mia = board.link_login(MIA).await;
    let id = board.invited(&mia, "ops", NEW).await;
    assert_eq!(
        board.count("SELECT expires_ms - created_ms FROM person_invites"),
        7 * 24 * 60 * 60 * 1000
    );
    board
        .db()
        .execute("UPDATE person_invites SET expires_ms = 1", [])
        .unwrap();
    assert_eq!(board.listing(&mia, "ops").await.1["invites"], json!([]));
    assert_eq!(board.cancel(&mia, "ops", &id).await, StatusCode::NOT_FOUND);
    refused(board.sign_in("s", NEW).await).await;
    assert_eq!(board.endings(NEW), ["expired"]);
    assert_eq!(board.count("SELECT ended_ms FROM person_invites"), 1);
}

#[tokio::test]
async fn a_board_manager_cancels_an_invite_of_their_board() {
    let board = TestBoard::start().await;
    let mia = board.link_login(MIA).await;
    let area = "area@example.com";
    operator::create_person_invite(board.dir.path(), area, &InviteOptions::default()).unwrap();
    board.grant("ops", "build/", area, "all");
    let area = board.link_login(area).await;
    let id = board.invited(&mia, "ops", NEW).await;

    let (status, listed) = board.listing(&area, "ops").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed, json!({ "may_invite": false, "invites": [] }));
    assert_eq!(board.cancel(&area, "ops", &id).await, StatusCode::FORBIDDEN);
    assert_eq!(board.cancel(&mia, "web", &id).await, StatusCode::NOT_FOUND);
    assert_eq!(
        board.cancel(&mia, "ops", "piv_0").await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(board.cancel(&mia, "ops", &id).await, StatusCode::NO_CONTENT);
    assert_eq!(board.cancel(&mia, "ops", &id).await, StatusCode::NOT_FOUND);
    refused(board.sign_in("s", NEW).await).await;
    assert_eq!(board.endings(NEW), ["cancelled"]);
    board.invited(&mia, "ops", NEW).await;
}

#[tokio::test]
async fn a_change_of_setting_or_provider_ends_what_no_longer_fits() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let mia = board.link_login(MIA).await;
    board.invited(&mia, "ops", "a@example.com").await;
    board.invited(&mia, "web", "b@example.com").await;

    let narrowed = change(None, None, Some(&["ops"]));
    let preview = operator::set_manager_invites(dir, &narrowed, false).unwrap();
    assert!(!preview.saved);
    assert_eq!(preview.inviters[0].people, [MIA]);
    let would_end: Vec<&str> = preview.ended.iter().map(|end| end.email.as_str()).collect();
    assert_eq!(would_end, ["b@example.com"]);
    assert_eq!(board.endings("b@example.com"), ["open"]);
    operator::set_manager_invites(dir, &narrowed, true).unwrap();
    assert_eq!(board.endings("a@example.com"), ["open"]);
    assert_eq!(board.endings("b@example.com"), ["setting_changed"]);
    let (_, body) = board.invite(&mia, "web", ask(NEW)).await;
    assert_eq!(code(&body), codes::INVITES_OFF, "{body}");

    operator::set_manager_invites(dir, &change(None, Some(&["other.test"]), None), true).unwrap();
    assert_eq!(board.endings("a@example.com"), ["setting_changed"]);

    board.turn_on(&["example.com"], &["ops"]);
    board.invited(&mia, "ops", "c@example.com").await;
    operator::set_manager_invites(dir, &change(Some("off"), None, None), false).unwrap();
    assert_eq!(operator::manager_invites(dir).unwrap(), None);
    assert_eq!(board.endings("c@example.com"), ["setting_changed"]);

    board.turn_on(&["example.com"], &["ops"]);
    board.invited(&mia, "ops", "d@example.com").await;
    operator::remove_signin_provider(dir, "corp").unwrap();
    assert_eq!(operator::manager_invites(dir).unwrap(), None);
    assert_eq!(board.endings("d@example.com"), ["setting_changed"]);

    let other = signer();
    operator::add_signin_provider(dir, &provider("corp", &issuer_of("else"), &other)).unwrap();
    assert_eq!(operator::manager_invites(dir).unwrap(), None);
    let (_, body) = board.invite(&mia, "ops", ask(NEW)).await;
    assert_eq!(code(&body), codes::INVITES_OFF, "{body}");
}

#[tokio::test]
async fn the_setting_takes_only_domains_boards_and_providers_that_exist() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    for bad in [
        change(None, Some(&["@example.com"]), None),
        change(None, Some(&["*.example.com"]), None),
        change(None, Some(&["any", "example.com"]), None),
        change(None, None, Some(&["nowhere"])),
    ] {
        assert!(
            matches!(
                operator::set_manager_invites(dir, &bad, true),
                Err(OperatorError::ManagerInvites(_))
            ),
            "{bad:?}"
        );
    }
    assert!(matches!(
        operator::set_manager_invites(dir, &change(Some("okta"), None, None), true),
        Err(OperatorError::NoSuchSignInProvider(_))
    ));
    board.grant("ops", "*", "people", "read");
    let report =
        operator::set_manager_invites(dir, &change(None, Some(&["ANY"]), None), false).unwrap();
    assert_eq!(report.setting.unwrap().domains, None);
    assert_eq!(report.people_grants[0].verbs, "read");
    assert_eq!(
        operator::manager_invites(dir).unwrap().unwrap().domains,
        Some(vec!["example.com".to_owned()])
    );
}

#[tokio::test]
async fn an_address_the_operator_takes_up_ends_its_invites() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let mia = board.link_login(MIA).await;

    board.invited(&mia, "ops", "a@example.com").await;
    operator::create_person_invite(dir, "a@example.com", &InviteOptions::default()).unwrap();
    assert_eq!(board.endings("a@example.com"), ["address_taken"]);
    session_of(board.sign_in("a", "a@example.com").await).await;
    assert!(board.grants_of("a@example.com").is_empty());

    board.invited(&mia, "ops", "b@example.com").await;
    operator::create_person_invite(dir, "bea@example.com", &InviteOptions::default()).unwrap();
    operator::link_signin(dir, "bea@example.com", "corp", "b@example.com").unwrap();
    assert_eq!(board.endings("b@example.com"), ["address_taken"]);

    board.invited(&mia, "ops", "c@example.com").await;
    board.invited(&mia, "web", "c@example.com").await;
    let revoked = operator::revoke_principal(dir, "C@example.com").unwrap();
    assert_eq!(revoked.ended_person_invites.len(), 2);
    assert_eq!(
        board.endings("c@example.com"),
        ["address_removed", "address_removed"]
    );
    refused(board.sign_in("c", "c@example.com").await).await;
    assert!(matches!(
        operator::revoke_principal(dir, "c@example.com"),
        Err(OperatorError::NoSuchPrincipal(_))
    ));
}

#[tokio::test]
async fn a_sign_in_takes_an_invite_only_for_a_new_account_at_the_chosen_provider() {
    let board = TestBoard::start().await;
    let other = signer();
    operator::add_signin_provider(
        board.dir.path(),
        &provider("side", &issuer_of("side"), &other),
    )
    .unwrap();
    session_of(board.sign_in("s-mia", MIA).await).await;
    let mia = board.link_login(MIA).await;
    board.invited(&mia, "ops", NEW).await;

    let uninvited = refused(board.sign_in("s-x", "x@example.com").await).await;
    let wrong_provider = refused(board.sign_in_at("side", &other, "s", NEW).await).await;
    assert_eq!(wrong_provider, uninvited);
    assert_eq!(board.endings(NEW), ["open"]);

    let renamed = session_of(board.sign_in("s-mia", NEW).await).await;
    let me = board
        .as_session(&renamed, Method::GET, "/v1/whoami")
        .send()
        .await
        .unwrap();
    assert_eq!(answer(me).await.1["actor"]["handle"], MIA);
    assert_eq!(board.endings(NEW), ["open"]);

    let (cookie, nonce) = board.challenge("corp").await;
    let first = assertion(&board.signer, "corp", &nonce, "s-mia", MIA);
    session_of(board.redeem(&cookie, &first).await).await;
    let replayed = assertion(&board.signer, "corp", &nonce, "s-new", NEW);
    refused(board.redeem(&cookie, &replayed).await).await;
    assert_eq!(board.endings(NEW), ["open"]);
    assert!(!board.has_person(NEW));
    assert!(board.grants_of(NEW).is_empty());

    session_of(board.sign_in("s-new", NEW).await).await;
}

#[tokio::test]
async fn making_a_private_channel_ends_the_invites_that_would_reach_into_it() {
    let board = TestBoard::start().await;
    let mia = board.link_login(MIA).await;
    let to =
        |email: &str, pattern: &str| json!({ "email": email, "pattern": pattern, "verbs": "read" });
    for (email, pattern) in [
        ("at@example.com", "hr/plans"),
        ("in@example.com", "hr/plans/next"),
        ("above@example.com", "hr/"),
        ("beside@example.com", "hr/plansx"),
    ] {
        let (status, body) = board.invite(&mia, "ops", to(email, pattern)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    let made = board
        .as_session(&mia, Method::POST, "/v1/boards/ops/channels")
        .json(&json!({ "path": "hr/plans", "private": true }))
        .send()
        .await
        .unwrap();
    let (status, body) = answer(made).await;
    assert!(status.is_success(), "{body}");
    for (email, ending) in [
        ("at@example.com", "private_channel"),
        ("in@example.com", "private_channel"),
        ("above@example.com", "open"),
        ("beside@example.com", "open"),
    ] {
        assert_eq!(board.endings(email), [ending], "{email}");
    }
}

#[tokio::test]
async fn invites_are_limited_by_address_board_and_server() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let names: Vec<String> = (0..11).map(|n| format!("b{n}")).collect();
    for name in &names {
        board.grant(name, "*", MIA, "all");
    }
    let listed: Vec<&str> = names.iter().map(String::as_str).collect();
    board.turn_on(&["example.com"], &listed);
    let mia = board.link_login(MIA).await;

    board.invited(&mia, "b0", NEW).await;
    let (_, body) = board.invite(&mia, "b0", ask(NEW)).await;
    assert_eq!(code(&body), codes::ALREADY_INVITED, "{body}");
    board.invited(&mia, "b1", NEW).await;

    for n in 0..19 {
        board
            .invited(&mia, "b0", &format!("p{n}@example.com"))
            .await;
    }
    let (_, body) = board.invite(&mia, "b0", ask("more@example.com")).await;
    assert_eq!(code(&body), codes::TOO_MANY_INVITES, "{body}");

    for n in 0..179 {
        let at = &names[1 + n % 10];
        board.invited(&mia, at, &format!("q{n}@example.com")).await;
    }
    let (_, body) = board.invite(&mia, "b10", ask("more@example.com")).await;
    assert_eq!(code(&body), codes::TOO_MANY_INVITES, "{body}");
    assert_eq!(operator::list_invites(dir).unwrap().len(), 200 + 1);
}

#[tokio::test]
async fn a_person_has_ten_tries_an_hour_over_all_boards() {
    let board =
        TestBoard::start_with(openboard_server::Limits::default().person_invite_tries_per_hour)
            .await;
    let mia = board.link_login(MIA).await;
    for n in 0..10 {
        let at = if n % 2 == 0 { "ops" } else { "web" };
        let (_, body) = board.invite(&mia, at, ask(MIA)).await;
        assert_eq!(code(&body), codes::NOT_INVITABLE, "{body}");
    }
    let (status, body) = board.invite(&mia, "ops", ask(NEW)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(code(&body), codes::RATE_LIMITED, "{body}");
}

#[tokio::test]
async fn revoking_a_person_lists_who_came_in_through_them() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let mia = board.link_login(MIA).await;
    board.invited(&mia, "ops", "one@example.com").await;
    let one = session_of(board.sign_in("one", "one@example.com").await).await;
    board.grant("web", "*", "one@example.com", "all");
    board.invited(&one, "web", "two@example.com").await;
    session_of(board.sign_in("two", "two@example.com").await).await;
    board.grant("ops", "docs/", "two@example.com", "read,grant.manage");

    let revoked = operator::revoke_principal(dir, MIA).unwrap();
    let came: Vec<String> = revoked
        .came_through
        .iter()
        .map(|came| {
            let manages: Vec<String> = came
                .manages
                .iter()
                .map(|at| format!("{} on {}", at.pattern, at.board))
                .collect();
            format!("{} by {:?}: {manages:?}", came.person, came.invited_by)
        })
        .collect();
    assert_eq!(
        came,
        [
            r#"one@example.com by ["mia@example.com"]: ["* on web"]"#,
            r#"two@example.com by ["one@example.com"]: ["docs/ on ops"]"#,
        ]
    );
}

#[tokio::test]
async fn upgrading_from_schema_14_adds_invites() {
    let mut board = TestBoard::start().await;
    board.stop().await;
    board
        .db()
        .execute_batch(
            "DROP TABLE person_invites; DROP TABLE signin_linked_addresses;
             DELETE FROM meta WHERE key = 'manager_invites';
             DROP INDEX tasks_by_not_before;
             ALTER TABLE tasks DROP COLUMN not_before_ms;
             ALTER TABLE tasks DROP COLUMN max_attempts;
             ALTER TABLE tasks DROP COLUMN attempts;
             PRAGMA user_version = 14;",
        )
        .unwrap();
    let dir = board.dir.path().to_path_buf();
    assert!(operator::list_invites(&dir).unwrap().len() == 1);
    operator::revoke_principal(&dir, MIA).unwrap();
    assert!(matches!(
        operator::manager_invites(&dir),
        Err(OperatorError::SignInNeedsStart)
    ));
    board.serve(100_000).await;
    assert_eq!(board.count("PRAGMA user_version"), 16);
    assert_eq!(operator::manager_invites(&dir).unwrap(), None);
    board.stop().await;
}

#[tokio::test]
async fn a_linked_address_stays_with_the_operator() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let ada = "ada@example.com";
    let linked = "ada.l@example.com";
    operator::create_person_invite(dir, ada, &InviteOptions::default()).unwrap();
    operator::link_signin(dir, ada, "corp", linked).unwrap();
    session_of(board.sign_in("s-ada", linked).await).await;
    assert_eq!(board.count("SELECT count(*) FROM signin_prelinks"), 0);
    let mia = board.link_login(MIA).await;
    let answered = || async {
        let (_, body) = board.invite(&mia, "ops", ask(linked)).await;
        assert_eq!(code(&body), codes::NOT_INVITABLE, "{body}");
    };
    answered().await;
    operator::unlink_signin(dir, ada, "corp").unwrap();
    answered().await;

    let side = signer();
    operator::add_signin_provider(dir, &provider("side", &issuer_of("side"), &side)).unwrap();
    operator::set_manager_invites(dir, &change(Some("side"), None, None), true).unwrap();
    operator::revoke_principal(dir, ada).unwrap();
    operator::remove_signin_provider(dir, "corp").unwrap();
    answered().await;
}

#[tokio::test]
async fn upgrading_keeps_the_addresses_of_waiting_links() {
    let mut board = TestBoard::start().await;
    let dir = board.dir.path().to_path_buf();
    operator::create_person_invite(&dir, "ada@example.com", &InviteOptions::default()).unwrap();
    operator::link_signin(&dir, "ada@example.com", "corp", "ada.l@example.com").unwrap();
    board.stop().await;
    board
        .db()
        .execute_batch(
            "DROP TABLE person_invites; DROP TABLE signin_linked_addresses;
             DROP INDEX tasks_by_not_before;
             ALTER TABLE tasks DROP COLUMN not_before_ms;
             ALTER TABLE tasks DROP COLUMN max_attempts;
             ALTER TABLE tasks DROP COLUMN attempts;
             PRAGMA user_version = 14;",
        )
        .unwrap();
    board.serve(100_000).await;
    operator::unlink_signin(&dir, "ada@example.com", "corp").unwrap();
    assert_eq!(
        board.count(
            "SELECT count(*) FROM signin_linked_addresses WHERE address = 'ada.l@example.com'"
        ),
        1
    );
}

#[tokio::test]
async fn an_invite_is_open_no_longer_than_the_access_it_gives() {
    let board = TestBoard::start().await;
    let mia = board.link_login(MIA).await;
    let mut brief = ask(NEW);
    brief["expires_in_secs"] = json!(3600);
    let (_, made) = board.invite(&mia, "ops", brief).await;
    assert_eq!(
        made["invite"]["expires_at"],
        made["invite"]["grant_expires_at"]
    );
    let mut long = ask("other@example.com");
    long["expires_in_secs"] = json!(30 * 24 * 60 * 60);
    board.invite(&mia, "ops", long).await;
    assert_eq!(
        board.count(
            "SELECT expires_ms - created_ms FROM person_invites
              WHERE email = 'other@example.com'"
        ),
        7 * 24 * 60 * 60 * 1000
    );
}

#[tokio::test]
async fn invites_of_a_lapsed_right_are_neither_listed_nor_counted() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    let wim = "wim@example.com";
    operator::create_person_invite(dir, wim, &InviteOptions::default()).unwrap();
    board.grant("web", "*", wim, "all");
    let wim_session = board.link_login(wim).await;
    let mia = board.link_login(MIA).await;
    board.invited(&wim_session, "web", "a@example.com").await;
    board
        .db()
        .execute(
            "UPDATE grants SET expires_ms = 1 WHERE grantee =
                 (SELECT 'principal:' || id FROM principals WHERE handle = ?1)",
            [wim],
        )
        .unwrap();
    let listed = operator::list_invites(dir).unwrap();
    assert!(listed.iter().all(|invite| invite.manager_invite.is_none()));
    assert_eq!(board.endings("a@example.com"), ["open"]);
    board.invited(&mia, "ops", NEW).await;
    assert_eq!(board.endings("a@example.com"), ["inviter_lost_access"]);
}

#[tokio::test]
async fn a_board_name_with_a_comma_can_be_named() {
    let board = TestBoard::start().await;
    let dir = board.dir.path();
    board.grant("a,b", "*", MIA, "all");
    let named = |values: &[&str]| {
        operator::set_manager_invites(dir, &change(None, None, Some(values)), false)
            .unwrap()
            .setting
            .unwrap()
            .boards
    };
    assert_eq!(named(&["a,b"]), ["a,b"]);
    let together =
        operator::set_manager_invites(dir, &change(None, None, Some(&["ops,web"])), false);
    assert!(matches!(together, Err(OperatorError::ManagerInvites(_))));
    assert_eq!(named(&["a,b", "ops"]), ["a,b", "ops"]);
}

#[tokio::test]
async fn no_provider_is_added_under_the_name_off() {
    let board = TestBoard::start().await;
    let added = operator::add_signin_provider(
        board.dir.path(),
        &provider("off", &issuer_of("off"), &signer()),
    );
    assert!(matches!(added, Err(OperatorError::SignIn(_))), "{added:?}");
}
