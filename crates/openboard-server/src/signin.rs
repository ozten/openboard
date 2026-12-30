//! Sign-in providers and the assertions their helpers sign.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::agreement::{self, EphemeralPrivateKey, ECDH_P384};
use ring::rand::SystemRandom;
use ring::signature::{UnparsedPublicKey, ECDSA_P384_SHA384_FIXED};
use serde::Deserialize;
use url::Url;

use crate::identity::{constant_time_eq, sha256_hex};
use crate::names::{handle_key, validate_email};

pub(crate) const GITHUB: &str = "github";
pub(crate) const GITHUB_ISSUER: &str = "https://github.com";
pub(crate) const IMPORT_FILE: &str = "github-signin.json";
pub(crate) const IMPORTED_FILE: &str = "github-signin.json.imported";
const ASSERTION_LIFETIME: i64 = 60;
pub(crate) const CHALLENGE_LIFETIME: i64 = 600;
pub(crate) const DEFAULT_SESSION_TTL_MS: i64 = 86_400_000;
pub(crate) const MIN_SESSION_TTL_SECS: u64 = 5 * 60;
pub(crate) const MAX_SESSION_TTL_SECS: u64 = 30 * 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderKind {
    Github,
    Oidc,
}

impl ProviderKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Github => "github",
            ProviderKind::Oidc => "oidc",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Provider {
    pub name: String,
    pub kind: ProviderKind,
    pub issuer: String,
    pub label: String,
    pub helper_url: String,
    pub public_key: String,
    pub session_ttl_ms: i64,
    pub created_ms: i64,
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
    #[serde(default)]
    iss: Option<String>,
}

pub(crate) struct VerifiedSignIn {
    pub provider: String,
    pub issuer: String,
    pub public_key: String,
    pub subject: String,
    pub email_handle: Option<String>,
    pub nonce: String,
    pub expires_ms: i64,
}

/// The provider an assertion names, before anything about it is verified.
/// Good only for choosing which key to verify it with.
pub(crate) fn claimed_provider(assertion: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Named {
        provider: String,
    }
    let (payload, _) = assertion.split_once('.')?;
    let named: Named = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    Some(named.provider)
}

pub(crate) fn github_id(value: &str) -> bool {
    !value.starts_with('0')
        && value.bytes().all(|b| b.is_ascii_digit())
        && value.parse::<u64>().is_ok()
}

fn oidc_subject(value: &str) -> bool {
    (1..=255).contains(&value.len()) && value.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

impl Provider {
    pub(crate) fn verify(
        &self,
        assertion: &str,
        audience: &str,
        cookie: &str,
        now_ms: i64,
    ) -> Option<VerifiedSignIn> {
        let (payload, signature) = assertion.split_once('.')?;
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        UnparsedPublicKey::new(
            &ECDSA_P384_SHA384_FIXED,
            decode_public_key(&self.public_key)?,
        )
        .verify(payload.as_bytes(), &signature)
        .ok()?;
        let claims: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
        let issuer_and_subject = match self.kind {
            ProviderKind::Github => {
                claims.iss.as_ref().is_none_or(|iss| *iss == self.issuer)
                    && github_id(&claims.subject)
            }
            ProviderKind::Oidc => {
                claims.iss.as_ref() == Some(&self.issuer) && oidc_subject(&claims.subject)
            }
        };
        let now = now_ms / 1000;
        if claims.provider != self.name
            || !issuer_and_subject
            || claims.aud != audience
            || claims.login.is_empty()
            || !constant_time_eq(&claims.nonce, &sha256_hex(cookie))
            || claims.iat > now
            || claims.exp <= now
            || claims.exp > claims.iat.saturating_add(ASSERTION_LIFETIME)
        {
            return None;
        }
        Some(VerifiedSignIn {
            provider: self.name.clone(),
            issuer: self.issuer.clone(),
            public_key: self.public_key.clone(),
            subject: claims.subject,
            email_handle: validate_email(&claims.email)
                .ok()
                .map(|email| handle_key(&email)),
            nonce: claims.nonce,
            expires_ms: claims.exp.checked_mul(1000)?,
        })
    }
}

pub(crate) fn is_canonical_origin(url: &str) -> bool {
    Url::parse(url).is_ok_and(|parsed| {
        parsed.scheme() == "https" && parsed.origin().ascii_serialization() == url
    })
}

pub(crate) fn validate_name(name: &str) -> Result<(), &'static str> {
    let valid = name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    valid.then_some(()).ok_or(
        "a provider name is a lowercase letter, then lowercase letters, digits or hyphens, \
         at most 32 in all",
    )
}

/// The issuer is returned as typed: OIDC compares it byte for byte.
pub(crate) fn validate_issuer(issuer: &str) -> Result<(), &'static str> {
    let url = Url::parse(issuer).ok().filter(|url| {
        issuer.starts_with("https://")
            && !issuer.contains(|c: char| c.is_whitespace() || c.is_control())
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    let url =
        url.ok_or("the issuer must be an HTTPS URL without credentials, query or fragment")?;
    if url.host_str() == Some("github.com") && url.path() == "/" {
        return Err("GitHub is added under the name github, not as an OIDC issuer");
    }
    Ok(())
}

pub(crate) fn validate_helper_url(helper_url: &str) -> Result<String, &'static str> {
    let url = Url::parse(helper_url)
        .ok()
        .filter(|url| {
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or("helper_url must be an HTTPS URL without credentials, query or fragment")?;
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn decode_public_key(public_key: &str) -> Option<[u8; 97]> {
    URL_SAFE_NO_PAD
        .decode(public_key)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .filter(|bytes: &[u8; 97]| bytes[0] == 0x04)
}

/// ring checks that a peer's point is on the curve only when it is used.
fn on_p384(point: &[u8]) -> bool {
    EphemeralPrivateKey::generate(&ECDH_P384, &SystemRandom::new()).is_ok_and(|key| {
        let peer = agreement::UnparsedPublicKey::new(&ECDH_P384, point);
        agreement::agree_ephemeral(key, &peer, |_| ()).is_ok()
    })
}

pub(crate) fn validate_public_key(public_key: &str) -> Result<String, &'static str> {
    decode_public_key(public_key)
        .filter(|bytes| on_p384(bytes))
        .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
        .ok_or("public_key must be a base64url uncompressed P-384 public key")
}

/// The settings of a `github-signin.json`, checked.
pub(crate) struct Import {
    pub helper_url: String,
    pub public_key: String,
    /// GitHub account ID to the handle key of the invited address.
    pub prelinks: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    helper_url: String,
    public_key: String,
    #[serde(default)]
    prelinks: BTreeMap<String, String>,
}

pub(crate) fn require_origin(public_url: Option<&str>) -> Result<(), &'static str> {
    let url = public_url.ok_or("Sign-in providers need a network board with a public URL")?;
    if !is_canonical_origin(url) {
        return Err(
            "Sign-in providers need a canonical HTTPS board URL without a path or explicit \
             default port",
        );
    }
    Ok(())
}

pub(crate) fn read_import(dir: &Path, public_url: Option<&str>) -> Result<Option<Import>, String> {
    let bytes = match std::fs::read(dir.join(IMPORT_FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read github-signin.json: {error}")),
    };
    let settings: Settings = serde_json::from_slice(&bytes)
        .map_err(|_| "github-signin.json is not valid GitHub sign-in config")?;
    require_origin(public_url)?;
    let helper_url = validate_helper_url(&settings.helper_url)?;
    let public_key = validate_public_key(&settings.public_key)?;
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
    Ok(Some(Import {
        helper_url,
        public_key,
        prelinks,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P384_SHA384_FIXED_SIGNING};

    #[test]
    fn a_public_key_is_a_point_on_p384() {
        let random = SystemRandom::new();
        let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &random).unwrap();
        let pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, der.as_ref(), &random)
                .unwrap();
        let mut point = pair.public_key().as_ref().to_vec();
        assert!(validate_public_key(&URL_SAFE_NO_PAD.encode(&point)).is_ok());
        point[96] ^= 1;
        let off_curve = URL_SAFE_NO_PAD.encode(&point);
        let zeros = URL_SAFE_NO_PAD.encode([&[4u8][..], &[0; 96]].concat());
        for bad in [off_curve, zeros] {
            assert!(validate_public_key(&bad).is_err(), "{bad}");
        }
    }
}
