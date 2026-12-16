//! The helper exchanges GitHub OAuth credentials for a short-lived, board-bound
//! assertion. Only the assertion goes back to the browser.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::prelude::*;
use reqwest::{Client, Url};
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P384_SHA384_FIXED_SIGNING};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::net::TcpListener;

#[cfg(test)]
mod tests;

const COOKIE: &str = "__Host-openboard-github-flow";
const FLOW_AGE: u64 = 300;
const MAX_PENDING: usize = 1024;
const ASSERTION_AGE: u64 = 60;

type Failure = (StatusCode, &'static str);
const BAD_START: Failure = (StatusCode::BAD_REQUEST, "Missing or invalid sign-in nonce.");
const BAD_CALLBACK: Failure = (
    StatusCode::BAD_REQUEST,
    "Invalid or expired GitHub sign-in. Start again from Openboard.",
);
const GITHUB_FAILED: Failure = (
    StatusCode::BAD_GATEWAY,
    "Could not complete GitHub sign-in.",
);
const HELPER_FAILED: Failure = (StatusCode::INTERNAL_SERVER_ERROR, "Sign-in helper failed.");

struct Config {
    board_origin: String,
    helper_url: String,
    client_id: String,
    client_secret: String,
    signer: EcdsaKeyPair,
}

fn required(name: &'static str) -> Result<String, &'static str> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or(name)
}

impl Config {
    fn from_env() -> Result<Self, &'static str> {
        Ok(Self {
            board_origin: required("OPENBOARD_GITHUB_BOARD_ORIGIN")?,
            helper_url: required("OPENBOARD_GITHUB_HELPER_URL")?,
            client_id: required("OPENBOARD_GITHUB_CLIENT_ID")?,
            client_secret: required("OPENBOARD_GITHUB_CLIENT_SECRET")?,
            signer: signing_key()?,
        })
    }
}

fn signing_key() -> Result<EcdsaKeyPair, &'static str> {
    const KEY: &str = "OPENBOARD_GITHUB_SIGNING_KEY_FILE";
    let der = std::fs::read(required(KEY)?).map_err(|_| "cannot read the GitHub signing key")?;
    EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &der, &SystemRandom::new())
        .map_err(|_| "the GitHub signing key must be a P-384 PKCS#8 DER key")
}

fn https_origin(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (url.scheme() == "https" && url.origin().ascii_serialization() == value).then_some(url)
}

struct Github {
    authorize: Url,
    exchange: Url,
    user: Url,
    emails: Url,
}

impl Github {
    fn new(oauth: &Url, api: &Url) -> Self {
        let mut emails = api.join("/user/emails").expect("valid GitHub API URL");
        emails.query_pairs_mut().append_pair("per_page", "100");
        Self {
            authorize: oauth
                .join("/login/oauth/authorize")
                .expect("valid GitHub OAuth URL"),
            exchange: oauth
                .join("/login/oauth/access_token")
                .expect("valid GitHub OAuth URL"),
            user: api.join("/user").expect("valid GitHub API URL"),
            emails,
        }
    }

    fn production() -> Self {
        Self::new(
            &Url::parse("https://github.com").expect("valid GitHub OAuth origin"),
            &Url::parse("https://api.github.com").expect("valid GitHub API origin"),
        )
    }
}

struct Pending {
    started: Instant,
    nonce: String,
    verifier: String,
}

struct App {
    audience: String,
    join: Url,
    callback: Url,
    client_id: String,
    client_secret: String,
    signer: EcdsaKeyPair,
    github: Github,
    client: Client,
    // Keys are independent, random OAuth state and browser cookie values.
    pending: Mutex<HashMap<(String, String), Pending>>,
}

impl App {
    fn new(config: Config, github: Github) -> Result<Self, &'static str> {
        let join = https_origin(&config.board_origin)
            .ok_or("OPENBOARD_GITHUB_BOARD_ORIGIN must be a canonical HTTPS origin")?
            .join("/join")
            .expect("valid board join URL");
        let helper_url = Url::parse(&config.helper_url)
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .ok_or("OPENBOARD_GITHUB_HELPER_URL must be an HTTPS URL without credentials, query or fragment")?;
        let callback = Url::parse(&format!(
            "{}/callback",
            helper_url.as_str().trim_end_matches('/')
        ))
        .expect("valid helper callback URL");
        // Deprecated for lacking post-quantum key exchange; see `provider` in
        // the server's tls.rs.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .user_agent(concat!(
                "openboard-signin-github/",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .map_err(|_| "could not initialize the GitHub HTTP client")?;
        Ok(Self {
            audience: config.board_origin,
            join,
            callback,
            client_id: config.client_id,
            client_secret: config.client_secret,
            signer: config.signer,
            github,
            client,
            pending: Mutex::new(HashMap::new()),
        })
    }
}

fn router(app: App) -> Router {
    Router::new()
        .route("/start", get(start))
        .route("/callback", get(callback))
        .layer(middleware::from_fn(browser_headers))
        .with_state(Arc::new(app))
}

async fn browser_headers(request: Request, next: Next) -> Response {
    // Axum otherwise runs GET handlers for HEAD, which must not start or spend a flow.
    let mut response = if request.method() == Method::HEAD {
        StatusCode::METHOD_NOT_ALLOWED.into_response()
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

fn random_secret(random: &SystemRandom) -> Result<String, Failure> {
    let mut bytes = [0; 32];
    random.fill(&mut bytes).map_err(|_| HELPER_FAILED)?;
    Ok(BASE64_URL_SAFE_NO_PAD.encode(bytes))
}

fn redirect(url: &Url) -> Response {
    let mut location = HeaderValue::from_str(url.as_str()).expect("URL is a valid header");
    location.set_sensitive(true);
    let mut response = StatusCode::SEE_OTHER.into_response();
    response.headers_mut().insert(header::LOCATION, location);
    response
}

fn set_flow_cookie(mut response: Response, value: &str) -> Response {
    let mut cookie = HeaderValue::from_str(&format!(
        "{COOKIE}={value}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age={FLOW_AGE}"
    ))
    .expect("valid cookie header");
    cookie.set_sensitive(true);
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
}

fn browser_cookie(headers: &HeaderMap) -> Option<&str> {
    let mut found = None;
    for raw in headers.get_all(header::COOKIE) {
        for pair in raw.to_str().ok()?.split(';') {
            if let Some((COOKIE, value)) = pair.trim().split_once('=') {
                if found.is_some() || value.len() != 43 {
                    return None;
                }
                found = Some(value);
            }
        }
    }
    found
}

#[derive(Deserialize)]
struct StartQuery {
    nonce: String,
}

async fn start(
    State(app): State<Arc<App>>,
    query: Result<Query<StartQuery>, QueryRejection>,
) -> Result<Response, Failure> {
    let Query(StartQuery { nonce }) = query.map_err(|_| BAD_START)?;
    if nonce.len() != 64
        || !nonce
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(BAD_START);
    }

    let random = SystemRandom::new();
    let state = random_secret(&random)?;
    let cookie = random_secret(&random)?;
    let verifier = random_secret(&random)?;
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()));
    let mut authorize = app.github.authorize.clone();
    authorize.query_pairs_mut().extend_pairs([
        ("client_id", app.client_id.as_str()),
        ("redirect_uri", app.callback.as_str()),
        ("scope", "user:email"),
        ("allow_signup", "false"),
        ("state", &state),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
    ]);

    let now = Instant::now();
    let mut flows = app.pending.lock().expect("flow lock");
    flows.retain(|_, flow| now.saturating_duration_since(flow.started).as_secs() < FLOW_AGE);
    if flows.len() >= MAX_PENDING {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Too many pending sign-ins. Try again later.",
        ));
    }
    flows.insert(
        (state, cookie.clone()),
        Pending {
            started: now,
            nonce,
            verifier,
        },
    );
    Ok(set_flow_cookie(redirect(&authorize), &cookie))
}

#[derive(Deserialize)]
struct CallbackQuery {
    state: String,
    code: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    query: Result<Query<CallbackQuery>, QueryRejection>,
) -> Result<Response, Failure> {
    let Query(query) = query.map_err(|_| BAD_CALLBACK)?;
    let cookie = browser_cookie(&headers).ok_or(BAD_CALLBACK)?;
    if query.state.len() != 43 {
        return Err(BAD_CALLBACK);
    }
    // Spend the flow before making any outbound request, including on OAuth errors.
    let flow = app
        .pending
        .lock()
        .expect("flow lock")
        .remove(&(query.state, cookie.to_owned()))
        .ok_or(BAD_CALLBACK)?;
    match query.code {
        Some(code)
            if flow.started.elapsed().as_secs() < FLOW_AGE
                && query.error.is_none()
                && !code.is_empty()
                && code.len() <= 1024 =>
        {
            finish(&app, flow, &code).await
        }
        _ => Err(BAD_CALLBACK),
    }
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    token_type: String,
}

#[derive(Deserialize)]
struct User {
    id: u64,
    login: String,
}

#[derive(Deserialize)]
struct Email {
    email: String,
    primary: bool,
    verified: bool,
}

async fn github_json<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T, Failure> {
    let response = request.send().await.map_err(|_| GITHUB_FAILED)?;
    // In particular, a redirect is not a valid response and is never followed.
    if !response.status().is_success() {
        return Err(GITHUB_FAILED);
    }
    response.json().await.map_err(|_| GITHUB_FAILED)
}

async fn finish(app: &App, flow: Pending, code: &str) -> Result<Response, Failure> {
    let token: Token = github_json(
        app.client
            .post(app.github.exchange.clone())
            .header(header::ACCEPT, "application/json")
            .form(&[
                ("client_id", app.client_id.as_str()),
                ("client_secret", &app.client_secret),
                ("code", code),
                ("redirect_uri", app.callback.as_str()),
                ("code_verifier", &flow.verifier),
            ]),
    )
    .await?;
    if token.access_token.is_empty() || !token.token_type.eq_ignore_ascii_case("bearer") {
        return Err(GITHUB_FAILED);
    }
    let api = |url: &Url| {
        app.client
            .get(url.clone())
            .header(header::ACCEPT, "application/vnd.github+json")
            .bearer_auth(&token.access_token)
    };
    let user: User = github_json(api(&app.github.user)).await?;
    let emails: Vec<Email> = github_json(api(&app.github.emails)).await?;
    let email = emails
        .iter()
        .find(|entry| entry.primary && entry.verified && !entry.email.trim().is_empty())
        .ok_or((
            StatusCode::FORBIDDEN,
            "GitHub did not provide a verified primary email.",
        ))?;
    if user.id == 0 || user.login.trim().is_empty() {
        return Err(GITHUB_FAILED);
    }
    let iat = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| HELPER_FAILED)?
        .as_secs();
    let assertion = Assertion {
        provider: "github",
        subject: user.id.to_string(),
        login: &user.login,
        email: &email.email,
        aud: &app.audience,
        nonce: &flow.nonce,
        iat,
        exp: iat + ASSERTION_AGE,
    }
    .sign(&app.signer)?;
    let mut join = app.join.clone();
    join.set_fragment(Some(&format!("assertion={assertion}")));
    Ok(redirect(&join))
}

#[derive(Serialize)]
struct Assertion<'a> {
    provider: &'static str,
    subject: String,
    login: &'a str,
    email: &'a str,
    aud: &'a str,
    nonce: &'a str,
    iat: u64,
    exp: u64,
}

impl Assertion<'_> {
    fn sign(&self, key: &EcdsaKeyPair) -> Result<String, Failure> {
        let payload = serde_json::to_vec(self).map_err(|_| HELPER_FAILED)?;
        let encoded = BASE64_URL_SAFE_NO_PAD.encode(payload);
        let signature = key
            .sign(&SystemRandom::new(), encoded.as_bytes())
            .map_err(|_| HELPER_FAILED)?;
        Ok(format!(
            "{encoded}.{}",
            BASE64_URL_SAFE_NO_PAD.encode(signature)
        ))
    }
}

async fn run() -> Result<(), &'static str> {
    let address = match std::env::var("OPENBOARD_GITHUB_LISTEN") {
        Ok(value) => value
            .parse::<SocketAddr>()
            .ok()
            .filter(|addr| addr.ip().is_loopback())
            .ok_or("OPENBOARD_GITHUB_LISTEN must be a loopback address with a port")?,
        Err(std::env::VarError::NotPresent) => SocketAddr::from(([127, 0, 0, 1], 7879)),
        Err(std::env::VarError::NotUnicode(_)) => return Err("invalid OPENBOARD_GITHUB_LISTEN"),
    };
    let app = App::new(Config::from_env()?, Github::production())?;
    let listener = TcpListener::bind(address)
        .await
        .map_err(|_| "could not bind the helper listener")?;
    axum::serve(listener, router(app))
        .await
        .map_err(|_| "helper server failed")
}

#[tokio::main]
async fn main() -> ExitCode {
    let result = match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [] => run().await,
        [flag] if flag == "--print-public-key" => signing_key().map(|key| {
            println!(
                "{}",
                BASE64_URL_SAFE_NO_PAD.encode(key.public_key().as_ref())
            );
        }),
        _ => Err("usage: openboard-signin-github [--print-public-key]"),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // Configuration names and static errors only, never request or provider data.
            eprintln!("openboard-signin-github: {message}");
            ExitCode::FAILURE
        }
    }
}
