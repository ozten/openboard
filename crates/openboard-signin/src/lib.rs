//! The parts of a sign-in helper that do not depend on the identity provider.

use std::collections::HashMap;
use std::future::Future;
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

const FLOW_AGE: u64 = 300;
const MAX_PENDING: usize = 1024;
const ASSERTION_AGE: u64 = 60;
const MAX_BODY: usize = 256 * 1024;
// Keeps the assertion within the board's request body limit.
const MAX_LOGIN_CHARS: usize = 320;

pub type Failure = (StatusCode, &'static str);
pub const HELPER_FAILED: Failure = (StatusCode::INTERNAL_SERVER_ERROR, "Sign-in helper failed.");
const BAD_START: Failure = (StatusCode::BAD_REQUEST, "Missing or invalid sign-in nonce.");

pub trait Provider: Send + Sync + 'static {
    fn authorize(&self, flow: &Flow) -> impl Future<Output = Result<Url, Failure>> + Send;
    fn identify(
        &self,
        flow: &Flow,
        callback: &Callback,
    ) -> impl Future<Output = Result<Account, Failure>> + Send;
}

pub struct Flow {
    pub state: String,
    /// Binds the provider's answer to this flow; the board never sees it.
    pub nonce: String,
    pub verifier: String,
    pub challenge: String,
    pub redirect_uri: Arc<str>,
    board_nonce: String,
}

pub struct Callback {
    pub code: String,
    pub iss: Option<String>,
}

pub struct Account {
    pub subject: String,
    pub login: String,
    pub email: String,
}

#[derive(Clone, Copy)]
pub struct Env {
    pub prefix: &'static str,
    pub label: &'static str,
}

impl Env {
    pub fn name(&self, key: &str) -> String {
        format!("{}_{key}", self.prefix)
    }

    pub fn required(&self, key: &str) -> Result<String, String> {
        let name = self.name(key);
        std::env::var(&name)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or(name)
    }

    fn signing_key(&self) -> Result<EcdsaKeyPair, String> {
        let label = self.label;
        let der = std::fs::read(self.required("SIGNING_KEY_FILE")?)
            .map_err(|_| format!("cannot read the {label} signing key"))?;
        EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &der, &SystemRandom::new())
            .map_err(|_| format!("the {label} signing key must be a P-384 PKCS#8 DER key"))
    }

    fn listen(&self, port: u16) -> Result<SocketAddr, String> {
        let name = self.name("LISTEN");
        match std::env::var(&name) {
            Ok(value) => value
                .parse::<SocketAddr>()
                .ok()
                .filter(|addr| addr.ip().is_loopback())
                .ok_or_else(|| format!("{name} must be a loopback address with a port")),
            Err(std::env::VarError::NotPresent) => Ok(SocketAddr::from(([127, 0, 0, 1], port))),
            Err(std::env::VarError::NotUnicode(_)) => Err(format!("invalid {name}")),
        }
    }
}

pub struct Config {
    pub board_origin: String,
    pub helper_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub signer: EcdsaKeyPair,
}

impl Config {
    pub fn from_env(env: &Env) -> Result<Self, String> {
        Ok(Self {
            board_origin: env.required("BOARD_ORIGIN")?,
            helper_url: env.required("HELPER_URL")?,
            client_id: env.required("CLIENT_ID")?,
            client_secret: env.required("CLIENT_SECRET")?,
            signer: env.signing_key()?,
        })
    }
}

pub struct Site {
    pub cookie: String,
    pub provider: String,
    pub issuer: Option<String>,
    pub bad_callback: &'static str,
    pub max_code: usize,
}

struct Pending {
    started: Instant,
    flow: Flow,
}

pub struct App<P> {
    site: Site,
    audience: String,
    join: Url,
    redirect_uri: Arc<str>,
    signer: EcdsaKeyPair,
    provider: P,
    // Keys are independent, random OAuth state and browser cookie values.
    pending: Mutex<HashMap<(String, String), Pending>>,
}

impl<P: Provider> App<P> {
    pub fn new(
        env: &Env,
        site: Site,
        board_origin: String,
        helper_url: &str,
        signer: EcdsaKeyPair,
        provider: P,
    ) -> Result<Self, String> {
        let join = https_origin(&board_origin)
            .ok_or_else(|| {
                format!(
                    "{} must be a canonical HTTPS origin",
                    env.name("BOARD_ORIGIN")
                )
            })?
            .join("/join")
            .expect("valid board join URL");
        let helper_url = Url::parse(helper_url)
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .ok_or_else(|| {
                format!(
                    "{} must be an HTTPS URL without credentials, query or fragment",
                    env.name("HELPER_URL")
                )
            })?;
        let redirect_uri = Url::parse(&format!(
            "{}/callback",
            helper_url.as_str().trim_end_matches('/')
        ))
        .expect("valid helper callback URL");
        Ok(Self {
            site,
            audience: board_origin,
            join,
            redirect_uri: redirect_uri.as_str().into(),
            signer,
            provider,
            pending: Mutex::new(HashMap::new()),
        })
    }
}

fn https_origin(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (url.scheme() == "https" && url.origin().ascii_serialization() == value).then_some(url)
}

pub fn http_client(user_agent: &str) -> Option<Client> {
    // Deprecated for lacking post-quantum key exchange; see `provider` in
    // the server's tls.rs.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .user_agent(user_agent)
        .build()
        .ok()
}

/// A redirect is not a success, and is never followed.
pub async fn fetch_json<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Option<T> {
    let mut response = request.send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_BODY {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

pub fn router<P: Provider>(app: App<P>) -> Router {
    Router::new()
        .route("/start", get(start::<P>))
        .route("/callback", get(callback::<P>))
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

fn set_flow_cookie(mut response: Response, name: &str, value: &str) -> Response {
    let mut cookie = HeaderValue::from_str(&format!(
        "{name}={value}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age={FLOW_AGE}"
    ))
    .expect("valid cookie header");
    cookie.set_sensitive(true);
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
}

fn browser_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut found = None;
    for raw in headers.get_all(header::COOKIE) {
        for pair in raw.to_str().ok()?.split(';') {
            match pair.trim().split_once('=') {
                Some((key, value)) if key == name => {
                    if found.is_some() || value.len() != 43 {
                        return None;
                    }
                    found = Some(value);
                }
                _ => {}
            }
        }
    }
    found
}

#[derive(Deserialize)]
struct StartQuery {
    nonce: String,
}

async fn start<P: Provider>(
    State(app): State<Arc<App<P>>>,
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
    let cookie = random_secret(&random)?;
    let verifier = random_secret(&random)?;
    let flow = Flow {
        state: random_secret(&random)?,
        nonce: random_secret(&random)?,
        challenge: BASE64_URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes())),
        verifier,
        redirect_uri: app.redirect_uri.clone(),
        board_nonce: nonce,
    };
    let authorize = app.provider.authorize(&flow).await?;

    let now = Instant::now();
    let mut flows = app.pending.lock().expect("flow lock");
    flows.retain(|_, pending| now.saturating_duration_since(pending.started).as_secs() < FLOW_AGE);
    if flows.len() >= MAX_PENDING {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Too many pending sign-ins. Try again later.",
        ));
    }
    flows.insert(
        (flow.state.clone(), cookie.clone()),
        Pending { started: now, flow },
    );
    Ok(set_flow_cookie(
        redirect(&authorize),
        &app.site.cookie,
        &cookie,
    ))
}

#[derive(Deserialize)]
struct CallbackQuery {
    state: String,
    code: Option<String>,
    error: Option<String>,
    iss: Option<String>,
}

async fn callback<P: Provider>(
    State(app): State<Arc<App<P>>>,
    headers: HeaderMap,
    query: Result<Query<CallbackQuery>, QueryRejection>,
) -> Result<Response, Failure> {
    let bad = (StatusCode::BAD_REQUEST, app.site.bad_callback);
    let Query(query) = query.map_err(|_| bad)?;
    let cookie = browser_cookie(&headers, &app.site.cookie).ok_or(bad)?;
    if query.state.len() != 43 {
        return Err(bad);
    }
    // Spend the flow before making any outbound request, including on OAuth errors.
    let pending = app
        .pending
        .lock()
        .expect("flow lock")
        .remove(&(query.state, cookie.to_owned()))
        .ok_or(bad)?;
    match query.code {
        Some(code)
            if pending.started.elapsed().as_secs() < FLOW_AGE
                && query.error.is_none()
                && !code.is_empty()
                && code.len() <= app.site.max_code =>
        {
            let callback = Callback {
                code,
                iss: query.iss,
            };
            finish(&app, pending.flow, callback).await
        }
        _ => Err(bad),
    }
}

async fn finish<P: Provider>(
    app: &App<P>,
    flow: Flow,
    callback: Callback,
) -> Result<Response, Failure> {
    let account = app.provider.identify(&flow, &callback).await?;
    let iat = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| HELPER_FAILED)?
        .as_secs();
    let assertion = Assertion {
        provider: &app.site.provider,
        subject: &account.subject,
        login: truncated(&account.login, MAX_LOGIN_CHARS),
        email: &account.email,
        aud: &app.audience,
        nonce: &flow.board_nonce,
        iat,
        exp: iat + ASSERTION_AGE,
        iss: app.site.issuer.as_deref(),
    }
    .sign(&app.signer)?;
    let mut join = app.join.clone();
    join.set_fragment(Some(&format!("assertion={assertion}")));
    Ok(redirect(&join))
}

fn truncated(value: &str, chars: usize) -> &str {
    value
        .char_indices()
        .nth(chars)
        .map_or(value, |(end, _)| &value[..end])
}

#[derive(Serialize)]
struct Assertion<'a> {
    provider: &'a str,
    subject: &'a str,
    login: &'a str,
    email: &'a str,
    aud: &'a str,
    nonce: &'a str,
    iat: u64,
    exp: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    iss: Option<&'a str>,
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

pub struct Helper {
    pub program: &'static str,
    pub env: Env,
    pub port: u16,
}

async fn serve<P: Provider>(
    helper: &Helper,
    build: impl FnOnce(&Env) -> Result<App<P>, String>,
) -> Result<(), String> {
    let address = helper.env.listen(helper.port)?;
    let app = build(&helper.env)?;
    let listener = TcpListener::bind(address)
        .await
        .map_err(|_| "could not bind the helper listener")?;
    axum::serve(listener, router(app))
        .await
        .map_err(|_| "helper server failed".into())
}

pub async fn main<P: Provider>(
    helper: Helper,
    build: impl FnOnce(&Env) -> Result<App<P>, String>,
) -> ExitCode {
    let result = match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [] => serve(&helper, build).await,
        [flag] if flag == "--print-public-key" => helper.env.signing_key().map(|key| {
            println!(
                "{}",
                BASE64_URL_SAFE_NO_PAD.encode(key.public_key().as_ref())
            );
        }),
        _ => Err(format!("usage: {} [--print-public-key]", helper.program)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // Configuration names and static errors only, never request or provider data.
            eprintln!("{}: {message}", helper.program);
            ExitCode::FAILURE
        }
    }
}
