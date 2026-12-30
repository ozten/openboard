//! Derived tokens (A9, A10): a token minted from the caller's own, for one
//! board, that can only narrow. `docs/permissions.md` describes the rules.
//!
//! A token a person mints from their own login can be made renewable: see
//! [`NewToken::renew_secs`] and [`RENEW_PATH`].

use serde::{Deserialize, Serialize};

use crate::auth::CredentialInfo;

/// `GET` lists the derived tokens the caller may revoke; `POST` mints one.
pub const TOKENS_PATH: &str = "/v1/tokens";

/// `DELETE` revokes one derived token, and every token derived from it.
pub fn token_path(id: &str) -> String {
    format!("{TOKENS_PATH}/{id}")
}

/// `POST`, with no body, swaps the secret of the token that asks for a new
/// one and moves its expiry forward; the answer is a [`TokenMinted`]. Only a
/// renewable token can, and it can even after it expired, until the date it
/// stops being renewable. The credential stays the same: its ID, scope,
/// profile, agent, machine and the tokens derived from it. It is refused while
/// the token is not due, as [`crate::RENEW_HEADER`] would say it.
///
/// The new secret is unconfirmed until a request is first accepted with it.
/// Until then the one it replaced can renew again, and only that, so that an
/// answer lost on the way does not cost the token; on any other route it is
/// refused, with [`crate::RENEW_HEADER`]. Once the new secret is confirmed,
/// an old one is never accepted again, and using it a minute or more after the
/// new one was first used revokes the credential.
pub const RENEW_PATH: &str = "/v1/tokens/renew";

/// `GET` lists the agents of the person asking: [`AgentList`].
pub const AGENTS_PATH: &str = "/v1/agents";

/// `DELETE` revokes one agent and every token it has.
pub fn agent_path(id: &str) -> String {
    format!("{AGENTS_PATH}/{id}")
}

/// How long a derived token lasts when the request does not say.
pub const DEFAULT_TOKEN_TTL_SECS: u64 = 8 * 60 * 60;

/// The longest a derived token may last. It never outlives its parent, unless
/// a person minted it from their own login: then it is the person's agent.
pub const MAX_TOKEN_TTL_SECS: u64 = 90 * 24 * 60 * 60;

/// How long a renewable token can be renewed when a client is asked for one
/// without saying.
pub const DEFAULT_RENEW_SECS: u64 = 30 * 24 * 60 * 60;

/// The shortest lifetime, [`NewToken::ttl_secs`], of a renewable token.
pub const MIN_RENEWABLE_TTL_SECS: u64 = 10 * 60;

/// The most `pattern=verbs` entries one token's scope may hold.
pub const MAX_SCOPE_ENTRIES: usize = 32;

/// The body of `POST /v1/tokens`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewToken {
    /// The one board the token works on.
    pub board: String,
    /// Entries such as `build/=read,post,label,task.claim`. Access is the
    /// caller's grants intersected with these at every request.
    pub can: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Binds the token to a profile: requests made with it write as that
    /// profile, whatever header they send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// A label for the machine the token is for, such as `laptop`: 1 to 64
    /// bytes with no control characters. A token derived from a labelled one
    /// keeps its label unless it is given another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Makes the token renewable until this many seconds from now. Only for
    /// a token a person mints from their own login. It is more than
    /// `ttl_secs` and no more than the operator allows for a person's agent.
    /// The token's `ttl_secs` is then at least [`MIN_RENEWABLE_TTL_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renew_secs: Option<u64>,
}

/// A derived token, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenInfo {
    pub credential: CredentialInfo,
    pub board: String,
    pub can: Vec<String>,
}

/// The answer to `POST /v1/tokens`. The token exists nowhere else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenMinted {
    pub token: String,
    #[serde(flatten)]
    pub info: TokenInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenList {
    pub tokens: Vec<TokenInfo>,
}

/// An agent that belongs to a person. The first token the person mints with
/// a name creates it, and later tokens with that name are more credentials
/// of the same agent, usually one for each machine it runs on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    /// The profile its tokens are bound to. One person's agents have
    /// different names.
    pub name: String,
    /// What it writes as, such as `ada@example.com/worker`.
    pub handle: String,
    pub created_at: String,
    /// Its live tokens, oldest first, with those it minted itself and those
    /// that expired but can still be renewed. Empty when all of them have
    /// ended.
    pub tokens: Vec<TokenInfo>,
}

/// The answer to `GET /v1/agents`: the caller's agents that are not revoked,
/// and what connecting another one takes. Only a person's own login may ask,
/// not a token derived from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentList {
    pub agents: Vec<Agent>,
    /// The caller's live tokens that belong to no agent: they were derived
    /// before a person's token had to name one, and write as the person.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unnamed_tokens: Vec<TokenInfo>,
    /// The longest `ttl_secs` the operator allows for a person's agent.
    pub max_ttl_secs: u64,
    /// The address an agent reaches the board at.
    pub url: String,
    /// The pin of the board's certificate, as in [`crate::auth::Invite`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}
