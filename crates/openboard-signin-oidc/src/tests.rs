use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response as Served};
use axum::routing::{get, post};
use axum::Router;
use base64::prelude::*;
use openboard_signin::{router, Config};
use reqwest::{Client, Response, Url};
use ring::digest::{digest, SHA256};
use ring::rand::SystemRandom;
use ring::signature::{
    EcdsaKeyPair, KeyPair, RsaKeyPair, RsaPublicKeyComponents, UnparsedPublicKey,
    ECDSA_P256_SHA256_FIXED_SIGNING, ECDSA_P384_SHA384_FIXED, ECDSA_P384_SHA384_FIXED_SIGNING,
    RSA_PKCS1_SHA256,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use crate::oidc::{Metadata, Oidc};
use crate::token::Claims;
use crate::{app, assemble, valid_provider_name};

const BOARD: &str = "https://board.example";
const HELPER: &str = "https://signin.example";
const NONCE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CLIENT_ID: &str = "example client";
const SECRET: &str = "test:value+/=";
const RSA_KEY: &[u8] = include_bytes!("fixtures/test-only-rsa2048.pk8.der");

/// Each value is merged over what the fake provider sends; null removes a field.
#[derive(Default)]
struct Scenario {
    es256: bool,
    discovery: Value,
    header: Value,
    claims: Value,
    userinfo: Value,
    jwks: Option<Value>,
    tamper: bool,
    token_redirects: bool,
}

struct Fake {
    issuer: String,
    base: String,
    callback_url: String,
    scenario: Mutex<Scenario>,
    // Challenge and nonce from the latest authorization request.
    started: Mutex<(String, String)>,
    ec: EcdsaKeyPair,
    rsa: RsaKeyPair,
    discoveries: AtomicUsize,
    exchanges: AtomicUsize,
    userinfos: AtomicUsize,
    followed: AtomicUsize,
    basic: Mutex<bool>,
}

fn merge(mut base: Value, patch: &Value) -> Value {
    for (key, value) in patch.as_object().into_iter().flatten() {
        if value.is_null() {
            base.as_object_mut().unwrap().remove(key);
        } else {
            base[key] = value.clone();
        }
    }
    base
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn b64(bytes: impl AsRef<[u8]>) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

impl Fake {
    fn rsa_jwk(&self) -> Value {
        let public = RsaPublicKeyComponents::<Vec<u8>>::from(self.rsa.public());
        json!({"kty": "RSA", "kid": "rsa", "use": "sig", "n": b64(public.n), "e": b64(public.e)})
    }

    fn ec_jwk(&self) -> Value {
        let point = self.ec.public_key().as_ref();
        json!({"kty": "EC", "crv": "P-256", "kid": "ec", "alg": "ES256",
               "x": b64(&point[1..33]), "y": b64(&point[33..])})
    }

    fn id_token(&self) -> String {
        let scenario = self.scenario.lock().unwrap();
        let (alg, kid) = if scenario.es256 {
            ("ES256", "ec")
        } else {
            ("RS256", "rsa")
        };
        let header = merge(json!({"alg": alg, "kid": kid}), &scenario.header);
        let claims = merge(
            json!({
                "iss": self.issuer,
                "aud": CLIENT_ID,
                "exp": now() + 300,
                "iat": now(),
                "nonce": self.started.lock().unwrap().1,
                "sub": "subject-1",
                "email": "invited@example.com",
                "email_verified": true,
                "preferred_username": "example-user",
            }),
            &scenario.claims,
        );
        let signed = format!("{}.{}", b64(header.to_string()), b64(claims.to_string()));
        let random = SystemRandom::new();
        let mut signature = if scenario.es256 {
            self.ec
                .sign(&random, signed.as_bytes())
                .unwrap()
                .as_ref()
                .to_vec()
        } else {
            let mut signature = vec![0; self.rsa.public().modulus_len()];
            self.rsa
                .sign(
                    &RSA_PKCS1_SHA256,
                    &random,
                    signed.as_bytes(),
                    &mut signature,
                )
                .unwrap();
            signature
        };
        if scenario.tamper {
            signature[10] ^= 1;
        }
        format!("{signed}.{}", b64(signature))
    }
}

async fn discovery(State(fake): State<Arc<Fake>>) -> String {
    fake.discoveries.fetch_add(1, Ordering::SeqCst);
    let base = &fake.base;
    merge(
        json!({
            "issuer": fake.issuer,
            "authorization_endpoint": format!("{base}/authorize?tenant=one"),
            "token_endpoint": format!("{base}/token"),
            "jwks_uri": format!("{base}/jwks"),
            "userinfo_endpoint": format!("{base}/userinfo"),
        }),
        &fake.scenario.lock().unwrap().discovery,
    )
    .to_string()
}

async fn exchange(State(fake): State<Arc<Fake>>, headers: HeaderMap, form: String) -> Served {
    fake.exchanges.fetch_add(1, Ordering::SeqCst);
    let fields: HashMap<_, _> = url::form_urlencoded::parse(form.as_bytes()).collect();
    assert_eq!(fields["grant_type"], "authorization_code");
    assert_eq!(fields["code"], "example-code");
    assert_eq!(fields["redirect_uri"], fake.callback_url);
    assert_eq!(
        b64(digest(&SHA256, fields["code_verifier"].as_bytes())),
        fake.started.lock().unwrap().0
    );
    let basic = headers.get(header::AUTHORIZATION);
    *fake.basic.lock().unwrap() = basic.is_some();
    if let Some(basic) = basic {
        let encoded = basic.to_str().unwrap().strip_prefix("Basic ").unwrap();
        assert_eq!(
            BASE64_STANDARD.decode(encoded).unwrap(),
            b"example+client:test%3Avalue%2B%2F%3D"
        );
        assert!(!fields.contains_key("client_secret"));
    } else {
        assert_eq!(fields["client_id"], CLIENT_ID);
        assert_eq!(fields["client_secret"], SECRET);
    }
    if fake.scenario.lock().unwrap().token_redirects {
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, format!("{}/target", fake.base))],
        )
            .into_response();
    }
    json!({"id_token": fake.id_token(), "access_token": "fake-value", "token_type": "Bearer"})
        .to_string()
        .into_response()
}

async fn jwks(State(fake): State<Arc<Fake>>) -> String {
    let replaced = fake.scenario.lock().unwrap().jwks.clone();
    replaced
        .unwrap_or_else(|| json!({"keys": [fake.rsa_jwk(), fake.ec_jwk()]}))
        .to_string()
}

async fn userinfo(State(fake): State<Arc<Fake>>, headers: HeaderMap) -> String {
    fake.userinfos.fetch_add(1, Ordering::SeqCst);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer fake-value");
    merge(
        json!({"sub": "subject-1", "email": "userinfo@example.com", "email_verified": true}),
        &fake.scenario.lock().unwrap().userinfo,
    )
    .to_string()
}

async fn serve(listener: TcpListener, app: Router) {
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
}

async fn listen() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    (listener, url)
}

fn signer() -> (EcdsaKeyPair, Vec<u8>) {
    let random = SystemRandom::new();
    let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &random).unwrap();
    let signer =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, der.as_ref(), &random).unwrap();
    let public_key = signer.public_key().as_ref().to_vec();
    (signer, public_key)
}

fn config(helper_url: &str, signer: EcdsaKeyPair) -> Config {
    Config {
        board_origin: BOARD.into(),
        helper_url: helper_url.into(),
        client_id: CLIENT_ID.into(),
        client_secret: SECRET.into(),
        signer,
    }
}

struct Fixture {
    fake: Arc<Fake>,
    helper: String,
    browser: Client,
    public_key: Vec<u8>,
}

impl Fixture {
    async fn new(scenario: Scenario) -> Self {
        Self::with_issuer("", scenario).await
    }

    async fn with_issuer(suffix: &str, scenario: Scenario) -> Self {
        let (listener, base) = listen().await;
        let issuer = format!("{base}{suffix}");
        Self::build(listener, base, issuer, "acme", HELPER, scenario).await
    }

    /// A fixture whose issuer is an HTTPS name, as the board requires, served
    /// by the local fake.
    async fn for_board(provider: &str, issuer: &str, helper_url: &str) -> Self {
        let (listener, base) = listen().await;
        let issuer = issuer.to_owned();
        Self::build(
            listener,
            base,
            issuer,
            provider,
            helper_url,
            Scenario::default(),
        )
        .await
    }

    async fn build(
        listener: TcpListener,
        base: String,
        issuer: String,
        provider: &str,
        helper_url: &str,
        scenario: Scenario,
    ) -> Self {
        let random = SystemRandom::new();
        let ec = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
        let ec = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, ec.as_ref(), &random)
            .unwrap();
        let fake = Arc::new(Fake {
            issuer: issuer.clone(),
            base: base.clone(),
            callback_url: format!("{helper_url}/callback"),
            scenario: Mutex::new(scenario),
            started: Mutex::default(),
            ec,
            rsa: RsaKeyPair::from_pkcs8(RSA_KEY).unwrap(),
            discoveries: AtomicUsize::new(0),
            exchanges: AtomicUsize::new(0),
            userinfos: AtomicUsize::new(0),
            followed: AtomicUsize::new(0),
            basic: Mutex::new(false),
        });
        let routes = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/token", post(exchange))
            .route("/jwks", get(jwks))
            .route("/userinfo", get(userinfo))
            .route(
                "/target",
                post(|State(fake): State<Arc<Fake>>| async move {
                    fake.followed.fetch_add(1, Ordering::SeqCst);
                }),
            )
            .with_state(fake.clone());
        serve(listener, routes).await;

        let (signer, public_key) = signer();
        let (listener, helper) = listen().await;
        let mut oidc = Oidc::new(issuer.clone(), CLIENT_ID.into(), SECRET.into(), true).unwrap();
        oidc.discover_at(Url::parse(&format!("{base}/.well-known/openid-configuration")).unwrap());
        let app = assemble(provider.into(), issuer, config(helper_url, signer), oidc).unwrap();
        serve(listener, router(app)).await;
        let browser = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        Self {
            fake,
            helper,
            browser,
            public_key,
        }
    }

    async fn request_start(&self) -> Response {
        self.browser
            .get(format!("{}/start?nonce={NONCE}", self.helper))
            .send()
            .await
            .unwrap()
    }

    async fn start(&self) -> (Url, String) {
        let response = self.request_start().await;
        self.started(response, "acme")
    }

    fn started(&self, response: Response, provider: &str) -> (Url, String) {
        let authorize = redirect(&response);
        assert_eq!(authorize.path(), "/authorize");
        let params: HashMap<_, _> = authorize.query_pairs().collect();
        assert_eq!(params["tenant"], "one");
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["client_id"], CLIENT_ID);
        assert_eq!(params["redirect_uri"], self.fake.callback_url);
        assert_eq!(params["scope"], "openid email profile");
        assert_eq!(params["code_challenge_method"], "S256");
        assert_ne!(params["nonce"], NONCE);
        assert_ne!(params["nonce"], params["state"]);
        *self.fake.started.lock().unwrap() = (
            params["code_challenge"].to_string(),
            params["nonce"].to_string(),
        );
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        let pair = cookie.split(';').next().unwrap();
        assert!(pair.starts_with(&format!("__Host-openboard-{provider}-flow=")));
        let mut callback = Url::parse(&format!("{}/callback", self.helper)).unwrap();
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

    async fn sign_in(&self) -> Response {
        let (callback, cookie) = self.start().await;
        self.callback(callback, &cookie).await
    }

    fn assertion(&self, response: &Response) -> Value {
        let join = redirect(response);
        assert_eq!(&join[..url::Position::AfterPath], format!("{BOARD}/join"));
        let assertion = join.fragment().unwrap().strip_prefix("assertion=").unwrap();
        let (payload, signature) = assertion.split_once('.').unwrap();
        UnparsedPublicKey::new(&ECDSA_P384_SHA384_FIXED, &self.public_key)
            .verify(
                payload.as_bytes(),
                &BASE64_URL_SAFE_NO_PAD.decode(signature).unwrap(),
            )
            .unwrap();
        serde_json::from_slice(&BASE64_URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap()
    }
}

fn redirect(response: &Response) -> Url {
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap()
}

async fn status_of(scenario: Scenario) -> StatusCode {
    let fixture = Fixture::new(scenario).await;
    let response = fixture.sign_in().await;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    response.status()
}

fn claims(claims: Value) -> Scenario {
    Scenario {
        claims,
        ..Scenario::default()
    }
}

fn keys(header: Value, jwks: impl FnOnce(&Fake) -> Vec<Value>, fake: &Fake) {
    let keys = jwks(fake);
    let mut scenario = fake.scenario.lock().unwrap();
    scenario.header = header;
    scenario.jwks = Some(json!({ "keys": keys }));
}

#[tokio::test]
async fn rs256_and_es256_sign_in() {
    for es256 in [false, true] {
        let fixture = Fixture::new(Scenario {
            es256,
            ..Scenario::default()
        })
        .await;
        let payload = fixture.assertion(&fixture.sign_in().await);
        assert_eq!(payload["provider"], "acme");
        assert_eq!(payload["iss"], fixture.fake.issuer);
        assert_eq!(payload["subject"], "subject-1");
        assert_eq!(payload["login"], "example-user");
        assert_eq!(payload["email"], "invited@example.com");
        assert_eq!(payload["aud"], BOARD);
        assert_eq!(payload["nonce"], NONCE);
        assert_eq!(
            payload["exp"].as_u64().unwrap() - payload["iat"].as_u64().unwrap(),
            60
        );
        assert_eq!(fixture.fake.userinfos.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn an_issuer_keeps_its_trailing_slash() {
    let fixture = Fixture::with_issuer("/", Scenario::default()).await;
    let payload = fixture.assertion(&fixture.sign_in().await);
    assert_eq!(payload["iss"], format!("{}/", fixture.fake.base));
}

#[tokio::test]
async fn a_thin_id_token_takes_email_and_verification_from_userinfo() {
    for patch in [
        json!({"email": null, "email_verified": null}),
        json!({"email_verified": null}),
        json!({"email": null}),
    ] {
        let fixture = Fixture::new(claims(patch)).await;
        let payload = fixture.assertion(&fixture.sign_in().await);
        assert_eq!(payload["email"], "userinfo@example.com");
        assert_eq!(fixture.fake.userinfos.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn the_login_falls_back_to_the_email() {
    let fixture = Fixture::new(claims(json!({"preferred_username": ""}))).await;
    let payload = fixture.assertion(&fixture.sign_in().await);
    assert_eq!(payload["login"], "invited@example.com");
}

#[tokio::test]
async fn userinfo_must_describe_the_same_subject_and_confirm_the_email() {
    let thin = json!({"email_verified": null});
    for (userinfo, status) in [
        (json!({"sub": "someone-else"}), StatusCode::BAD_GATEWAY),
        (json!({"email_verified": null}), StatusCode::FORBIDDEN),
        (json!({"email_verified": false}), StatusCode::FORBIDDEN),
        (json!({"email": null}), StatusCode::FORBIDDEN),
        (json!({"email_verified": "true"}), StatusCode::SEE_OTHER),
    ] {
        let scenario = Scenario {
            claims: thin.clone(),
            userinfo,
            ..Scenario::default()
        };
        assert_eq!(status_of(scenario).await, status);
    }
    let scenario = Scenario {
        claims: thin,
        discovery: json!({"userinfo_endpoint": null}),
        ..Scenario::default()
    };
    assert_eq!(status_of(scenario).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn only_a_verified_email_signs_in() {
    for (value, status) in [
        (json!("true"), StatusCode::SEE_OTHER),
        (json!(false), StatusCode::FORBIDDEN),
        (json!("false"), StatusCode::FORBIDDEN),
        (json!("yes"), StatusCode::FORBIDDEN),
        (json!(1), StatusCode::FORBIDDEN),
    ] {
        let fixture = Fixture::new(claims(json!({ "email_verified": value }))).await;
        assert_eq!(fixture.sign_in().await.status(), status);
        assert_eq!(fixture.fake.userinfos.load(Ordering::SeqCst), 0);
    }
    let fixture = Fixture::new(claims(json!({"email_verified": false, "email": null}))).await;
    assert_eq!(fixture.sign_in().await.status(), StatusCode::FORBIDDEN);
    assert_eq!(fixture.fake.userinfos.load(Ordering::SeqCst), 0);
    assert_eq!(
        status_of(claims(json!({"email_verified": null, "xms_edov": true}))).await,
        StatusCode::SEE_OTHER,
        "userinfo, not xms_edov, confirms the address here"
    );
}

#[tokio::test]
async fn xms_edov_counts_only_for_the_microsoft_host() {
    let metadata = Metadata::read(
        document("https://idp.example"),
        "https://idp.example",
        false,
    )
    .expect("valid metadata");
    let account = |issuer: &'static str, extra: Value| {
        let metadata = &metadata;
        async move {
            let oidc = Oidc::new(issuer.into(), "id".into(), "secret".into(), false).unwrap();
            let claims: Claims = serde_json::from_value(merge(
                json!({"iss": issuer, "aud": "id", "exp": 1, "iat": 1, "nonce": "n",
                       "sub": "s", "email": "invited@example.com"}),
                &extra,
            ))
            .unwrap();
            oidc.account(metadata, claims, None).await.is_ok()
        }
    };
    const ENTRA: &str = "https://login.microsoftonline.com/tenant/v2.0";
    for yes in [json!(true), json!(1), json!("1"), json!("true")] {
        assert!(account(ENTRA, json!({ "xms_edov": yes })).await);
        assert!(!account("https://idp.example", json!({ "xms_edov": yes })).await);
        assert!(
            !account(
                "https://login.microsoftonline.com.idp.example",
                json!({ "xms_edov": yes })
            )
            .await
        );
    }
    for no in [json!(false), json!(0), json!("false"), json!(null)] {
        assert!(!account(ENTRA, json!({ "xms_edov": no })).await);
    }
    assert!(!account(ENTRA, json!({"email_verified": true})).await);
    assert!(!account(ENTRA, json!({"xms_edov": true, "email_verified": false})).await);
}

#[tokio::test]
async fn wrong_claims_are_refused() {
    for patch in [
        json!({"iss": "https://other.example"}),
        json!({"aud": "another-client"}),
        json!({"aud": ["another-client"]}),
        json!({"aud": [CLIENT_ID, "another-client"]}),
        json!({"azp": "another-client"}),
        json!({"aud": [CLIENT_ID, "another-client"], "azp": "another-client"}),
        json!({"nonce": NONCE}),
        json!({"nonce": null}),
        json!({"exp": now() - 90}),
        json!({"iat": now() + 120}),
        json!({"sub": ""}),
        json!({"sub": "s".repeat(256)}),
        json!({"sub": "s\n"}),
    ] {
        assert_eq!(
            status_of(claims(patch.clone())).await,
            StatusCode::BAD_GATEWAY,
            "{patch}"
        );
    }
    for patch in [
        json!({"aud": [CLIENT_ID]}),
        json!({"aud": [CLIENT_ID, "another-client"], "azp": CLIENT_ID}),
        json!({"exp": now() - 30, "iat": now() + 30}),
    ] {
        assert_eq!(
            status_of(claims(patch.clone())).await,
            StatusCode::SEE_OTHER,
            "{patch}"
        );
    }
}

#[tokio::test]
async fn unaccepted_headers_and_signatures_are_refused() {
    for header in [
        json!({"alg": "none"}),
        json!({"alg": "HS256"}),
        json!({"alg": null}),
        json!({"crit": ["exp"]}),
        json!({"kid": "unknown"}),
        json!({"kid": "ec"}),
    ] {
        let scenario = Scenario {
            header: header.clone(),
            ..Scenario::default()
        };
        assert_eq!(
            status_of(scenario).await,
            StatusCode::BAD_GATEWAY,
            "{header}"
        );
    }
    for es256 in [false, true] {
        let scenario = Scenario {
            es256,
            tamper: true,
            ..Scenario::default()
        };
        assert_eq!(status_of(scenario).await, StatusCode::BAD_GATEWAY);
    }
}

#[tokio::test]
async fn the_signing_key_must_be_unambiguous_and_fit() {
    type Keys = fn(&Fake) -> Vec<Value>;
    let cases: [(Value, Keys, StatusCode); 7] = [
        (
            json!({"kid": null}),
            |fake| vec![fake.rsa_jwk(), fake.ec_jwk()],
            StatusCode::SEE_OTHER,
        ),
        (
            json!({"kid": null}),
            |fake| {
                vec![
                    fake.rsa_jwk(),
                    merge(fake.rsa_jwk(), &json!({"kid": "two"})),
                ]
            },
            StatusCode::BAD_GATEWAY,
        ),
        (
            json!({}),
            |fake| vec![merge(fake.ec_jwk(), &json!({"kid": "rsa", "alg": null}))],
            StatusCode::BAD_GATEWAY,
        ),
        (
            json!({}),
            |fake| vec![merge(fake.rsa_jwk(), &json!({"use": "enc"}))],
            StatusCode::BAD_GATEWAY,
        ),
        (
            json!({}),
            |fake| vec![merge(fake.rsa_jwk(), &json!({"alg": "RS512"}))],
            StatusCode::BAD_GATEWAY,
        ),
        (
            json!({}),
            |fake| vec![json!({"kty": 7}), fake.rsa_jwk()],
            StatusCode::SEE_OTHER,
        ),
        (json!({}), |_| vec![], StatusCode::BAD_GATEWAY),
    ];
    for (header, jwks, status) in cases {
        let fixture = Fixture::new(Scenario::default()).await;
        keys(header, jwks, &fixture.fake);
        assert_eq!(fixture.sign_in().await.status(), status);
    }
}

#[tokio::test]
async fn a_flow_is_bound_to_its_browser_and_spent_once() {
    let fixture = Fixture::new(Scenario::default()).await;
    let (callback, cookie) = fixture.start().await;
    let other = format!("__Host-openboard-acme-flow={}", "A".repeat(43));
    let response = fixture.callback(callback.clone(), &other).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(fixture.fake.exchanges.load(Ordering::SeqCst), 0);
    redirect(&fixture.callback(callback.clone(), &cookie).await);
    let response = fixture.callback(callback, &cookie).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(fixture.fake.exchanges.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_callback_issuer_is_checked() {
    for (required, iss, status) in [
        (false, None, StatusCode::SEE_OTHER),
        (
            false,
            Some("https://other.example"),
            StatusCode::BAD_REQUEST,
        ),
        (true, None, StatusCode::BAD_REQUEST),
        (true, Some("https://other.example"), StatusCode::BAD_REQUEST),
        (true, Some("ours"), StatusCode::SEE_OTHER),
    ] {
        let fixture = Fixture::new(Scenario {
            discovery: json!({"authorization_response_iss_parameter_supported": required}),
            ..Scenario::default()
        })
        .await;
        let (mut callback, cookie) = fixture.start().await;
        if let Some(iss) = iss {
            let iss = iss.replace("ours", &fixture.fake.issuer);
            callback.query_pairs_mut().append_pair("iss", &iss);
        }
        assert_eq!(fixture.callback(callback, &cookie).await.status(), status);
        let exchanged = usize::from(status == StatusCode::SEE_OTHER);
        assert_eq!(fixture.fake.exchanges.load(Ordering::SeqCst), exchanged);
    }
}

#[tokio::test]
async fn the_client_authentication_method_follows_discovery() {
    for (methods, basic) in [
        (Value::Null, true),
        (json!(["client_secret_post", "client_secret_basic"]), true),
        (json!(["private_key_jwt"]), true),
        (json!(["client_secret_post"]), false),
    ] {
        let fixture = Fixture::new(Scenario {
            discovery: json!({ "token_endpoint_auth_methods_supported": methods }),
            ..Scenario::default()
        })
        .await;
        redirect(&fixture.sign_in().await);
        assert_eq!(*fixture.fake.basic.lock().unwrap(), basic);
    }
}

#[tokio::test]
async fn discovery_is_cached_and_so_is_its_failure() {
    let fixture = Fixture::new(Scenario::default()).await;
    fixture.start().await;
    fixture.start().await;
    assert_eq!(fixture.fake.discoveries.load(Ordering::SeqCst), 1);

    let fixture = Fixture::new(Scenario {
        discovery: json!({"issuer": "https://other.example"}),
        ..Scenario::default()
    })
    .await;
    for _ in 0..2 {
        let response = fixture.request_start().await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
    }
    assert_eq!(fixture.fake.discoveries.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let fixture = Fixture::new(Scenario {
        token_redirects: true,
        ..Scenario::default()
    })
    .await;
    assert_eq!(fixture.sign_in().await.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(fixture.fake.followed.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_oversized_answer_is_refused() {
    let padding = "a".repeat(256 * 1024);
    let fixture = Fixture::new(Scenario {
        discovery: json!({ "padding": padding.clone() }),
        ..Scenario::default()
    })
    .await;
    let response = fixture.request_start().await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);

    let fixture = Fixture::new(Scenario::default()).await;
    fixture.fake.scenario.lock().unwrap().jwks =
        Some(json!({"keys": [fixture.fake.rsa_jwk()], "padding": padding}));
    assert_eq!(fixture.sign_in().await.status(), StatusCode::BAD_GATEWAY);
}

fn document(base: &str) -> Value {
    json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "jwks_uri": format!("{base}/jwks"),
        "userinfo_endpoint": format!("{base}/userinfo"),
    })
}

#[test]
fn production_refuses_http() {
    let secure = "https://idp.example";
    assert!(Metadata::read(document(secure), secure, false).is_some());
    for field in [
        "authorization_endpoint",
        "token_endpoint",
        "jwks_uri",
        "userinfo_endpoint",
    ] {
        let mut patch = json!({});
        patch[field] = json!("http://idp.example/endpoint");
        assert!(Metadata::read(merge(document(secure), &patch), secure, false).is_none());
    }
    for issuer in [
        "http://idp.example",
        "https://user@idp.example",
        "https://idp.example?x=1",
        "https://idp.example#x",
        "https://github.com",
        "https://github.com/",
    ] {
        assert!(app(
            "acme".into(),
            issuer.into(),
            config(HELPER, signer().0),
            false
        )
        .is_err());
    }
    assert!(app(
        "acme".into(),
        secure.into(),
        config(HELPER, signer().0),
        false
    )
    .is_ok());
}

#[test]
fn provider_names_follow_the_boards_rule() {
    for name in ["acme", "a", "acme-2"] {
        assert!(valid_provider_name(name));
    }
    let long = "a".repeat(33);
    for name in ["", "github", "Acme", "2acme", "-a", "a_b", "a;b", &long] {
        assert!(!valid_provider_name(name));
    }
}

/// Runs the whole flow between a board and the helper, and returns the
/// board's answer to the assertion.
async fn redeem_at_a_board(
    helper_url: &str,
    board_issuer: &str,
    helper_provider: &str,
) -> (StatusCode, Value) {
    use openboard_server::{operator, CERT_FILE_NAME};

    let fixture = Fixture::for_board(helper_provider, "https://acme.id.example/", helper_url).await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = openboard_server::Config::new(dir.path());
    config.port = 0;
    config.network = true;
    config.public_url = Some(BOARD.into());
    let server = openboard_server::bind(config).await.unwrap();
    operator::add_signin_provider(
        dir.path(),
        &operator::NewSignInProvider {
            name: "acme".into(),
            issuer: Some(board_issuer.into()),
            helper_url: helper_url.into(),
            public_key: b64(&fixture.public_key),
            label: None,
            session_ttl_secs: None,
        },
    )
    .unwrap();
    operator::create_person_invite(
        dir.path(),
        "invited@example.com",
        &operator::InviteOptions::default(),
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
    tokio::spawn(server.run(std::future::pending()));
    let board_post = |path| {
        browser
            .post(format!("{address}{path}"))
            .header(header::HOST, "board.example")
            .header(header::ORIGIN, BOARD)
    };

    let start = board_post("/v1/web/signin")
        .json(&json!({ "provider": "acme" }))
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
    let nonce = location["url"]
        .as_str()
        .unwrap()
        .strip_prefix(&format!("{helper_url}/start?nonce="))
        .unwrap()
        .to_owned();
    let response = fixture
        .browser
        .get(format!("{}/start?nonce={nonce}", fixture.helper))
        .send()
        .await
        .unwrap();
    let (callback, helper_cookie) = fixture.started(response, helper_provider);
    let join = redirect(&fixture.callback(callback, &helper_cookie).await);
    let assertion = join.fragment().unwrap().strip_prefix("assertion=").unwrap();
    let answer = board_post("/v1/web/signin/redeem")
        .header(header::COOKIE, board_cookie)
        .json(&json!({ "assertion": assertion }))
        .send()
        .await
        .unwrap();
    (answer.status(), answer.json().await.unwrap())
}

#[tokio::test]
async fn the_board_accepts_the_helpers_assertion() {
    for helper_url in [HELPER, "https://board.example/auth/acme"] {
        let (status, session) =
            redeem_at_a_board(helper_url, "https://acme.id.example/", "acme").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(session["actor"]["handle"], "invited@example.com");
    }
}

#[tokio::test]
async fn the_board_refuses_a_helper_configured_for_something_else() {
    for (board_issuer, helper_provider) in [
        ("https://acme.id.example/", "other"),
        ("https://other.id.example/", "acme"),
        ("https://acme.id.example", "acme"),
    ] {
        let (status, _) = redeem_at_a_board(HELPER, board_issuer, helper_provider).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{board_issuer} {helper_provider}"
        );
    }
}

#[tokio::test]
async fn a_long_username_is_cut_to_fit_the_board() {
    let fixture = Fixture::new(claims(json!({"preferred_username": "é".repeat(5000)}))).await;
    let payload = fixture.assertion(&fixture.sign_in().await);
    assert_eq!(payload["login"], "é".repeat(320));
}
