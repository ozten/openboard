//! Wire types of the invites a board's manager makes (API level 15).
//! `docs/permissions.md`, "Inviting people", describes the rules.

use serde::{Deserialize, Serialize};

/// `GET` lists the open invites, `POST` makes one.
pub fn person_invites_path(board: &str) -> String {
    format!("/v1/boards/{board}/person-invites")
}

/// `DELETE` cancels one.
pub fn person_invite_path(board: &str, id: &str) -> String {
    format!("/v1/boards/{board}/person-invites/{id}")
}

/// The body of `POST /v1/boards/{board}/person-invites`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPersonInvite {
    pub email: String,
    /// `*`, `build/` or `build/api`.
    pub pattern: String,
    /// Verbs, comma-separated, without `grant.manage`.
    pub verbs: String,
    /// How long the access lasts, counted from now. Not how long the invite
    /// is open, which is 7 days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
}

/// One open invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonInvite {
    pub id: String,
    pub email: String,
    pub pattern: String,
    pub verbs: String,
    /// When the access it gives ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_expires_at: Option<String>,
    /// The handle of who invited.
    pub invited_by: String,
    pub created_at: String,
    /// When the invite can no longer be used.
    pub expires_at: String,
}

/// The answer to a new invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonInviteCreated {
    pub invite: PersonInvite,
    /// The label of the sign-in button the invited person uses.
    pub provider: String,
    /// The board's public URL, where that button works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonInviteList {
    /// Whether this session may invite on this board.
    pub may_invite: bool,
    /// The sign-in button's label, when invites are on for this board and the
    /// caller manages it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The board's public URL, given with `provider`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub invites: Vec<PersonInvite>,
}
