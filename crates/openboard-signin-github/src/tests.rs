use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::Router;
use base64::prelude::*;
use reqwest::{Client, Response, Url};
use ring::digest::{digest, SHA256};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P384_SHA384_FIXED_SIGNING};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use openboard_signin::{router, Config};

use super::{app, Github};

const BOARD: &str = "https://board.example";
const HELPER: &str = "https://signin.example";
const NONCE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
struct FakeGithub {
    callback_url: String,
    challenge: Mutex<String>,
    exchanges: AtomicUsize,
}

async fn exchange(State(fake): State<Arc<FakeGithub>>, form: String) -> String {
    fake.exchanges.fetch_add(1, Ordering::SeqCst);
    let fields: HashMap<_, _> = url::form_urlencoded::parse(form.as_bytes()).collect();
    assert_eq!(fields["code"], "example-code");
    assert_eq!(fields["client_id"], "example-client");
    assert!(fields["client_secret"] == "test-value");
    assert_eq!(fields["redirect_uri"], fake.callback_url);
    let challenge =
        BASE64_URL_SAFE_NO_PAD.encode(digest(&SHA256, fields["code_verifier"].as_bytes()));
    assert_eq!(challenge, *fake.challenge.lock().unwrap());
    r#"{"access_token":"fake-value","token_type":"bearer"}"#.into()
}

fn check_github_request(headers: &HeaderMap) {
    assert!(headers[header::AUTHORIZATION] == "Bearer fake-value");
    assert_eq!(headers[header::ACCEPT], "application/vnd.github+json");
    assert!(headers.contains_key(header::USER_AGENT));
}

async fn serve(app: Router) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

struct Fixture {
    fake: Arc<FakeGithub>,
    github: Url,
    helper: Url,
    browser: Client,
    public_key: Vec<u8>,
}

impl Fixture {
    async fn new(emails: &'static str) -> Self {
        Self::with_exchange(HELPER, emails, post(exchange)).await
    }

    async fn with_exchange(
        helper_url: &str,
        emails: &'static str,
        exchange_route: axum::routing::MethodRouter<Arc<FakeGithub>>,
    ) -> Self {
        let fake = Arc::new(FakeGithub {
            callback_url: format!("{helper_url}/callback"),
            challenge: Mutex::new(String::new()),
            exchanges: AtomicUsize::new(0),
        });
        let github = serve(
            Router::new()
                .route("/login/oauth/access_token", exchange_route)
                .route(
                    "/user",
                    get(|headers: HeaderMap| async move {
                        check_github_request(&headers);
                        r#"{"id":9007199254740993,"login":"example-user"}"#
                    }),
                )
                .route(
                    "/user/emails",
                    get(move |headers: HeaderMap| async move {
                        check_github_request(&headers);
                        emails
                    }),
                )
                .with_state(fake.clone()),
        )
        .await;
        let random = SystemRandom::new();
        let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &random).unwrap();
        let signer =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, der.as_ref(), &random)
                .unwrap();
        let public_key = signer.public_key().as_ref().to_vec();
        let helper = serve(router(
            app(
                Config {
                    board_origin: BOARD.into(),
                    helper_url: helper_url.into(),
                    client_id: "example-client".into(),
                    client_secret: "test-value".into(),
                    signer,
                },
                Github::new(&github, &github),
            )
            .unwrap(),
        ))
        .await;
        let browser = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        Self {
            fake,
            github,
            helper,
            browser,
            public_key,
        }
    }

    async fn start(&self) -> (Url, String) {
        self.start_with_nonce(NONCE).await
    }

    async fn start_with_nonce(&self, nonce: &str) -> (Url, String) {
        let mut start = self.helper.join("/start").unwrap();
        start.query_pairs_mut().extend_pairs([
            ("nonce", nonce),
            ("redirect_uri", "https://ignored.example"),
        ]);
        let result = self.browser.get(start).send().await.unwrap();
        let authorize = redirect(&result);
        assert_eq!(authorize.origin(), self.github.origin());
        assert_eq!(authorize.path(), "/login/oauth/authorize");
        let params: HashMap<_, _> = authorize.query_pairs().collect();
        assert_eq!(params["client_id"], "example-client");
        assert_eq!(params["redirect_uri"], self.fake.callback_url);
        assert_eq!(params["scope"], "user:email");
        assert_eq!(params["code_challenge_method"], "S256");
        let challenge = &params["code_challenge"];
        assert_eq!(
            BASE64_URL_SAFE_NO_PAD
                .decode(challenge.as_bytes())
                .unwrap()
                .len(),
            32
        );
        *self.fake.challenge.lock().unwrap() = challenge.to_string();
        let cookie = result.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.starts_with("__Host-"));
        for attribute in ["Secure", "HttpOnly", "SameSite=Lax", "Path=/"] {
            assert!(cookie.split("; ").any(|part| part == attribute));
        }
        let pair = cookie.split(';').next().unwrap();
        assert!(!pair.contains(params["state"].as_ref()));
        let mut callback = self.helper.join("/callback").unwrap();
        callback
            .query_pairs_mut()
            .append_pair("state", &params["state"])
            .append_pair("code", "example-code");
        (callback, pair.to_owned())
    }

    async fn callback(&self, url: Url, cookie: &str) -> Response {
        self.browser
            .get(url)
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap()
    }
}

fn uncached(response: &Response) {
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
}

fn redirect(response: &Response) -> Url {
    uncached(response);
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap()
}

#[tokio::test]
async fn only_the_starting_browser_can_redeem_a_callback_once() {
    let fixture = Fixture::new(
        r#"[
            {"email":"not-primary@example.com","primary":false,"verified":true},
            {"email":"invited@example.com","primary":true,"verified":true}
        ]"#,
    )
    .await;
    let (callback, cookie) = fixture.start().await;

    let (name, value) = cookie.split_once('=').unwrap();
    let wrong_cookie = format!("{name}={}", mutate_secret(value));
    let mut wrong_state = callback.clone();
    let state = callback
        .query_pairs()
        .find(|(key, _)| key == "state")
        .unwrap()
        .1;
    wrong_state
        .query_pairs_mut()
        .clear()
        .append_pair("code", "example-code")
        .append_pair("state", &mutate_secret(&state));
    for (url, browser) in [
        (callback.clone(), wrong_cookie.as_str()),
        (wrong_state, cookie.as_str()),
    ] {
        assert_eq!(
            fixture.callback(url, browser).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(fixture.fake.exchanges.load(Ordering::SeqCst), 0);

    let response = fixture.callback(callback.clone(), &cookie).await;
    let join = redirect(&response);
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    assert_eq!(&join[..url::Position::BeforePath], BOARD);
    assert_eq!(join.path(), "/join");
    assert!(join.query().is_none());
    let assertion = join.fragment().unwrap().strip_prefix("assertion=").unwrap();
    let (encoded, _) = assertion.split_once('.').unwrap();
    let payload: Value =
        serde_json::from_slice(&BASE64_URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap();
    assert_eq!(payload["subject"], "9007199254740993");
    assert_eq!(payload["email"], "invited@example.com");

    assert_eq!(
        fixture.callback(callback, &cookie).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(fixture.fake.exchanges.load(Ordering::SeqCst), 1);
}

fn mutate_secret(value: &str) -> String {
    let replacement = if value.starts_with('A') { "B" } else { "A" };
    format!("{replacement}{}", &value[1..])
}

#[tokio::test]
async fn the_board_accepts_the_helpers_assertion() {
    for helper_url in [HELPER, "https://board.example/auth/github"] {
        sign_in_through_the_helper(helper_url).await;
    }
}

async fn sign_in_through_the_helper(helper_url: &str) {
    use openboard_server::{operator, CERT_FILE_NAME};

    let fixture = Fixture::with_exchange(
        helper_url,
        r#"[{"email":"invited@example.com","primary":true,"verified":true}]"#,
        post(exchange),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = openboard_server::Config::new(dir.path());
    config.port = 0;
    config.network = true;
    config.public_url = Some(BOARD.into());
    let server = openboard_server::bind(config).await.unwrap();
    operator::add_signin_provider(
        dir.path(),
        &operator::NewSignInProvider {
            name: "github".into(),
            issuer: None,
            helper_url: helper_url.into(),
            public_key: BASE64_URL_SAFE_NO_PAD.encode(&fixture.public_key),
            label: None,
            session_ttl_secs: None,
        },
    )
    .unwrap();
    let address = format!("https://{}", server.local_addr());
    let certificate =
        reqwest::Certificate::from_pem(&std::fs::read(dir.path().join(CERT_FILE_NAME)).unwrap())
            .unwrap();
    let browser = Client::builder()
        .no_proxy()
        .tls_certs_only([certificate])
        .build()
        .unwrap();
    operator::create_person_invite(
        dir.path(),
        "invited@example.com",
        &operator::InviteOptions::default(),
    )
    .unwrap();
    tokio::spawn(server.run(std::future::pending()));
    let board_post = |path| {
        browser
            .post(format!("{address}{path}"))
            .header(header::HOST, "board.example")
            .header(header::ORIGIN, BOARD)
    };
    let start = board_post("/v1/web/signin")
        .json(&json!({ "provider": "github" }))
        .send()
        .await
        .unwrap();
    let board_cookie = start.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let location: Value = start.json().await.unwrap();
    let start_url = location["url"].as_str().unwrap();
    let nonce = start_url
        .strip_prefix(&format!("{helper_url}/start?nonce="))
        .unwrap();
    let (callback, helper_cookie) = fixture.start_with_nonce(nonce).await;
    let result = fixture.callback(callback, &helper_cookie).await;
    let join = redirect(&result);
    let assertion = join.fragment().unwrap().strip_prefix("assertion=").unwrap();
    let signed_in = board_post("/v1/web/signin/redeem")
        .header(header::COOKIE, board_cookie)
        .json(&json!({ "assertion": assertion }))
        .send()
        .await
        .unwrap();
    assert_eq!(signed_in.status(), StatusCode::OK);
    let session: Value = signed_in.json().await.unwrap();
    assert_eq!(session["actor"]["handle"], "invited@example.com");
}

#[tokio::test]
async fn an_unverified_primary_and_verified_secondary_do_not_authorize_sign_in() {
    let fixture = Fixture::new(
        r#"[
            {"email":"secondary@example.com","primary":false,"verified":true},
            {"email":"unverified@example.com","primary":true,"verified":false}
        ]"#,
    )
    .await;
    let (callback, cookie) = fixture.start().await;
    let response = fixture.callback(callback, &cookie).await;
    uncached(&response);
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!response.headers().contains_key(header::LOCATION));
    assert_eq!(fixture.fake.exchanges.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_token_exchange_does_not_follow_redirects() {
    let followed = Arc::new(AtomicUsize::new(0));
    let listener = followed.clone();
    let other = serve(Router::new().route(
        "/target",
        post(move || async move {
            listener.fetch_add(1, Ordering::SeqCst);
            StatusCode::NO_CONTENT
        }),
    ))
    .await
    .join("/target")
    .unwrap();
    let fixture = Fixture::with_exchange(
        HELPER,
        "[]",
        post(move || async move {
            (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, other.to_string())],
            )
        }),
    )
    .await;
    let (callback, cookie) = fixture.start().await;
    let response = fixture.callback(callback, &cookie).await;
    uncached(&response);
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(!response.headers().contains_key(header::LOCATION));
    assert_eq!(followed.load(Ordering::SeqCst), 0);
}
