use base64::prelude::*;
use ring::signature::{
    RsaPublicKeyComponents, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{Map, Value};

const LEEWAY: u64 = 60;

#[derive(Deserialize)]
pub struct Jwks {
    keys: Vec<Value>,
}

#[derive(Deserialize)]
struct Jwk {
    kty: String,
    kid: Option<String>,
    #[serde(rename = "use")]
    usage: Option<String>,
    alg: Option<String>,
    crv: Option<String>,
    n: Option<String>,
    e: Option<String>,
    x: Option<String>,
    y: Option<String>,
}

#[derive(Deserialize)]
pub struct Claims {
    iss: String,
    aud: Value,
    azp: Option<Value>,
    exp: f64,
    iat: f64,
    nonce: String,
    pub sub: String,
    pub email: Option<String>,
    pub email_verified: Option<Value>,
    pub xms_edov: Option<Value>,
    pub preferred_username: Option<String>,
}

pub struct Expected<'a> {
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub nonce: &'a str,
    pub now: u64,
}

#[derive(Clone, Copy)]
enum Algorithm {
    Rs256,
    Es256,
}

fn decode(part: &str) -> Option<Vec<u8>> {
    BASE64_URL_SAFE_NO_PAD.decode(part).ok()
}

fn decode_json<T: DeserializeOwned>(part: &str) -> Option<T> {
    serde_json::from_slice(&decode(part)?).ok()
}

/// The error names the failed step and holds nothing from the token.
pub fn verify(token: &str, keys: &Jwks, expected: &Expected) -> Result<Claims, &'static str> {
    let (signed, signature) = token.rsplit_once('.').ok_or("ID token format")?;
    let (header, payload) = signed.split_once('.').ok_or("ID token format")?;
    let header: Map<String, Value> = decode_json(header).ok_or("ID token header")?;
    if header.contains_key("crit") {
        return Err("ID token critical header");
    }
    let (algorithm, name) = match header.get("alg").and_then(Value::as_str) {
        Some("RS256") => (Algorithm::Rs256, "RS256"),
        Some("ES256") => (Algorithm::Es256, "ES256"),
        _ => return Err("ID token algorithm"),
    };
    let kid = match header.get("kid") {
        Some(kid) => Some(kid.as_str().ok_or("ID token header")?),
        None => None,
    };
    let signature = decode(signature).ok_or("ID token format")?;
    let candidates: Vec<Jwk> = keys
        .keys
        .iter()
        .filter_map(|key| Jwk::deserialize(key).ok())
        .filter(|key| {
            (kid.is_none() || key.kid.as_deref() == kid)
                && key.usage.as_deref().is_none_or(|usage| usage == "sig")
                && key.alg.as_deref().is_none_or(|alg| alg == name)
                && match algorithm {
                    Algorithm::Rs256 => key.kty == "RSA",
                    Algorithm::Es256 => key.kty == "EC" && key.crv.as_deref() == Some("P-256"),
                }
        })
        .collect();
    if candidates.is_empty() || (kid.is_none() && candidates.len() != 1) {
        return Err("no matching signing key");
    }
    if !candidates
        .iter()
        .any(|key| key.verifies(algorithm, signed.as_bytes(), &signature))
    {
        return Err("ID token signature");
    }
    let claims: Claims = decode_json(payload).ok_or("ID token claims")?;
    claims.check(expected)?;
    Ok(claims)
}

impl Jwk {
    fn verifies(&self, algorithm: Algorithm, message: &[u8], signature: &[u8]) -> bool {
        let part = |value: &Option<String>| value.as_deref().and_then(decode);
        match algorithm {
            Algorithm::Rs256 => {
                let (Some(n), Some(e)) = (part(&self.n), part(&self.e)) else {
                    return false;
                };
                RsaPublicKeyComponents { n, e }
                    .verify(&RSA_PKCS1_2048_8192_SHA256, message, signature)
                    .is_ok()
            }
            Algorithm::Es256 => {
                let (Some(x), Some(y)) = (part(&self.x), part(&self.y)) else {
                    return false;
                };
                if x.len() != 32 || y.len() != 32 {
                    return false;
                }
                let point = [&[4][..], &x, &y].concat();
                UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
                    .verify(message, signature)
                    .is_ok()
            }
        }
    }
}

impl Claims {
    fn check(&self, expected: &Expected) -> Result<(), &'static str> {
        if self.iss != expected.issuer {
            return Err("ID token issuer");
        }
        let ours = |value: &Value| value.as_str() == Some(expected.client_id);
        let (listed, several) = match &self.aud {
            Value::Array(audiences) => (audiences.iter().any(ours), audiences.len() > 1),
            audience => (ours(audience), false),
        };
        if !listed {
            return Err("ID token audience");
        }
        if self.azp.as_ref().map_or(several, |azp| !ours(azp)) {
            return Err("ID token authorized party");
        }
        if self.exp + LEEWAY as f64 <= expected.now as f64 {
            return Err("ID token expired");
        }
        if self.iat > (expected.now + LEEWAY) as f64 {
            return Err("ID token issued in the future");
        }
        if self.nonce != expected.nonce {
            return Err("ID token nonce");
        }
        if self.sub.is_empty()
            || self.sub.len() > 255
            || !self.sub.bytes().all(|b| (b' '..=b'~').contains(&b))
        {
            return Err("ID token subject");
        }
        Ok(())
    }
}
