//! Wire types of grants, `explain` and channel creation (milestone M4).
//! `docs/permissions.md` describes the rules.

use serde::{Deserialize, Serialize};

/// `GET` lists, `POST` adds.
pub fn grants_path(board: &str) -> String {
    format!("/v1/boards/{board}/grants")
}

/// `PUT` changes one grant, `DELETE` removes it. Both take [`KEEP_MANAGED`]
/// and [`KEEP_MANAGED_UNTIL`].
pub fn grant_path(board: &str, id: &str) -> String {
    format!("/v1/boards/{board}/grants/{id}")
}

/// The query parameter that, set to `true`, makes a change or removal of a
/// grant conditional: it is refused with
/// [`codes::LEAVES_UNMANAGED`](crate::codes::LEAVES_UNMANAGED) when it would
/// set [`GrantPreview::leaves_unmanaged`].
pub const KEEP_MANAGED: &str = "keep_managed";

/// Like [`KEEP_MANAGED`], but refuses only when the board would be unmanaged
/// before the given moment, written as [`GrantPreview::unmanaged_from`] is.
/// With both, [`KEEP_MANAGED`] applies.
pub const KEEP_MANAGED_UNTIL: &str = "keep_managed_until";

/// `POST` tells what a change of grants would do, without making it.
pub fn grant_preview_path(board: &str) -> String {
    format!("/v1/boards/{board}/grants/preview")
}

/// `GET ?channel=<path>[&for=<handle>]`.
pub fn explain_path(board: &str) -> String {
    format!("/v1/boards/{board}/explain")
}

/// `POST` creates a channel.
pub fn channels_path(board: &str) -> String {
    format!("/v1/boards/{board}/channels")
}

/// `GET` lists the caller's limited profiles on the board.
pub fn profiles_path(board: &str) -> String {
    format!("/v1/boards/{board}/profiles")
}

/// `PUT` limits one profile, `DELETE` lifts the limit.
pub fn profile_path(board: &str, profile: &str) -> String {
    format!("/v1/boards/{board}/profiles/{profile}")
}

/// A profile's limit on one board (A8): requests made as the profile get
/// the principal's access intersected with these entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileLimit {
    pub profile: String,
    /// Entries such as `build/=read,post`.
    pub can: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileLimits {
    pub profiles: Vec<ProfileLimit>,
}

/// The body of `PUT /v1/boards/{board}/profiles/{profile}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetProfileLimit {
    pub can: Vec<String>,
}

/// One grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub id: String,
    /// `*`, `build/` or `build/api`.
    pub pattern: String,
    /// The handle of a principal, a group (`agents`, `people`, `services`)
    /// or `everyone`.
    pub grantee: String,
    /// Verbs, comma-separated, as `none`, `all` or a list.
    pub verbs: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// It expired, and no longer applies.
    #[serde(default)]
    pub expired: bool,
    /// The handle that made it, or `operator`.
    pub created_by: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantList {
    /// The grants the caller may manage: those whose pattern lies within a
    /// grant of its own that includes `grant.manage`.
    pub grants: Vec<Grant>,
}

/// `GET` tells what happened to the grants: a [`HistoryList`], newest first.
/// `limit` (default 50, at most 200) and `cursor` page it, and a cursor this
/// board did not give is refused with
/// [`codes::INVALID_CURSOR`](crate::codes::INVALID_CURSOR).
pub fn grant_history_path(board: &str) -> String {
    format!("/v1/boards/{board}/grants/history")
}

/// Entries at patterns the caller may manage now, as [`GrantList`] chooses
/// grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryList {
    pub entries: Vec<HistoryEntry>,
    /// Continues with older entries; absent when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryAction {
    Added,
    Changed,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Stays the same from one reading to the next.
    pub id: String,
    pub at: String,
    /// The handle that did it, or `operator`.
    pub by: String,
    /// A change made before the board recorded which grant it replaced shows
    /// as a removal and an addition.
    pub action: HistoryAction,
    /// The grant added or removed, or what it became.
    pub grant: HistoryGrant,
    /// For `changed`, what it held until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<HistoryTerms>,
}

/// A grant as it was at an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryGrant {
    pub pattern: String,
    pub grantee: String,
    pub verbs: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryTerms {
    pub verbs: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// The body of `POST /v1/boards/{board}/grants`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewGrant {
    pub pattern: String,
    /// A handle, `agents`, `people`, `services` or `everyone`.
    pub grantee: String,
    pub verbs: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
}

/// The body of `PUT /v1/boards/{board}/grants/{id}`. The pattern and grantee
/// stay. What is absent stays too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeGrant {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verbs: Option<String>,
    /// The new end, from now. Not with `no_expiry`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
    /// Lift the end.
    #[serde(default)]
    pub no_expiry: bool,
}

/// The body of `POST /v1/boards/{board}/grants/preview`: `{"add": {...}}`,
/// `{"change": {"id": ..., ...}}` or `{"remove": {"id": ...}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewGrant {
    Add(NewGrant),
    Change {
        id: String,
        #[serde(flatten)]
        change: ChangeGrant,
    },
    Remove {
        id: String,
    },
}

/// What a change does to someone's access in one place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantEffect {
    /// A handle, or `people`, `agents` or `services` for a member of that
    /// group with no grant of its own.
    pub who: String,
    /// `*`, `build/` or `build/api`.
    pub pattern: String,
    pub before: String,
    pub after: String,
    /// Somewhere narrower inside `pattern` the access afterwards is not
    /// `after`.
    #[serde(default)]
    pub varies: bool,
    /// Set on a later entry: the moment (RFC 3339) from which `before`, the
    /// access without the change, and `after`, the access with it, are no
    /// longer what they were just before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// Set on an entry about now whose `before` and `after` are the same: the
    /// first moment (RFC 3339) they will differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

/// What a change of grants would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantPreview {
    /// At the grant's pattern, the access of each one the grant is for,
    /// then, where it differs, of the caller and of each other principal with
    /// a grant at, above or inside that pattern whose grants of that kind the
    /// caller all manages, at most 50 of them. After each
    /// one's entry about now come, in order, at most 5 entries with `at`: the
    /// later moments at which the two change while they differ, start to or
    /// stop, leaving out what `ending` says.
    pub effects: Vec<GrantEffect>,
    /// The `who` of those with more such moments than `effects` lists.
    #[serde(default)]
    pub more_later: Vec<String>,
    /// What changes when the added or changed grant ends, listed the same
    /// way, from just before that moment to it. Empty without an end.
    #[serde(default)]
    pub ending: Vec<GrantEffect>,
    /// The flags compare the grants before and after the change at the same
    /// moment, now and each time a grant ends. The caller would gain `read`
    /// somewhere it had none.
    pub opens_reading: bool,
    /// The caller would lose `read` somewhere.
    #[serde(default)]
    pub loses_read: bool,
    /// The caller could no longer manage grants at the grant's pattern.
    pub loses_manage: bool,
    /// Nobody would manage the whole board, at once or from
    /// `unmanaged_from`. Grants to a principal that can no longer act or sign
    /// in, and to a group without one that can, do not count.
    pub leaves_unmanaged: bool,
    /// The moment (RFC 3339) from which nobody would, when that is later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmanaged_from: Option<String>,
    /// Principals that are not listed are affected too.
    #[serde(default)]
    pub others_affected: bool,
}

/// What adding, changing or removing a grant did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantChanged {
    /// The grant added or removed, or for a change the one that replaced it.
    pub grant: Grant,
    /// The caller's grant that authorized the change.
    pub authorized_by: String,
    /// Notices posted where an administrator's grant to themselves opened a
    /// channel they could not read before (Z9): one message ID each.
    #[serde(default)]
    pub notices: Vec<String>,
}

/// What a principal may do in one channel, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Explained {
    pub channel: String,
    /// The handle asked about: the caller's own unless `for` was given.
    pub principal: String,
    pub verbs: String,
    /// The grants that decide, and for someone else's access only those the
    /// caller may manage. Empty, with `wider` false, means no grant applies:
    /// no access.
    pub deciding: Vec<Grant>,
    /// The caller's profile or token removed some of what the grants give.
    /// Only for the caller's own access.
    #[serde(default)]
    pub narrowed: bool,
    /// A grant the caller does not manage decides too. Only for someone
    /// else's access.
    #[serde(default)]
    pub wider: bool,
}

/// The body of `POST /v1/boards/{board}/channels`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewChannel {
    pub path: String,
    /// Close it to everyone but its creator, who gets `grant.manage` to admit
    /// others (Z7).
    #[serde(default)]
    pub private: bool,
    /// An intake channel (S4), where tasks cannot be created or claimed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub intake: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelCreated {
    pub path: String,
    pub private: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub intake: bool,
    /// The grants written with a private channel.
    #[serde(default)]
    pub grants: Vec<Grant>,
}

/// `POST` sets a channel's mode: work or intake (S4). It takes
/// `grant.manage` in the channel.
pub fn channel_mode_path(board: &str) -> String {
    format!("/v1/boards/{board}/channels/mode")
}

/// The body of `POST /v1/boards/{board}/channels/mode`, and its answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelMode {
    pub path: String,
    pub intake: bool,
}

/// The label a task promoted from an intake request carries: the request's
/// message ID (S4).
pub const ORIGIN_LABEL: &str = "board.origin";

/// The label on a notice the board posts itself. Its value says why, such
/// as [`NOTICE_ACCESS_GRANTED`].
pub const NOTICE_LABEL: &str = "board.notice";

/// An administrator gave themselves access to a channel they could not read.
pub const NOTICE_ACCESS_GRANTED: &str = "access_granted";
