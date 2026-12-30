use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::http::{header, StatusCode};
use openboard_signin::{
    fetch_json, http_client, Account, Callback, Failure, Flow, Provider, HELPER_FAILED,
};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::token::{self, Claims, Expected, Jwks};

const METADATA_AGE: Duration = Duration::from_secs(3600);
const FAILURE_AGE: Duration = Duration::from_secs(10);
const ENTRA_HOST: &str = "login.microsoftonline.com";

const FAILED: Failure = (
    StatusCode::BAD_GATEWAY,
    "Could not complete company sign-in.",
);
const UNVERIFIED: Failure = (
    StatusCode::FORBIDDEN,
    "Your company sign-in did not confirm an email address.",
);
const WRONG_ISSUER: Failure = (
    StatusCode::BAD_REQUEST,
    "Invalid or expired company sign-in. Start again from Openboard.",
);

fn failed(step: &'static str) -> Failure {
    eprintln!("openboard-signin-oidc: provider failure: {step}");
    FAILED
}

pub fn allowed_scheme(url: &Url, allow_http: bool) -> bool {
    url.scheme() == "https" || (allow_http && url.scheme() == "http")
}

#[derive(Deserialize)]
struct Document {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    userinfo_endpoint: Option<String>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

pub struct Metadata {
    authorization: Url,
    token: Url,
    jwks: Url,
    userinfo: Option<Url>,
    secret_in_body: bool,
    iss_required: bool,
}

impl Metadata {
    pub fn read(document: Value, issuer: &str, allow_http: bool) -> Option<Self> {
        let document: Document = serde_json::from_value(document).ok()?;
        if document.issuer != issuer {
            return None;
        }
        let endpoint = |value: &str| {
            Url::parse(value)
                .ok()
                .filter(|url| allowed_scheme(url, allow_http))
        };
        let userinfo = match &document.userinfo_endpoint {
            Some(value) => Some(endpoint(value)?),
            None => None,
        };
        let secret_in_body =
            document
                .token_endpoint_auth_methods_supported
                .is_some_and(|methods| {
                    let has = |name| methods.iter().any(|method| method == name);
                    !has("client_secret_basic") && has("client_secret_post")
                });
        Some(Self {
            authorization: endpoint(&document.authorization_endpoint)?,
            token: endpoint(&document.token_endpoint)?,
            jwks: endpoint(&document.jwks_uri)?,
            userinfo,
            secret_in_body,
            iss_required: document.authorization_response_iss_parameter_supported,
        })
    }
}

#[derive(Deserialize)]
struct Tokens {
    id_token: String,
    access_token: Option<String>,
}

#[derive(Deserialize)]
struct Userinfo {
    sub: String,
    email: Option<String>,
    email_verified: Option<Value>,
    preferred_username: Option<String>,
}

type Cached = (Instant, Option<Arc<Metadata>>);

pub struct Oidc {
    issuer: String,
    discovery: Url,
    entra: bool,
    client_id: String,
    client_secret: String,
    allow_http: bool,
    client: Client,
    metadata: Mutex<Option<Cached>>,
}

impl Oidc {
    pub fn new(
        issuer: String,
        client_id: String,
        client_secret: String,
        allow_http: bool,
    ) -> Result<Self, String> {
        let base = issuer.strip_suffix('/').unwrap_or(&issuer);
        let discovery = Url::parse(&format!("{base}/.well-known/openid-configuration"))
            .map_err(|_| "invalid OIDC issuer")?;
        let entra = discovery.host_str() == Some(ENTRA_HOST);
        let client = http_client(concat!("openboard-signin-oidc/", env!("CARGO_PKG_VERSION")))
            .ok_or("could not initialize the OIDC HTTP client")?;
        Ok(Self {
            issuer,
            discovery,
            entra,
            client_id,
            client_secret,
            allow_http,
            client,
            metadata: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub fn discover_at(&mut self, discovery: Url) {
        self.discovery = discovery;
    }

    // The lock is held across the fetch so that /start cannot flood the provider.
    async fn metadata(&self) -> Result<Arc<Metadata>, Failure> {
        let mut cached = self.metadata.lock().await;
        if let Some((at, metadata)) = cached.as_ref() {
            let age = if metadata.is_some() {
                METADATA_AGE
            } else {
                FAILURE_AGE
            };
            if at.elapsed() < age {
                return metadata.clone().ok_or(FAILED);
            }
        }
        let metadata = fetch_json(self.client.get(self.discovery.clone()))
            .await
            .and_then(|document| Metadata::read(document, &self.issuer, self.allow_http))
            .map(Arc::new);
        *cached = Some((Instant::now(), metadata.clone()));
        metadata.ok_or_else(|| failed("discovery"))
    }

    async fn exchange(
        &self,
        metadata: &Metadata,
        flow: &Flow,
        code: &str,
    ) -> Result<Tokens, Failure> {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &flow.redirect_uri),
            ("code_verifier", &flow.verifier),
        ];
        let mut request = self
            .client
            .post(metadata.token.clone())
            .header(header::ACCEPT, "application/json");
        if metadata.secret_in_body {
            form.push(("client_id", &self.client_id));
            form.push(("client_secret", &self.client_secret));
        } else {
            let encode = |value: &str| -> String {
                url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
            };
            request =
                request.basic_auth(encode(&self.client_id), Some(encode(&self.client_secret)));
        }
        fetch_json(request.form(&form))
            .await
            .ok_or_else(|| failed("token exchange"))
    }

    pub(crate) async fn account(
        &self,
        metadata: &Metadata,
        claims: Claims,
        access_token: Option<&str>,
    ) -> Result<Account, Failure> {
        let verdict = if self.entra {
            &claims.xms_edov
        } else {
            &claims.email_verified
        };
        if is_false(&claims.email_verified) || is_false(verdict) {
            return Err(UNVERIFIED);
        }
        let mut login = claims.preferred_username;
        let email = if self.entra || (claims.email.is_some() && verdict.is_some()) {
            let verified = is_true(verdict) || (self.entra && is_one(verdict));
            claims.email.filter(|_| verified)
        } else {
            let (Some(endpoint), Some(access_token)) = (&metadata.userinfo, access_token) else {
                return Err(UNVERIFIED);
            };
            let info: Userinfo = fetch_json(
                self.client
                    .get(endpoint.clone())
                    .header(header::ACCEPT, "application/json")
                    .bearer_auth(access_token),
            )
            .await
            .ok_or_else(|| failed("userinfo"))?;
            if info.sub != claims.sub {
                return Err(failed("userinfo subject"));
            }
            login = login
                .filter(|name| !name.trim().is_empty())
                .or(info.preferred_username);
            info.email.filter(|_| is_true(&info.email_verified))
        };
        let email = email
            .filter(|email| !email.trim().is_empty())
            .ok_or(UNVERIFIED)?;
        Ok(Account {
            subject: claims.sub,
            login: login
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| email.clone()),
            email,
        })
    }
}

fn is_true(claim: &Option<Value>) -> bool {
    match claim {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => value == "true",
        _ => false,
    }
}

fn is_one(claim: &Option<Value>) -> bool {
    match claim {
        Some(Value::String(value)) => value == "1",
        Some(Value::Number(value)) => value.as_u64() == Some(1),
        _ => false,
    }
}

fn is_false(claim: &Option<Value>) -> bool {
    match claim {
        Some(Value::Bool(value)) => !value,
        Some(Value::String(value)) => value == "false" || value == "0",
        Some(Value::Number(value)) => value.as_u64() == Some(0),
        _ => false,
    }
}

impl Provider for Oidc {
    async fn authorize(&self, flow: &Flow) -> Result<Url, Failure> {
        let mut authorize = self.metadata().await?.authorization.clone();
        authorize.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", &self.client_id),
            ("redirect_uri", &flow.redirect_uri),
            ("scope", "openid email profile"),
            ("state", &flow.state),
            ("code_challenge_method", "S256"),
            ("code_challenge", &flow.challenge),
            ("nonce", &flow.nonce),
        ]);
        Ok(authorize)
    }

    async fn identify(&self, flow: &Flow, callback: &Callback) -> Result<Account, Failure> {
        if callback.iss.as_ref().is_some_and(|iss| *iss != self.issuer) {
            return Err(WRONG_ISSUER);
        }
        let metadata = self.metadata().await?;
        if metadata.iss_required && callback.iss.is_none() {
            return Err(WRONG_ISSUER);
        }
        let tokens = self.exchange(&metadata, flow, &callback.code).await?;
        let keys: Jwks = fetch_json(self.client.get(metadata.jwks.clone()))
            .await
            .ok_or_else(|| failed("signing keys"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| HELPER_FAILED)?
            .as_secs();
        let expected = Expected {
            issuer: &self.issuer,
            client_id: &self.client_id,
            nonce: &flow.nonce,
            now,
        };
        let claims = token::verify(&tokens.id_token, &keys, &expected).map_err(failed)?;
        self.account(&metadata, claims, tokens.access_token.as_deref())
            .await
    }
}
