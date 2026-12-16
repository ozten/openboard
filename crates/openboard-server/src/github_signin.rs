//! GitHub sign-in assertions, verified without contacting GitHub.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::signature::{UnparsedPublicKey, ECDSA_P384_SHA384_FIXED};
use serde::Deserialize;
use url::Url;

use crate::identity::{constant_time_eq, sha256_hex};
use crate::names::{handle_key, validate_email};

/// The issuer GitHub accounts are recorded under. It comes from here and not
/// from the assertion: a helper speaks only for the provider it is set up for.
pub(crate) const ISSUER: &str = "https://github.com";
const ASSERTION_LIFETIME: i64 = 60;
pub(crate) const CHALLENGE_LIFETIME: i64 = 600;
pub(crate) const SESSION_LIFETIME_MS: i64 = 86_400_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    helper_url: String,
    public_key: String,
    #[serde(default)]
    prelinks: BTreeMap<String, String>,
}

pub(crate) struct GithubSignIn {
    pub helper_url: String,
    pub audience: String,
    public_key: [u8; 97],
    pub prelinks: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claims {
    provider: String,
    subject: String,
    login: String,
    email: String,
    aud: String,
    nonce: String,
    iat: i64,
    exp: i64,
}

pub(crate) struct VerifiedSignIn {
    pub subject: String,
    pub email_handle: Option<String>,
    pub nonce: String,
    pub expires_ms: i64,
}

fn github_id(value: &str) -> bool {
    !value.starts_with('0')
        && value.bytes().all(|b| b.is_ascii_digit())
        && value.parse::<u64>().is_ok()
}

impl GithubSignIn {
    pub(crate) fn load(dir: &Path, public_url: Option<&str>) -> Result<Option<Self>, String> {
        let bytes = match std::fs::read(dir.join("github-signin.json")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot read github-signin.json: {error}")),
        };
        let settings: Settings = serde_json::from_slice(&bytes)
            .map_err(|_| "github-signin.json is not valid GitHub sign-in config")?;
        let audience =
            public_url.ok_or("GitHub sign-in needs a network board with a public URL")?;
        if !Url::parse(audience).is_ok_and(|url| {
            url.scheme() == "https" && url.origin().ascii_serialization() == audience
        }) {
            return Err("GitHub sign-in needs a canonical HTTPS board URL without a path or explicit default port".into());
        }
        let helper_url = Url::parse(&settings.helper_url)
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            .ok_or("helper_url must be an HTTPS URL without credentials, query or fragment")?;
        let public_key: [u8; 97] = URL_SAFE_NO_PAD
            .decode(settings.public_key)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .filter(|bytes: &[u8; 97]| bytes[0] == 0x04)
            .ok_or("public_key must be a base64url uncompressed P-384 public key")?;
        let mut prelinks = BTreeMap::new();
        for (subject, person) in settings.prelinks {
            if !github_id(&subject) {
                return Err("prelinks must use numeric GitHub account IDs".into());
            }
            let name = handle_key(&validate_email(&person).map_err(str::to_owned)?);
            if prelinks.values().any(|value| value == &name) {
                return Err("prelinks must name each person at most once".into());
            }
            prelinks.insert(subject, name);
        }
        Ok(Some(Self {
            helper_url: helper_url.as_str().trim_end_matches('/').to_owned(),
            audience: audience.to_owned(),
            public_key,
            prelinks,
        }))
    }

    pub(crate) fn verify(
        &self,
        assertion: &str,
        cookie: &str,
        now_ms: i64,
    ) -> Option<VerifiedSignIn> {
        let (payload, signature) = assertion.split_once('.')?;
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        UnparsedPublicKey::new(&ECDSA_P384_SHA384_FIXED, self.public_key)
            .verify(payload.as_bytes(), &signature)
            .ok()?;
        let claims: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
        let now = now_ms / 1000;
        if claims.provider != "github"
            || claims.aud != self.audience
            || !github_id(&claims.subject)
            || claims.login.is_empty()
            || !constant_time_eq(&claims.nonce, &sha256_hex(cookie))
            || claims.iat > now
            || claims.exp <= now
            || claims.exp > claims.iat.saturating_add(ASSERTION_LIFETIME)
        {
            return None;
        }
        Some(VerifiedSignIn {
            subject: claims.subject,
            email_handle: validate_email(&claims.email)
                .ok()
                .map(|email| handle_key(&email)),
            nonce: claims.nonce,
            expires_ms: claims.exp.checked_mul(1000)?,
        })
    }
}
