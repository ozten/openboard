//! The permission algebra of milestone M4: verbs, patterns, grants, the
//! evaluation rule, ceilings and the authority to change grants.
//!
//! Pure: no database and no clock. `docs/permissions.md` is the
//! specification, and the tests below are its examples.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;

use openboard_api::ActorKind;

/// One permission verb (design document, section 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Verb {
    Read,
    Post,
    React,
    Label,
    Attach,
    Create,
    TaskCreate,
    TaskClaim,
    TaskManage,
    Approve,
    SyncImport,
    SyncExport,
    GrantManage,
    IntegrateManage,
    AuditRead,
    Export,
    Delete,
}

impl Verb {
    pub const ALL: [Verb; 17] = [
        Verb::Read,
        Verb::Post,
        Verb::React,
        Verb::Label,
        Verb::Attach,
        Verb::Create,
        Verb::TaskCreate,
        Verb::TaskClaim,
        Verb::TaskManage,
        Verb::Approve,
        Verb::SyncImport,
        Verb::SyncExport,
        Verb::GrantManage,
        Verb::IntegrateManage,
        Verb::AuditRead,
        Verb::Export,
        Verb::Delete,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Verb::Read => "read",
            Verb::Post => "post",
            Verb::React => "react",
            Verb::Label => "label",
            Verb::Attach => "attach",
            Verb::Create => "create",
            Verb::TaskCreate => "task.create",
            Verb::TaskClaim => "task.claim",
            Verb::TaskManage => "task.manage",
            Verb::Approve => "approve",
            Verb::SyncImport => "sync.import",
            Verb::SyncExport => "sync.export",
            Verb::GrantManage => "grant.manage",
            Verb::IntegrateManage => "integrate.manage",
            Verb::AuditRead => "audit.read",
            Verb::Export => "export",
            Verb::Delete => "delete",
        }
    }

    fn bit(self) -> u32 {
        1 << (self as u32)
    }
}

/// A set of verbs.
#[derive(Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Verbs(u32);

impl Verbs {
    pub const NONE: Verbs = Verbs(0);

    pub fn all() -> Self {
        Verb::ALL
            .iter()
            .fold(Verbs::NONE, |set, verb| set.with(*verb))
    }

    pub fn of(verbs: &[Verb]) -> Self {
        verbs.iter().fold(Verbs::NONE, |set, verb| set.with(*verb))
    }

    pub fn with(self, verb: Verb) -> Self {
        Verbs(self.0 | verb.bit())
    }

    pub fn contains(self, verb: Verb) -> bool {
        self.0 & verb.bit() != 0
    }

    pub fn contains_all(self, other: Verbs) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn union(self, other: Verbs) -> Self {
        Verbs(self.0 | other.0)
    }

    pub fn intersect(self, other: Verbs) -> Self {
        Verbs(self.0 & other.0)
    }

    /// The verbs in `self` that are not in `other`.
    pub fn minus(self, other: Verbs) -> Self {
        Verbs(self.0 & !other.0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = Verb> {
        Verb::ALL
            .into_iter()
            .filter(move |verb| self.contains(*verb))
    }

    /// Parses `read,post,task`: verbs and the shorthands `task`, `sync`,
    /// `manage`, `all` and `none`, separated by commas.
    pub fn parse(raw: &str) -> Result<Self, GrantError> {
        let mut set = Verbs::NONE;
        let mut none = false;
        let mut any = false;
        for word in raw.split(',').map(str::trim) {
            any = true;
            let add = match word {
                "none" => {
                    none = true;
                    Verbs::NONE
                }
                "all" => Verbs::all(),
                "task" => Verbs::of(&[Verb::TaskCreate, Verb::TaskClaim]),
                "sync" => Verbs::of(&[Verb::SyncImport, Verb::SyncExport]),
                "manage" => Verbs::of(&[
                    Verb::GrantManage,
                    Verb::IntegrateManage,
                    Verb::AuditRead,
                    Verb::Export,
                    Verb::Delete,
                ]),
                _ => match Verb::ALL.iter().find(|verb| verb.name() == word) {
                    Some(verb) => Verbs::NONE.with(*verb),
                    None => return Err(GrantError::UnknownVerb(word.to_owned())),
                },
            };
            set = set.union(add);
        }
        if !any || raw.trim().is_empty() {
            return Err(GrantError::UnknownVerb(String::new()));
        }
        if none && !set.is_empty() {
            return Err(GrantError::NoneWithOthers);
        }
        Ok(set)
    }
}

impl fmt::Display for Verbs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return f.write_str("none");
        }
        if *self == Verbs::all() {
            return f.write_str("all");
        }
        let names: Vec<&str> = self.iter().map(Verb::name).collect();
        f.write_str(&names.join(","))
    }
}

impl fmt::Debug for Verbs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Verbs({self})")
    }
}

/// Where a grant or a ceiling entry applies.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Pattern {
    /// `*`: the whole board.
    Board,
    /// `build/`: the channel `build` and every channel under it. Held
    /// without the trailing slash.
    Subtree(String),
    /// `build/api`: that one channel.
    Channel(String),
}

impl Pattern {
    /// Parses `*`, `build/` or `build/api`. `validate` checks a channel path.
    pub fn parse(
        raw: &str,
        validate: impl Fn(&str) -> Result<(), &'static str>,
    ) -> Result<Self, GrantError> {
        if raw == "*" {
            return Ok(Pattern::Board);
        }
        let (path, subtree) = match raw.strip_suffix('/') {
            Some(path) => (path, true),
            None => (raw, false),
        };
        validate(path).map_err(|why| GrantError::BadPattern(why.to_owned()))?;
        Ok(if subtree {
            Pattern::Subtree(path.to_owned())
        } else {
            Pattern::Channel(path.to_owned())
        })
    }

    pub fn matches(&self, channel: &str) -> bool {
        match self {
            Pattern::Board => true,
            Pattern::Channel(path) => channel == path,
            Pattern::Subtree(path) => within(channel, path),
        }
    }

    /// True when every channel `other` matches, `self` matches too.
    pub fn contains(&self, other: &Pattern) -> bool {
        match (self, other) {
            (Pattern::Board, _) => true,
            (_, Pattern::Board) => false,
            (Pattern::Subtree(path), Pattern::Subtree(inner) | Pattern::Channel(inner)) => {
                within(inner, path)
            }
            (Pattern::Channel(path), Pattern::Channel(inner)) => path == inner,
            (Pattern::Channel(_), Pattern::Subtree(_)) => false,
        }
    }

    /// Larger is more specific. Two patterns that match the same channel are
    /// ordered by this alone: an exact channel beats any subtree, and of two
    /// subtrees of one channel, the longer is inside the shorter.
    fn specificity(&self) -> (u8, usize) {
        match self {
            Pattern::Board => (0, 0),
            Pattern::Subtree(path) => (1, path.len()),
            Pattern::Channel(_) => (2, 0),
        }
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Pattern::Board => f.write_str("*"),
            Pattern::Subtree(path) => write!(f, "{path}/"),
            Pattern::Channel(path) => f.write_str(path),
        }
    }
}

/// `channel` is `path` or under it. `build` is not under `buil`.
fn within(channel: &str, path: &str) -> bool {
    channel == path
        || channel
            .strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// A group of principals, by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Agents,
    People,
    Services,
}

impl Group {
    pub fn name(self) -> &'static str {
        match self {
            Group::Agents => "agents",
            Group::People => "people",
            Group::Services => "services",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "agents" => Some(Group::Agents),
            "people" => Some(Group::People),
            "services" => Some(Group::Services),
            _ => None,
        }
    }

    pub(crate) fn has(self, kind: ActorKind) -> bool {
        matches!(
            (self, kind),
            (Group::Agents, ActorKind::Agent)
                | (Group::People, ActorKind::Person)
                | (Group::Services, ActorKind::Service)
        )
    }
}

/// Who a grant is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Grantee {
    /// One principal, by ID.
    Principal(String),
    Group(Group),
    /// Every principal. Only ever given `none`.
    Everyone,
}

impl Grantee {
    /// Larger is closer: a named principal, then a group, then everyone.
    fn closeness(&self) -> u8 {
        match self {
            Grantee::Principal(_) => 2,
            Grantee::Group(_) => 1,
            Grantee::Everyone => 0,
        }
    }

    /// Whether some principal could be a grantee of both. Conservative: a
    /// principal's kind is not known here, so a named principal may be in
    /// any group.
    fn overlaps(&self, other: &Grantee) -> bool {
        match (self, other) {
            (Grantee::Everyone, _) | (_, Grantee::Everyone) => true,
            (Grantee::Principal(a), Grantee::Principal(b)) => a == b,
            (Grantee::Group(a), Grantee::Group(b)) => a == b,
            (Grantee::Principal(_), Grantee::Group(_))
            | (Grantee::Group(_), Grantee::Principal(_)) => true,
        }
    }

    fn applies_to(&self, subject: &Subject) -> bool {
        match self {
            Grantee::Principal(id) => *id == subject.id,
            Grantee::Group(group) => group.has(subject.kind),
            Grantee::Everyone => true,
        }
    }
}

/// A principal whose access is being decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    pub id: String,
    pub kind: ActorKind,
}

/// One grant on one board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub id: String,
    pub pattern: Pattern,
    pub grantee: Grantee,
    pub verbs: Verbs,
    /// Milliseconds since the Unix epoch. `None` never expires.
    pub expires_at: Option<i64>,
}

impl Grant {
    pub fn is_active(&self, now: i64) -> bool {
        self.expires_at.is_none_or(|end| now < end)
    }

    /// The rules every grant obeys whoever makes it.
    pub fn validate(&self) -> Result<(), GrantError> {
        if self.grantee == Grantee::Everyone {
            if !self.verbs.is_empty() {
                return Err(GrantError::EveryoneOnlyNone);
            }
            if self.expires_at.is_some() {
                return Err(GrantError::EveryoneNeverExpires);
            }
        }
        Ok(())
    }

    fn key(&self) -> (u8, usize, u8) {
        let (class, length) = self.pattern.specificity();
        (class, length, self.grantee.closeness())
    }
}

/// What a caller may do in one channel, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub verbs: Verbs,
    /// The IDs of the grants that decided, in the order given. Empty means
    /// no grant applies: no access.
    pub deciding: Vec<String>,
    /// A ceiling removed at least one verb the grants gave.
    pub narrowed: bool,
}

/// The deciding grants for `subject` at `channel`: the active, applicable
/// grants with the most specific pattern and, at it, the closest grantee.
fn deciders<'a>(
    grants: &'a [Grant],
    applies: impl Fn(&Grant) -> bool,
    channel: &str,
    now: i64,
) -> Vec<&'a Grant> {
    let candidates: Vec<&Grant> = grants
        .iter()
        .filter(|grant| grant.is_active(now) && grant.pattern.matches(channel) && applies(grant))
        .collect();
    let Some(best) = candidates.iter().map(|grant| grant.key()).max() else {
        return Vec::new();
    };
    candidates
        .into_iter()
        .filter(|grant| grant.key() == best)
        .collect()
}

/// The access `subject` holds in `channel` by grants alone.
pub fn evaluate(grants: &[Grant], subject: &Subject, channel: &str, now: i64) -> Access {
    let deciding = deciders(
        grants,
        |grant| grant.grantee.applies_to(subject),
        channel,
        now,
    );
    Access {
        verbs: deciding
            .iter()
            .fold(Verbs::NONE, |set, grant| set.union(grant.verbs)),
        deciding: deciding.iter().map(|grant| grant.id.clone()).collect(),
        narrowed: false,
    }
}

/// A limit on a request: a profile's narrowing or a derived token's scope.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Ceiling {
    pub entries: Vec<(Pattern, Verbs)>,
}

impl Ceiling {
    /// Parses entries such as `build/=read,post,label,task`.
    pub fn parse_entry(
        raw: &str,
        validate: impl Fn(&str) -> Result<(), &'static str>,
    ) -> Result<(Pattern, Verbs), GrantError> {
        let (pattern, verbs) = raw
            .split_once('=')
            .ok_or_else(|| GrantError::BadPattern("expected pattern=verbs".to_owned()))?;
        Ok((Pattern::parse(pattern, validate)?, Verbs::parse(verbs)?))
    }

    /// The verbs this ceiling allows in `channel`: the most specific
    /// matching entries, joined. Nothing where no entry matches.
    pub fn allows(&self, channel: &str) -> Verbs {
        let matching = self
            .entries
            .iter()
            .filter(|(pattern, _)| pattern.matches(channel));
        let Some(best) = matching
            .clone()
            .map(|(pattern, _)| pattern.specificity())
            .max()
        else {
            return Verbs::NONE;
        };
        matching
            .filter(|(pattern, _)| pattern.specificity() == best)
            .fold(Verbs::NONE, |set, (_, verbs)| set.union(*verbs))
    }
}

/// The access of a request: its principal's grants, intersected with every
/// ceiling on the request.
pub fn effective(
    grants: &[Grant],
    subject: &Subject,
    ceilings: &[&Ceiling],
    channel: &str,
    now: i64,
) -> Access {
    let mut access = evaluate(grants, subject, channel, now);
    for ceiling in ceilings {
        let narrowed = access.verbs.intersect(ceiling.allows(channel));
        access.narrowed |= narrowed != access.verbs;
        access.verbs = narrowed;
    }
    access
}

/// Whether a request holds `verb` in at least one channel, existing or
/// not. Exact: access is the same everywhere in a region that no grant or
/// ceiling pattern divides, so one probe per pattern covers every region.
pub fn holds_somewhere(
    grants: &[Grant],
    subject: &Subject,
    ceilings: &[&Ceiling],
    verb: Verb,
    now: i64,
) -> bool {
    let patterns = grants
        .iter()
        .filter(|grant| grant.is_active(now))
        .map(|grant| &grant.pattern)
        .chain(
            ceilings
                .iter()
                .flat_map(|ceiling| ceiling.entries.iter().map(|(pattern, _)| pattern)),
        );
    std::iter::once(&Pattern::Board)
        .chain(patterns)
        .any(|pattern| {
            effective(grants, subject, ceilings, &probe(pattern), now)
                .verbs
                .contains(verb)
        })
}

/// A request that wants to change grants.
#[derive(Debug, Clone, Copy)]
pub struct Issuer<'a> {
    pub subject: &'a Subject,
    /// The profile's narrowing, if any. A derived token never gets here.
    pub ceilings: &'a [&'a Ceiling],
    /// The request came with a derived token.
    pub derived: bool,
}

/// Whether `subject` can hold authority from `grant` at `now`.
pub fn can_authorize(grant: &Grant, subject: &Subject, now: i64) -> bool {
    grant.is_active(now)
        && grant.grantee != Grantee::Everyone
        && grant.grantee.applies_to(subject)
        && grant.verbs.contains(Verb::GrantManage)
}

/// The grant held by `issuer` that gives authority at `pattern` over
/// `verbs`, preferring one that never expires, then the latest expiry.
///
/// Authority is not shadowed by narrower grants: any active grant to the
/// issuer (named or through a group, never `everyone`) whose pattern contains
/// `pattern` and which includes `grant.manage` and every verb in `verbs`.
pub fn authority<'a>(
    grants: &'a [Grant],
    issuer: &Issuer<'_>,
    pattern: &Pattern,
    verbs: Verbs,
    now: i64,
) -> Result<&'a Grant, GrantError> {
    if issuer.derived {
        return Err(GrantError::DerivedToken);
    }
    let probe = probe(pattern);
    let mut ceiling = Verbs::all();
    for limit in issuer.ceilings {
        ceiling = ceiling.intersect(limit.allows(&probe));
    }
    let needed = verbs.with(Verb::GrantManage);
    if !ceiling.contains_all(needed) {
        return Err(GrantError::NoAuthority {
            pattern: pattern.clone(),
            missing: needed.minus(ceiling),
        });
    }
    let held = grants.iter().filter(|grant| {
        can_authorize(grant, issuer.subject, now) && grant.pattern.contains(pattern)
    });
    let mut best: Option<&Grant> = None;
    let mut widest = Verbs::NONE;
    for grant in held {
        widest = widest.union(grant.verbs);
        if !grant.verbs.contains_all(needed) {
            continue;
        }
        let later = match (best.map(|b| b.expires_at), grant.expires_at) {
            (None, _) => true,
            (Some(None), _) => false,
            (Some(Some(_)), None) => true,
            (Some(Some(old)), Some(new)) => new > old,
        };
        if later {
            best = Some(grant);
        }
    }
    best.ok_or(GrantError::NoAuthority {
        pattern: pattern.clone(),
        missing: needed.minus(if widest.contains(Verb::GrantManage) {
            widest
        } else {
            Verbs::NONE
        }),
    })
}

/// Checks that `issuer` may add `grant`. Returns the grant that authorizes
/// it.
pub fn check_add<'a>(
    grants: &'a [Grant],
    issuer: &Issuer<'_>,
    grant: &Grant,
    now: i64,
) -> Result<&'a Grant, GrantError> {
    grant.validate()?;
    check_issue(
        grants,
        issuer,
        &grant.pattern,
        grant.verbs,
        grant.expires_at,
        now,
    )
}

pub fn check_issue<'a>(
    grants: &'a [Grant],
    issuer: &Issuer<'_>,
    pattern: &Pattern,
    verbs: Verbs,
    expires_at: Option<i64>,
    now: i64,
) -> Result<&'a Grant, GrantError> {
    let by = authority(grants, issuer, pattern, verbs, now)?;
    if let Some(limit) = by.expires_at {
        match expires_at {
            Some(end) if end <= limit => {}
            _ => return Err(GrantError::OutlivesAuthority { limit }),
        }
    }
    Ok(by)
}

/// Checks that `issuer` may remove the grant `id`. Returns the grant that
/// authorizes it.
///
/// Removing a grant can hand its grantee the verbs of the broader grants it
/// shadowed. So the authorizing grant must hold every verb of every other
/// active grant that contains the target's pattern and could share its
/// grantee, less the verbs of the target itself.
pub fn check_remove<'a>(
    grants: &'a [Grant],
    issuer: &Issuer<'_>,
    id: &str,
    now: i64,
) -> Result<&'a Grant, GrantError> {
    let target = grants
        .iter()
        .find(|grant| grant.id == id)
        .ok_or(GrantError::NoSuchGrant)?;
    let uncovered = grants
        .iter()
        .filter(|other| {
            other.id != target.id
                && other.is_active(now)
                && other.pattern.contains(&target.pattern)
                && other.grantee.overlaps(&target.grantee)
        })
        .fold(Verbs::NONE, |set, other| set.union(other.verbs))
        .minus(target.verbs);
    authority(grants, issuer, &target.pattern, uncovered, now)
}

/// Checks that `issuer` may give the grant `id` the verbs `verbs` and the end
/// `expires_at`. Returns the grant that authorizes it.
///
/// The changed grant must pass [`check_add`]. Bringing an active grant's end
/// forward is a delayed removal, so it must pass [`check_remove`] too.
pub fn check_change<'a>(
    grants: &'a [Grant],
    issuer: &Issuer<'_>,
    id: &str,
    verbs: Verbs,
    expires_at: Option<i64>,
    now: i64,
) -> Result<&'a Grant, GrantError> {
    let target = grants
        .iter()
        .find(|grant| grant.id == id)
        .ok_or(GrantError::NoSuchGrant)?;
    let changed = Grant {
        verbs,
        expires_at,
        ..target.clone()
    };
    let by = check_add(grants, issuer, &changed, now)?;
    let sooner = expires_at.is_some_and(|end| target.expires_at.is_none_or(|old| end < old));
    if sooner && target.is_active(now) {
        check_remove(grants, issuer, id, now)?;
    }
    Ok(by)
}

pub(crate) fn reaches_private(path: &str, pattern: &Pattern) -> bool {
    Pattern::Subtree(path.to_owned()).contains(pattern)
}

/// The grants that make `path` a private channel owned by `creator`, or
/// why it cannot be one. The caller checks that no channel at or under
/// `path` exists, and writes these with the channel in one transaction.
pub fn private_channel(
    grants: &[Grant],
    creator: &Issuer<'_>,
    path: &str,
    now: i64,
    ids: (String, String),
) -> Result<[Grant; 2], GrantError> {
    if creator.derived {
        return Err(GrantError::DerivedToken);
    }
    let access = effective(grants, creator.subject, creator.ceilings, path, now);
    if !access.verbs.contains(Verb::Create) {
        return Err(GrantError::NoAuthority {
            pattern: Pattern::Channel(path.to_owned()),
            missing: Verbs::NONE.with(Verb::Create),
        });
    }
    let closed = Pattern::Subtree(path.to_owned());
    if grants
        .iter()
        .any(|grant| grant.is_active(now) && reaches_private(path, &grant.pattern))
    {
        return Err(GrantError::AlreadyReached);
    }
    Ok([
        Grant {
            id: ids.0,
            pattern: closed.clone(),
            grantee: Grantee::Everyone,
            verbs: Verbs::NONE,
            expires_at: None,
        },
        Grant {
            id: ids.1,
            pattern: closed,
            grantee: Grantee::Principal(creator.subject.id.clone()),
            verbs: access.verbs.with(Verb::GrantManage),
            expires_at: None,
        },
    ])
}

/// `now` and each later moment at which one of `grants` ends. No access that
/// they decide changes between two of them.
fn moments<'a>(grants: impl Iterator<Item = &'a Grant>, now: i64) -> Vec<i64> {
    let mut moments: Vec<i64> = grants
        .filter_map(|grant| grant.expires_at)
        .filter(|end| *end > now)
        .collect();
    moments.push(now);
    moments.sort_unstable();
    moments.dedup();
    moments
}

/// Whose access a grant to `grantee` is about: the principal itself, a member
/// of the group with no grant of its own, or for everyone one of each kind.
pub fn subjects_of(grantee: &Grantee, principal: Option<&Subject>) -> Vec<Subject> {
    let anyone = |kind| Subject {
        id: "\0".to_owned(),
        kind,
    };
    match grantee {
        Grantee::Principal(_) => principal.cloned().into_iter().collect(),
        Grantee::Group(Group::People) => vec![anyone(ActorKind::Person)],
        Grantee::Group(Group::Agents) => vec![anyone(ActorKind::Agent)],
        Grantee::Group(Group::Services) => vec![anyone(ActorKind::Service)],
        Grantee::Everyone => [ActorKind::Person, ActorKind::Agent, ActorKind::Service]
            .map(anyone)
            .to_vec(),
    }
}

/// What a change does to one subject's access at the changed pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effect {
    pub before: Verbs,
    pub after: Verbs,
    /// Somewhere narrower inside the pattern the access afterwards is not
    /// `after`.
    pub varies: bool,
}

/// The grants before and after a change of grants at one pattern, indexed to
/// judge many subjects.
///
/// Only grants at the pattern differ between the two, and every other grant
/// that matches the pattern as a whole is at it or above it. So a subject's
/// access changes somewhere exactly when it changes at the pattern itself:
/// inside a narrower grant of its own or its group, it is the same before and
/// after.
#[derive(Debug)]
pub struct Comparison {
    probe: String,
    before: Side,
    after: Side,
}

impl Comparison {
    pub fn new(before: &[Grant], after: &[Grant], pattern: &Pattern) -> Self {
        Comparison {
            probe: probe(pattern),
            before: Side::new(before, pattern),
            after: Side::new(after, pattern),
        }
    }

    pub fn judge<'a>(&'a self, subject: &'a Subject, now: i64) -> Judged<'a> {
        let before = self.before.holding(subject);
        let after = self.after.holding(subject);
        let moments = moments(before.iter().chain(&after), now);
        Judged {
            comparison: self,
            subject,
            before,
            after,
            moments,
        }
    }
}

/// The grants of one side of a change that can decide access at the changed
/// pattern or inside it.
#[derive(Debug)]
struct Side {
    /// Those that match the whole pattern, by grantee.
    at: HashMap<Grantee, Vec<Grant>>,
    /// Those at narrower patterns, by grantee and pattern.
    inside: HashMap<Grantee, HashMap<Pattern, Vec<Grant>>>,
}

impl Side {
    fn new(grants: &[Grant], pattern: &Pattern) -> Self {
        let mut places: HashMap<(&Grantee, &Pattern), Vec<&Grant>> = HashMap::new();
        for grant in grants {
            if grant.pattern.contains(pattern) || pattern.contains(&grant.pattern) {
                places
                    .entry((&grant.grantee, &grant.pattern))
                    .or_default()
                    .push(grant);
            }
        }
        let mut side = Side {
            at: HashMap::new(),
            inside: HashMap::new(),
        };
        for ((grantee, place), mut here) in places {
            // Of the grants one grantee has at one pattern, one that adds no
            // verb to those that last longer never matters.
            here.sort_by_key(|grant| Reverse(grant.expires_at.unwrap_or(i64::MAX)));
            let mut held = None;
            here.retain(|grant| {
                let adds = held.is_none_or(|verbs: Verbs| !verbs.contains_all(grant.verbs));
                held = Some(held.unwrap_or(Verbs::NONE).union(grant.verbs));
                adds
            });
            let kept = here.into_iter().cloned();
            if place.contains(pattern) {
                side.at.entry(grantee.clone()).or_default().extend(kept);
            } else {
                side.inside
                    .entry(grantee.clone())
                    .or_default()
                    .insert(place.clone(), kept.collect());
            }
        }
        side
    }

    /// The grants to `subject` that match the whole pattern.
    fn holding(&self, subject: &Subject) -> Vec<Grant> {
        grantees_of(subject)
            .iter()
            .filter_map(|grantee| self.at.get(grantee))
            .flatten()
            .cloned()
            .collect()
    }

    /// Whether at a narrower pattern `subject` holds other verbs than
    /// `verbs` at the moment `at`.
    fn differs_inside(&self, subject: &Subject, at: i64, verbs: Verbs) -> bool {
        let closest = grantees_of(subject);
        let active = |grantee, place: &Pattern| {
            self.inside
                .get(grantee)
                .and_then(|places| places.get(place))
                .into_iter()
                .flatten()
                .filter(|grant| grant.is_active(at))
                .map(|grant| grant.verbs)
                .reduce(Verbs::union)
        };
        closest.iter().enumerate().any(|(n, grantee)| {
            self.inside.get(grantee).is_some_and(|places| {
                places.keys().any(|place| {
                    active(grantee, place).is_some_and(|held| held != verbs)
                        && closest[..n]
                            .iter()
                            .all(|closer| active(closer, place).is_none())
                })
            })
        })
    }
}

/// The grantees that reach `subject`, closest first.
fn grantees_of(subject: &Subject) -> Vec<Grantee> {
    let group = [Group::Agents, Group::People, Group::Services]
        .into_iter()
        .find(|group| group.has(subject.kind));
    std::iter::once(Grantee::Principal(subject.id.clone()))
        .chain(group.map(Grantee::Group))
        .chain([Grantee::Everyone])
        .collect()
}

/// One subject under a [`Comparison`].
#[derive(Debug)]
pub struct Judged<'a> {
    comparison: &'a Comparison,
    subject: &'a Subject,
    before: Vec<Grant>,
    after: Vec<Grant>,
    /// Now and each later moment at which its access can change.
    moments: Vec<i64>,
}

impl Judged<'_> {
    fn verbs(&self, grants: &[Grant], at: i64) -> Verbs {
        evaluate(grants, self.subject, &self.comparison.probe, at).verbs
    }

    fn effect(&self, before: Verbs, after: Verbs, at: i64) -> Effect {
        Effect {
            before,
            after,
            varies: self
                .comparison
                .after
                .differs_inside(self.subject, at, after),
        }
    }

    /// Whether `holds` of the verbs before and after the change, compared at
    /// the same moment, now or once a grant ends.
    pub fn ever(&self, holds: impl Fn(Verbs, Verbs) -> bool) -> bool {
        self.moments
            .iter()
            .any(|&at| holds(self.verbs(&self.before, at), self.verbs(&self.after, at)))
    }

    /// Whether the change gives `read` where there would be none, now or
    /// once a grant ends. An administrator's change that does so for
    /// themselves announces itself (Z9).
    pub fn opens_reading(&self) -> bool {
        self.ever(|was, is| !was.contains(Verb::Read) && is.contains(Verb::Read))
    }

    /// Whether the change alters the subject's access, now or later.
    pub fn affected(&self) -> bool {
        self.ever(|was, is| was != is)
    }

    /// The effect of the change at this moment.
    pub fn now(&self) -> Effect {
        let now = self.moments[0];
        self.effect(
            self.verbs(&self.before, now),
            self.verbs(&self.after, now),
            now,
        )
    }

    /// Each later moment at which the access without the change or with it
    /// stops being what it was just before, and the two from then on. A
    /// moment with no difference on either side of it is left out.
    pub fn later(&self) -> impl Iterator<Item = (i64, Effect)> + '_ {
        let pair = |at| (self.verbs(&self.before, at), self.verbs(&self.after, at));
        let mut last = pair(self.moments[0]);
        self.moments[1..].iter().filter_map(move |&at| {
            let (was, is) = pair(at);
            let (had, has) = std::mem::replace(&mut last, (was, is));
            let told = (was, is) != (had, has) && (was != is || had != has);
            told.then(|| (at, self.effect(was, is, at)))
        })
    }

    /// What happens to the subject under the grants after the change when the
    /// one that ends at `end` does. Nothing once it has ended.
    pub fn ending(&self, end: i64) -> Option<Effect> {
        (end > self.moments[0]).then(|| {
            self.effect(
                self.verbs(&self.after, end - 1),
                self.verbs(&self.after, end),
                end,
            )
        })
    }
}

/// Whether `issuer` could manage grants at `pattern` under `before` and cannot
/// under `after`, at the same moment, now or once a grant ends.
pub fn loses_manage(
    before: &[Grant],
    after: &[Grant],
    issuer: &Issuer<'_>,
    pattern: &Pattern,
    now: i64,
) -> bool {
    let manages = |grants, at| authority(grants, issuer, pattern, Verbs::NONE, at).is_ok();
    let reaching = before
        .iter()
        .chain(after)
        .filter(|grant| grant.pattern.contains(pattern));
    moments(
        reaching.filter(|grant| grant.grantee.applies_to(issuer.subject)),
        now,
    )
    .into_iter()
    .any(|at| manages(before, at) && !manages(after, at))
}

/// The moment from which a change at `pattern` leaves nobody managing the
/// whole board, when somebody otherwise would: `now` if at once. Only grants
/// to a grantee that `counts` manage anything here.
pub fn unmanaged_from(
    before: &[Grant],
    after: &[Grant],
    pattern: &Pattern,
    now: i64,
    counts: impl Fn(&Grantee) -> bool,
) -> Option<i64> {
    let managed_until = |grants: &[Grant]| {
        grants
            .iter()
            .filter(|grant| {
                grant.pattern == Pattern::Board
                    && grant.grantee != Grantee::Everyone
                    && grant.verbs.contains(Verb::GrantManage)
                    && counts(&grant.grantee)
            })
            .map(|grant| grant.expires_at.unwrap_or(i64::MAX))
            .max()
            .unwrap_or(i64::MIN)
    };
    let from = managed_until(after).max(now);
    (*pattern == Pattern::Board && managed_until(before) > from).then_some(from)
}

/// A channel name standing for a channel in `pattern`'s region that no
/// narrower pattern matches. It contains a NUL, which no real channel does.
pub(crate) fn probe(pattern: &Pattern) -> String {
    match pattern {
        Pattern::Board => "\0".to_owned(),
        Pattern::Subtree(path) => format!("{path}/\0"),
        Pattern::Channel(path) => path.clone(),
    }
}

/// Why a grant, a ceiling or a change of grants was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantError {
    UnknownVerb(String),
    NoneWithOthers,
    BadPattern(String),
    EveryoneOnlyNone,
    EveryoneNeverExpires,
    DerivedToken,
    NoAuthority { pattern: Pattern, missing: Verbs },
    OutlivesAuthority { limit: i64 },
    NoSuchGrant,
    AlreadyReached,
}

impl fmt::Display for GrantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GrantError::UnknownVerb(word) if word.is_empty() => {
                f.write_str("no verbs given; use none to give nothing")
            }
            GrantError::UnknownVerb(word) => write!(f, "unknown verb {word:?}"),
            GrantError::NoneWithOthers => f.write_str("none cannot be combined with other verbs"),
            GrantError::BadPattern(why) => write!(f, "invalid pattern: {why}"),
            GrantError::EveryoneOnlyNone => {
                f.write_str("a grant to everyone can only be none; grant to a group to open access")
            }
            GrantError::EveryoneNeverExpires => {
                f.write_str("a grant to everyone closes channels and cannot expire")
            }
            GrantError::DerivedToken => {
                f.write_str("a derived token cannot change grants or create private channels")
            }
            GrantError::NoAuthority { pattern, missing } if missing.is_empty() => {
                write!(f, "no grant gives you grant.manage at {pattern}")
            }
            GrantError::NoAuthority { pattern, missing } => {
                write!(f, "you do not hold {missing} at {pattern}")
            }
            GrantError::OutlivesAuthority { limit } => write!(
                f,
                "the grant that authorizes this expires; the new grant must expire by then ({})",
                crate::time::rfc3339_from_ms(*limit)
            ),
            GrantError::NoSuchGrant => f.write_str("no such grant"),
            GrantError::AlreadyReached => f.write_str(
                "a grant already applies at or under this path; a private channel must start with none",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(_: &str) -> Result<(), &'static str> {
        Ok(())
    }

    fn pattern(raw: &str) -> Pattern {
        Pattern::parse(raw, ok).unwrap()
    }

    fn verbs(raw: &str) -> Verbs {
        Verbs::parse(raw).unwrap()
    }

    fn grantee(raw: &str) -> Grantee {
        match raw {
            "everyone" => Grantee::Everyone,
            other => Group::parse(other)
                .map(Grantee::Group)
                .unwrap_or_else(|| Grantee::Principal(other.to_owned())),
        }
    }

    /// Grants from lines of `pattern grantee verbs [expires]`.
    fn table(text: &str) -> Vec<Grant> {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .enumerate()
            .map(|(n, line)| {
                let words: Vec<&str> = line.split_whitespace().collect();
                Grant {
                    id: format!("g{n}"),
                    pattern: pattern(words[0]),
                    grantee: grantee(words[1]),
                    verbs: verbs(words[2]),
                    expires_at: words.get(3).map(|end| end.parse().unwrap()),
                }
            })
            .collect()
    }

    fn agent(id: &str) -> Subject {
        Subject {
            id: id.to_owned(),
            kind: ActorKind::Agent,
        }
    }

    fn person(id: &str) -> Subject {
        Subject {
            id: id.to_owned(),
            kind: ActorKind::Person,
        }
    }

    fn access(grants: &[Grant], subject: &Subject, channel: &str) -> String {
        evaluate(grants, subject, channel, 0).verbs.to_string()
    }

    fn issuer(subject: &Subject) -> Issuer<'_> {
        Issuer {
            subject,
            ceilings: &[],
            derived: false,
        }
    }

    const SPEC: &str = "
        *        agents     read,post
        build/   worker-1   read,post,task.claim
        hr/      everyone   none
        hr/      hr-bot     read
    ";

    #[test]
    fn the_spec_example() {
        let grants = table(SPEC);
        assert_eq!(
            access(&grants, &agent("worker-1"), "build/api"),
            "read,post,task.claim"
        );
        assert_eq!(
            access(&grants, &agent("worker-2"), "build/api"),
            "read,post"
        );
        assert_eq!(access(&grants, &agent("worker-1"), "hr/payroll"), "none");
        assert_eq!(access(&grants, &agent("hr-bot"), "hr/payroll"), "read");
        assert_eq!(access(&grants, &agent("hr-bot"), "hr"), "read");
        assert_eq!(access(&grants, &person("ada"), "build/api"), "none");
    }

    #[test]
    fn the_winning_set_replaces_broader_ones() {
        let grants = table(
            "
            *        worker-1   read,post
            build/   worker-1   read
            ",
        );
        assert_eq!(access(&grants, &agent("worker-1"), "build/api"), "read");
        assert_eq!(access(&grants, &agent("worker-1"), "docs"), "read,post");
    }

    #[test]
    fn specificity_orders_exact_then_longest_subtree_then_board() {
        let grants = table(
            "
            *            a   read
            build/       a   read,post
            build/api/   a   read,react
            build/api    a   read,label
            ",
        );
        let a = agent("a");
        assert_eq!(access(&grants, &a, "build/api"), "read,label");
        assert_eq!(access(&grants, &a, "build/api/v2"), "read,react");
        assert_eq!(access(&grants, &a, "build/web"), "read,post");
        assert_eq!(access(&grants, &a, "build"), "read,post");
        assert_eq!(access(&grants, &a, "docs"), "read");
    }

    #[test]
    fn a_subtree_is_not_a_string_prefix() {
        let grants = table("build/ a read");
        assert_eq!(access(&grants, &agent("a"), "builder"), "none");
        assert_eq!(access(&grants, &agent("a"), "build"), "read");
        assert!(!pattern("build/").contains(&pattern("builder/x")));
        assert!(!pattern("build/").contains(&pattern("builder")));
    }

    #[test]
    fn closeness_breaks_ties_at_one_pattern() {
        let grants = table(
            "
            build/   everyone   none
            build/   agents     read
            build/   a          read,post
            ",
        );
        assert_eq!(access(&grants, &agent("a"), "build/x"), "read,post");
        assert_eq!(access(&grants, &agent("b"), "build/x"), "read");
        assert_eq!(access(&grants, &person("p"), "build/x"), "none");
    }

    #[test]
    fn pattern_beats_closeness() {
        let grants = table(
            "
            *        a          all
            build/   everyone   none
            ",
        );
        assert_eq!(access(&grants, &agent("a"), "build/x"), "none");
    }

    #[test]
    fn ties_add_up_and_none_adds_nothing() {
        let grants = table(
            "
            build/   agents   none
            build/   agents   read
            build/   a        post
            build/   a        react
            ",
        );
        assert_eq!(access(&grants, &agent("a"), "build/x"), "post,react");
        assert_eq!(access(&grants, &agent("b"), "build/x"), "read");
    }

    #[test]
    fn no_grant_means_no_access() {
        let access = evaluate(&[], &agent("a"), "x", 0);
        assert!(access.verbs.is_empty());
        assert!(access.deciding.is_empty());
    }

    #[test]
    fn an_expired_grant_stops_applying_and_a_broader_one_decides() {
        let grants = table(
            "
            *        a   read
            build/   a   read,post   100
            ",
        );
        let a = agent("a");
        assert_eq!(
            evaluate(&grants, &a, "build/x", 99).verbs,
            verbs("read,post")
        );
        assert_eq!(evaluate(&grants, &a, "build/x", 100).verbs, verbs("read"));
        assert_eq!(evaluate(&grants, &a, "build/x", 100).deciding, ["g0"]);
    }

    #[test]
    fn shorthands_and_their_limits() {
        assert_eq!(verbs("task").to_string(), "task.create,task.claim");
        assert_eq!(verbs("all"), Verbs::all());
        assert_eq!(verbs("none"), Verbs::NONE);
        let manage = verbs("manage");
        assert!(!manage.contains(Verb::TaskManage));
        assert!(!manage.contains(Verb::Approve));
        assert!(manage.contains(Verb::GrantManage));
        assert_eq!(Verbs::parse("none,read"), Err(GrantError::NoneWithOthers));
        assert!(Verbs::parse("rede").is_err());
        assert!(Verbs::parse("").is_err());
        assert_eq!(verbs(&Verbs::all().to_string()), Verbs::all());
    }

    #[test]
    fn everyone_is_only_ever_closed_and_forever() {
        let mut grant = table("hr/ everyone none")[0].clone();
        assert_eq!(grant.validate(), Ok(()));
        grant.verbs = verbs("read");
        assert_eq!(grant.validate(), Err(GrantError::EveryoneOnlyNone));
        grant.verbs = Verbs::NONE;
        grant.expires_at = Some(5);
        assert_eq!(grant.validate(), Err(GrantError::EveryoneNeverExpires));
    }

    #[test]
    fn ceilings_narrow_and_never_widen() {
        let grants = table("* worker all");
        let profile = Ceiling {
            entries: vec![(pattern("build/"), verbs("read,post,label,task.claim"))],
        };
        let token = Ceiling {
            entries: vec![
                (pattern("build/"), verbs("read,post")),
                (pattern("build/secret"), verbs("none")),
            ],
        };
        let w = agent("worker");
        let at = |channel| effective(&grants, &w, &[&profile, &token], channel, 0);
        assert_eq!(at("build/api").verbs, verbs("read,post"));
        assert!(at("build/api").narrowed);
        assert_eq!(at("build/secret").verbs, Verbs::NONE);
        assert_eq!(at("docs").verbs, Verbs::NONE);
        // A ceiling wider than the grants adds nothing.
        let narrow = table("build/ worker read");
        let wide = Ceiling {
            entries: vec![(pattern("*"), Verbs::all())],
        };
        assert_eq!(
            effective(&narrow, &w, &[&wide], "build/x", 0).verbs,
            verbs("read")
        );
        assert_eq!(
            effective(&narrow, &w, &[&wide], "docs", 0).verbs,
            Verbs::NONE
        );
    }

    #[test]
    fn granting_needs_authority_holding_every_verb() {
        let grants = table(
            "
            *        admin   all
            build/   lead    read,post,task,grant.manage
            build/   other   read,post
            ",
        );
        let lead = agent("lead");
        let new = |text: &str| table(text).remove(0);
        // Within its subtree and its verbs: allowed, under its own grant.
        let by = check_add(
            &grants,
            &issuer(&lead),
            &new("build/api w read,task.claim"),
            0,
        )
        .unwrap();
        assert_eq!(by.id, "g1");
        // More than it holds.
        assert_eq!(
            check_add(&grants, &issuer(&lead), &new("build/ w read,delete"), 0),
            Err(GrantError::NoAuthority {
                pattern: pattern("build/"),
                missing: verbs("delete"),
            })
        );
        // Outside its subtree.
        assert!(check_add(&grants, &issuer(&lead), &new("docs/ w read"), 0).is_err());
        assert!(check_add(&grants, &issuer(&lead), &new("* w read"), 0).is_err());
        // No grant.manage at all.
        assert!(check_add(&grants, &issuer(&agent("other")), &new("build/x w read"), 0).is_err());
    }

    #[test]
    fn authority_is_not_shadowed_by_narrower_grants() {
        let grants = table(
            "
            *     admin      all
            hr/   everyone   none
            hr/   hr-bot     read
            ",
        );
        let admin = person("admin");
        assert_eq!(access(&grants, &admin, "hr/payroll"), "none");
        let me = table("hr/ admin read").remove(0);
        assert!(check_add(&grants, &issuer(&admin), &me, 0).is_ok());
        let opens = |new: Grant| {
            let after = [grants.clone(), vec![new]].concat();
            Comparison::new(&grants, &after, &pattern("hr/"))
                .judge(&admin, 0)
                .opens_reading()
        };
        assert!(opens(me));
        // A grant to someone else opens nothing for the admin.
        assert!(!opens(table("hr/ hr-bot-2 read").remove(0)));
    }

    #[test]
    fn a_grant_cannot_outlive_its_authority() {
        let grants = table(
            "
            build/   lead   read,grant.manage   1000
            ",
        );
        let lead = agent("lead");
        let mut new = table("build/ w read").remove(0);
        assert_eq!(
            check_add(&grants, &issuer(&lead), &new, 0),
            Err(GrantError::OutlivesAuthority { limit: 1000 })
        );
        new.expires_at = Some(1000);
        assert!(check_add(&grants, &issuer(&lead), &new, 0).is_ok());
        // Once the authority has expired, there is none.
        assert!(check_add(&grants, &issuer(&lead), &new, 1000).is_err());
    }

    #[test]
    fn authority_and_expiry_are_judged_without_a_grantee() {
        let grants = table("build/ lead read,grant.manage 1000");
        let lead = agent("lead");
        let issue = |at: &str, expires_at| {
            check_issue(
                &grants,
                &issuer(&lead),
                &pattern(at),
                verbs("read"),
                expires_at,
                0,
            )
        };
        assert_eq!(issue("build/", Some(1000)).unwrap().id, "g0");
        assert_eq!(
            issue("build/", None),
            Err(GrantError::OutlivesAuthority { limit: 1000 })
        );
        assert!(matches!(
            issue("docs/", Some(1000)),
            Err(GrantError::NoAuthority { .. })
        ));
    }

    #[test]
    fn the_longest_lived_authority_is_used() {
        let grants = table(
            "
            build/   lead   read,grant.manage   1000
            *        lead   read,grant.manage
            ",
        );
        let new = table("build/x w read").remove(0);
        assert_eq!(
            check_add(&grants, &issuer(&agent("lead")), &new, 0)
                .unwrap()
                .id,
            "g1"
        );
    }

    #[test]
    fn derived_tokens_and_narrowed_profiles_cannot_change_grants() {
        let grants = table("* admin all");
        let admin = agent("admin");
        let new = table("build/ w read").remove(0);
        let derived = Issuer {
            subject: &admin,
            ceilings: &[],
            derived: true,
        };
        assert_eq!(
            check_add(&grants, &derived, &new, 0),
            Err(GrantError::DerivedToken)
        );
        let profile = Ceiling {
            entries: vec![(pattern("*"), verbs("read,post"))],
        };
        let narrowed = Issuer {
            subject: &admin,
            ceilings: &[&profile],
            derived: false,
        };
        assert!(check_add(&grants, &narrowed, &new, 0).is_err());
    }

    #[test]
    fn everyone_grants_give_no_authority() {
        // Only none is allowed for everyone anyway; authority never comes
        // from a grant to everyone.
        let grants = table("hr/ everyone none");
        assert!(authority(
            &grants,
            &issuer(&agent("a")),
            &pattern("hr/"),
            Verbs::NONE,
            0
        )
        .is_err());
    }

    #[test]
    fn removing_needs_authority_at_the_pattern() {
        let grants = table(
            "
            build/   lead       read,grant.manage
            build/   everyone   none
            *        agents     read
            ",
        );
        let lead = agent("lead");
        assert!(check_remove(&grants, &issuer(&lead), "g1", 0).is_ok());
        assert!(check_remove(&grants, &issuer(&lead), "g2", 0).is_err());
        assert_eq!(
            check_remove(&grants, &issuer(&lead), "nope", 0),
            Err(GrantError::NoSuchGrant)
        );
    }

    #[test]
    fn removing_cannot_hand_out_verbs_the_remover_lacks() {
        let grants = table(
            "
            *        agents   read,post,delete
            build/   agents   read
            build/   lead     read,grant.manage
            ",
        );
        let lead = agent("lead");
        // Lead cannot grant post in build/ ...
        let new = Grant {
            id: "new".into(),
            pattern: pattern("build/"),
            grantee: grantee("lead"),
            verbs: verbs("post"),
            expires_at: None,
        };
        assert!(check_add(&grants, &issuer(&lead), &new, 0).is_err());
        // ... so it cannot remove the grant that shadows post and delete.
        assert!(matches!(
            check_remove(&grants, &issuer(&lead), "g1", 0),
            Err(GrantError::NoAuthority { .. })
        ));
        // An administrator holding everything may.
        let mut with_admin = grants.clone();
        with_admin.push(Grant {
            id: "root".into(),
            pattern: pattern("*"),
            grantee: grantee("boss"),
            verbs: Verbs::all(),
            expires_at: None,
        });
        assert!(check_remove(&with_admin, &issuer(&agent("boss")), "g1", 0).is_ok());
        // A named principal may be in the group, so that still counts.
        let named = table(
            "
            *        other    read,post,delete
            build/   agents   read
            build/   lead     read,grant.manage
            ",
        );
        assert!(check_remove(&named, &issuer(&lead), "g1", 0).is_err());
        // Two different groups cannot overlap.
        let groups = table(
            "
            *        people   read,post,delete
            build/   agents   read
            build/   lead     read,grant.manage
            ",
        );
        assert!(check_remove(&groups, &issuer(&lead), "g1", 0).is_ok());
        // Grants to different named principals cannot overlap.
        let apart = table(
            "
            *        other    read,post,delete
            build/   someone  read
            build/   lead     read,grant.manage
            ",
        );
        assert!(check_remove(&apart, &issuer(&lead), "g1", 0).is_ok());
    }

    #[test]
    fn changing_takes_what_adding_the_result_takes() {
        let grants = table(
            "
            build/   lead     read,post,grant.manage
            build/   w        read
            ",
        );
        let lead = agent("lead");
        let change = |id, to: &str| {
            check_change(&grants, &issuer(&lead), id, verbs(to), None, 0).map(|by| by.id.clone())
        };
        assert_eq!(change("g1", "read,post"), Ok("g0".to_owned()));
        assert_eq!(
            change("g1", "read,delete"),
            Err(GrantError::NoAuthority {
                pattern: pattern("build/"),
                missing: verbs("delete"),
            })
        );
        assert_eq!(change("nope", "read"), Err(GrantError::NoSuchGrant));
        let closed = table("hr/ everyone none\n * lead all");
        assert_eq!(
            check_change(&closed, &issuer(&lead), "g0", verbs("read"), None, 0),
            Err(GrantError::EveryoneOnlyNone)
        );
    }

    #[test]
    fn bringing_an_end_forward_takes_what_removing_takes() {
        let grants = table(
            "
            *        agents   read,post,delete
            build/   agents   read             100
            build/   lead     read,grant.manage
            ",
        );
        let lead = agent("lead");
        let change = |end, now| {
            check_change(&grants, &issuer(&lead), "g1", verbs("read"), end, now).map(|_| ())
        };
        assert!(matches!(
            change(Some(50), 0),
            Err(GrantError::NoAuthority { .. })
        ));
        assert_eq!(change(Some(100), 0), Ok(()));
        assert_eq!(change(Some(200), 0), Ok(()));
        assert_eq!(change(None, 0), Ok(()));
        // An expired grant is not removed by ending it sooner.
        assert_eq!(change(Some(50), 100), Ok(()));
    }

    #[test]
    fn a_manager_cannot_extend_the_authority_it_changes() {
        let grants = table("build/ lead read,grant.manage 1000");
        let lead = agent("lead");
        let change = |end| {
            check_change(
                &grants,
                &issuer(&lead),
                "g0",
                verbs("read,grant.manage"),
                end,
                0,
            )
            .map(|_| ())
        };
        for end in [None, Some(1001)] {
            assert_eq!(
                change(end),
                Err(GrantError::OutlivesAuthority { limit: 1000 })
            );
        }
        assert_eq!(change(Some(1000)), Ok(()));
        assert_eq!(change(Some(500)), Ok(()));
    }

    fn shown(effect: &Effect) -> String {
        format!("{} > {}", effect.before, effect.after)
    }

    #[test]
    fn the_effect_is_the_access_at_the_changed_pattern() {
        let before = table(
            "
            *            a   read,post
            build/api    b   read
            build/web/   agents   react
            ",
        );
        let after = [before.clone(), table("build/ a read")].concat();
        let a = agent("a");
        let found = Comparison::new(&before, &after, &pattern("build/"))
            .judge(&a, 0)
            .now();
        assert_eq!(shown(&found), "read,post > read");
        // The group's grant at build/web/ is closer to the channels there.
        assert!(found.varies);
    }

    #[test]
    fn a_group_is_shown_as_a_member_with_no_grant_of_its_own() {
        let before = table("hr/ everyone none\n hr/ agents read");
        let after = table("hr/ everyone none");
        let changed = Comparison::new(&before, &after, &pattern("hr/"));
        let of = |who| -> Vec<String> {
            subjects_of(&grantee(who), None)
                .iter()
                .map(|subject| shown(&changed.judge(subject, 0).now()))
                .collect()
        };
        assert_eq!(of("agents"), ["read > none"]);
        assert_eq!(
            of("everyone"),
            ["none > none", "read > none", "none > none"]
        );
    }

    fn leaves_unmanaged(before: &[Grant], after: &[Grant], pattern: &Pattern, now: i64) -> bool {
        unmanaged_from(before, after, pattern, now, |_| true).is_some()
    }

    #[test]
    fn losing_authority_is_noticed_now_or_when_the_grant_ends() {
        let grants = table("* boss all\n build/ lead read,grant.manage");
        let boss = person("boss");
        let without = &grants[1..];
        let loses = |after: &[Grant]| {
            (
                loses_manage(&grants, after, &issuer(&boss), &Pattern::Board, 0),
                leaves_unmanaged(&grants, after, &Pattern::Board, 0),
            )
        };
        assert_eq!(loses(without), (true, true));
        assert_eq!(loses(&grants), (false, false));
        let mut ending = grants.clone();
        ending[0].expires_at = Some(100);
        assert_eq!(loses(&ending), (true, true));
        let other = [ending.clone(), table("* other grant.manage")].concat();
        assert!(!leaves_unmanaged(&other, &other, &Pattern::Board, 0));
        assert!(!leaves_unmanaged(&grants, without, &pattern("build/"), 0));
        // Another manager only until a later moment.
        let brief = table("* boss all\n * other all 60");
        assert!(leaves_unmanaged(&brief, &brief[1..], &Pattern::Board, 0));
    }

    #[test]
    fn an_end_leaves_the_board_unmanaged_only_when_it_comes_sooner() {
        let leaves = |before: &str, after: &str| {
            leaves_unmanaged(&table(before), &table(after), &Pattern::Board, 10)
        };
        // An end where there was none, then brought forward.
        assert!(leaves("* boss all", "* boss all 100"));
        assert!(leaves("* boss all 100", "* boss all 50"));
        // Every manager ends already, and the change only puts that off.
        assert!(!leaves("* boss all 50", "* boss all 100"));
        assert!(!leaves("* boss all 50", "* boss all"));
        // Another manager lasts longer, or less long, than the new end.
        assert!(!leaves(
            "* boss all 100\n * other all 200",
            "* boss all 50\n * other all 200"
        ));
        assert!(leaves(
            "* boss all\n * other all 60",
            "* boss all 100\n * other all 60"
        ));
        // A manager that has already ended does not count.
        assert!(leaves(
            "* boss all\n * other all 5",
            "* boss all 100\n * other all 5"
        ));
    }

    #[test]
    fn a_board_is_unmanaged_from_the_end_of_its_last_manager() {
        let from = |before: &str, after: &str| {
            unmanaged_from(&table(before), &table(after), &Pattern::Board, 1, |_| true)
        };
        // Ada manages for good and Grace until a day, before each change.
        for (grace, after, expected) in [
            (30, "* ada all 7\n * grace all 30", 30),
            (1, "* ada all 30\n * grace all 1", 30),
            (10, "* ada read\n * grace all 10", 10),
            (10, "* grace all 10", 10),
        ] {
            let before = format!("* ada all\n * grace all {grace}");
            assert_eq!(from(&before, after), Some(expected), "{after}");
        }
        assert_eq!(
            from(
                "* ada all\n * ada read 2\n * grace all 10",
                "* ada post,grant.manage 30\n * ada read 2\n * grace all 10"
            ),
            Some(30)
        );
        // At once when nobody else is left, or the others have ended.
        assert_eq!(from("* ada all", "* ada read"), Some(1));
        assert_eq!(from("* ada all\n * grace all 1", "* grace all 1"), Some(1));
        assert_eq!(from("* ada all", "* ada all"), None);
    }

    #[test]
    fn a_manager_that_does_not_count_keeps_no_board_managed() {
        let before = table("* ada all\n * gone all\n * services all");
        let after = &before[1..];
        let from = |counts: &dyn Fn(&Grantee) -> bool| {
            unmanaged_from(&before, after, &Pattern::Board, 1, counts)
        };
        assert_eq!(from(&|_| true), None);
        assert_eq!(from(&|who| *who == grantee("ada")), Some(1));
    }

    #[test]
    fn reading_that_starts_or_stops_later_counts() {
        let boss = person("boss");
        let before = table("* boss all\n hr/ boss none");
        let mut after = before.clone();
        after[1].expires_at = Some(50);
        let hr = pattern("hr/");
        let loses = |was: Verbs, is: Verbs| was.contains(Verb::Read) && !is.contains(Verb::Read);
        let there = Comparison::new(&before, &after, &hr);
        assert!(there.judge(&boss, 0).opens_reading());
        assert!(!there.judge(&boss, 0).ever(loses));
        assert!(Comparison::new(&after, &before, &hr)
            .judge(&boss, 0)
            .ever(loses));
        assert!(there.judge(&boss, 0).affected());
        assert!(!there.judge(&person("p"), 0).affected());
        let later = there.judge(&boss, 0).later().next().unwrap();
        assert_eq!((later.0, shown(&later.1)), (50, "none > all".to_owned()));
        // A closing grant removed under one that ends.
        let before = table("* boss all\n ops/ everyone none\n ops/ boss none 50");
        let after = [before[0].clone(), before[2].clone()];
        assert!(Comparison::new(&before, &after, &pattern("ops/"))
            .judge(&boss, 0)
            .opens_reading());
    }

    #[test]
    fn an_ending_grant_says_what_follows_it() {
        let after = table("* a read,post\n build/ a read 50\n build/api a read");
        let a = agent("a");
        let changed = Comparison::new(&after, &after, &pattern("build/"));
        let found = changed.judge(&a, 0).ending(50).unwrap();
        assert_eq!(shown(&found), "read > read,post");
        assert!(found.varies);
        assert!(changed.judge(&a, 50).ending(50).is_none());
    }

    #[test]
    fn an_effect_says_when_a_narrower_grant_differs() {
        let varies = |grants: &str| {
            let before = table(grants);
            let after = [before.clone(), table("* a read")].concat();
            let a = agent("a");
            Comparison::new(&before, &after, &Pattern::Board)
                .judge(&a, 0)
                .now()
                .varies
        };
        assert!(varies("build/api a post"));
        assert!(varies("build/api agents post"));
        assert!(!varies("build/api a read"));
        assert!(!varies("build/api p post"));
        // The group's grant there is behind the subject's own.
        assert!(!varies("build/api a read\n build/api agents post"));
    }

    #[test]
    fn grants_that_add_nothing_to_longer_ones_change_no_outcome() {
        let before = table("* a read 90\n * a read 40\n * a post 60\n * a none 70");
        let after = [before.clone(), table("* a react")].concat();
        let a = agent("a");
        let changed = Comparison::new(&before, &after, &Pattern::Board);
        for now in [0, 39, 40, 59, 60, 89, 90] {
            let effect = changed.judge(&a, now).now();
            assert_eq!(effect.before, evaluate(&before, &a, "x", now).verbs);
            assert_eq!(effect.after, evaluate(&after, &a, "x", now).verbs);
        }
    }

    #[test]
    fn a_private_channel_closes_and_admits_its_creator() {
        let grants = table(
            "
            *          agents   read,post,create
            ops/inner  b        read
            ",
        );
        let a = agent("a");
        let b = agent("b");
        let made =
            private_channel(&grants, &issuer(&a), "plans", 0, ("p0".into(), "p1".into())).unwrap();
        let mut after = grants.clone();
        after.extend(made.iter().cloned());
        assert_eq!(access(&after, &a, "plans"), "read,post,create,grant.manage");
        assert_eq!(
            access(&after, &a, "plans/q3"),
            "read,post,create,grant.manage"
        );
        assert_eq!(access(&after, &b, "plans"), "none");
        assert_eq!(access(&after, &b, "planning"), "read,post,create");
        // The owner can admit someone with up to its own verbs.
        let admit = table("plans/ b read,post").remove(0);
        assert!(check_add(&after, &issuer(&a), &admit, 0).is_ok());
        let too_much = table("plans/ b read,delete").remove(0);
        assert!(check_add(&after, &issuer(&a), &too_much, 0).is_err());
        // Not where a grant already reaches, and not without create.
        assert_eq!(
            private_channel(&grants, &issuer(&a), "ops", 0, ("x".into(), "y".into())),
            Err(GrantError::AlreadyReached)
        );
        assert!(private_channel(
            &grants,
            &issuer(&a),
            "ops/inner",
            0,
            ("x".into(), "y".into())
        )
        .is_err());
        assert!(private_channel(
            &grants,
            &issuer(&person("p")),
            "plans",
            0,
            ("x".into(), "y".into())
        )
        .is_err());
    }

    #[test]
    fn holding_a_verb_somewhere_sees_through_narrower_grants_and_ceilings() {
        let grants = table(
            "
            *        a          read
            hr/      everyone   none
            ops/x    b          read
            ",
        );
        assert!(holds_somewhere(&grants, &agent("a"), &[], Verb::Read, 0));
        assert!(holds_somewhere(&grants, &agent("b"), &[], Verb::Read, 0));
        assert!(!holds_somewhere(&grants, &agent("c"), &[], Verb::Read, 0));
        assert!(!holds_somewhere(&grants, &agent("a"), &[], Verb::Post, 0));
        let wide = table("* w all");
        let narrow = Ceiling {
            entries: vec![(pattern("build/"), verbs("read"))],
        };
        assert!(holds_somewhere(
            &wide,
            &agent("w"),
            &[&narrow],
            Verb::Read,
            0
        ));
        assert!(!holds_somewhere(
            &wide,
            &agent("w"),
            &[&narrow],
            Verb::Post,
            0
        ));
    }

    #[test]
    fn the_upgrade_grants_keep_todays_access() {
        let grants = table(
            "
            *   agents   read,post,react,label,create,task
            *   people   read,post,react,label,create,task
            ",
        );
        for subject in [agent("a"), person("p")] {
            let verbs = evaluate(&grants, &subject, "any/channel", 0).verbs;
            assert!(verbs.contains_all(Verbs::of(&[
                Verb::Read,
                Verb::Post,
                Verb::React,
                Verb::Label,
                Verb::Create,
                Verb::TaskCreate,
                Verb::TaskClaim
            ])));
            assert!(!verbs.contains(Verb::TaskManage));
            assert!(!verbs.contains(Verb::GrantManage));
        }
        let service = Subject {
            id: "s".into(),
            kind: ActorKind::Service,
        };
        assert_eq!(access(&grants, &service, "x"), "none");
    }

    mod properties {
        use super::*;
        use proptest::prelude::*;

        const SEGMENTS: [&str; 4] = ["a", "ab", "b", "c"];

        fn path() -> impl Strategy<Value = String> {
            prop::collection::vec(prop::sample::select(SEGMENTS.to_vec()), 1..4)
                .prop_map(|parts| parts.join("/"))
        }

        fn any_pattern() -> impl Strategy<Value = Pattern> {
            prop_oneof![
                Just(Pattern::Board),
                path().prop_map(Pattern::Subtree),
                path().prop_map(Pattern::Channel),
            ]
        }

        fn any_verbs() -> impl Strategy<Value = Verbs> {
            (0u32..(1 << Verb::ALL.len())).prop_map(Verbs)
        }

        const IDS: [&str; 3] = ["p1", "p2", "p3"];

        fn any_grantee() -> impl Strategy<Value = Grantee> {
            prop_oneof![
                prop::sample::select(IDS.to_vec()).prop_map(|id| Grantee::Principal(id.to_owned())),
                Just(Grantee::Group(Group::Agents)),
                Just(Grantee::Group(Group::People)),
                Just(Grantee::Everyone),
            ]
        }

        fn any_grants() -> impl Strategy<Value = Vec<Grant>> {
            prop::collection::vec(
                (
                    any_pattern(),
                    any_grantee(),
                    any_verbs(),
                    prop::option::of(1i64..20),
                ),
                0..10,
            )
            .prop_map(|rows| {
                rows.into_iter()
                    .enumerate()
                    .map(|(n, (pattern, grantee, verbs, expires_at))| {
                        let everyone = grantee == Grantee::Everyone;
                        Grant {
                            id: format!("g{n}"),
                            pattern,
                            grantee,
                            verbs: if everyone { Verbs::NONE } else { verbs },
                            expires_at: if everyone { None } else { expires_at },
                        }
                    })
                    .collect()
            })
        }

        fn any_subject() -> impl Strategy<Value = Subject> {
            (
                prop::sample::select(IDS.to_vec()),
                prop::sample::select(vec![
                    ActorKind::Agent,
                    ActorKind::Person,
                    ActorKind::Service,
                ]),
            )
                .prop_map(|(id, kind)| Subject {
                    id: id.to_owned(),
                    kind,
                })
        }

        fn any_ceiling() -> impl Strategy<Value = Ceiling> {
            prop::collection::vec((any_pattern(), any_verbs()), 0..4)
                .prop_map(|entries| Ceiling { entries })
        }

        proptest! {
            #[test]
            fn ceilings_only_narrow(
                grants in any_grants(),
                subject in any_subject(),
                ceilings in prop::collection::vec(any_ceiling(), 0..3),
                channel in path(),
                now in 0i64..25,
            ) {
                let refs: Vec<&Ceiling> = ceilings.iter().collect();
                let plain = evaluate(&grants, &subject, &channel, now).verbs;
                let limited = effective(&grants, &subject, &refs, &channel, now).verbs;
                prop_assert!(plain.contains_all(limited));
                for ceiling in &ceilings {
                    prop_assert!(ceiling.allows(&channel).contains_all(limited));
                }
            }

            #[test]
            fn deciding_grants_apply_match_are_active_and_tie(
                grants in any_grants(),
                subject in any_subject(),
                channel in path(),
                now in 0i64..25,
            ) {
                let access = evaluate(&grants, &subject, &channel, now);
                let deciding: Vec<&Grant> = access
                    .deciding
                    .iter()
                    .map(|id| grants.iter().find(|g| &g.id == id).unwrap())
                    .collect();
                let mut joined = Verbs::NONE;
                for grant in &deciding {
                    prop_assert!(grant.is_active(now));
                    prop_assert!(grant.pattern.matches(&channel));
                    prop_assert!(grant.grantee.applies_to(&subject));
                    prop_assert_eq!(grant.key(), deciding[0].key());
                    joined = joined.union(grant.verbs);
                }
                prop_assert_eq!(joined, access.verbs);
                // Nothing applicable is more specific or closer.
                for grant in &grants {
                    if grant.is_active(now)
                        && grant.pattern.matches(&channel)
                        && grant.grantee.applies_to(&subject)
                    {
                        prop_assert!(grant.key() <= deciding[0].key());
                    }
                }
            }

            #[test]
            fn a_grant_to_one_principal_changes_no_one_else(
                grants in any_grants(),
                subject in any_subject(),
                pattern in any_pattern(),
                verbs in any_verbs(),
                channel in path(),
            ) {
                let other = if subject.id == "p1" { "p2" } else { "p1" };
                let mut after = grants.clone();
                after.push(Grant {
                    id: "new".into(),
                    pattern,
                    grantee: Grantee::Principal(other.into()),
                    verbs,
                    expires_at: None,
                });
                prop_assert_eq!(
                    evaluate(&grants, &subject, &channel, 0).verbs,
                    evaluate(&after, &subject, &channel, 0).verbs
                );
            }

            #[test]
            fn an_authorized_grant_gives_only_what_its_issuer_holds(
                grants in any_grants(),
                issuer_subject in any_subject(),
                new_pattern in any_pattern(),
                new_grantee in any_grantee(),
                new_verbs in any_verbs(),
                channel in path(),
                now in 0i64..25,
            ) {
                let new = Grant {
                    id: "new".into(),
                    pattern: new_pattern,
                    grantee: new_grantee,
                    verbs: new_verbs,
                    expires_at: None,
                };
                let issuer = Issuer { subject: &issuer_subject, ceilings: &[], derived: false };
                if let Ok(by) = check_add(&grants, &issuer, &new, now) {
                    // The authorizing grant is the issuer's, active, reaches
                    // the new pattern and holds every verb it gives.
                    prop_assert!(by.grantee.applies_to(&issuer_subject));
                    prop_assert!(by.grantee != Grantee::Everyone);
                    prop_assert!(by.is_active(now));
                    prop_assert!(by.pattern.contains(&new.pattern));
                    prop_assert!(by.verbs.contains_all(new.verbs.with(Verb::GrantManage)));
                    // Wherever the new grant decides for anyone, it gives no
                    // verb outside the authorizing grant.
                    let mut after = grants.clone();
                    after.push(new.clone());
                    for id in IDS {
                        for kind in [ActorKind::Agent, ActorKind::Person] {
                            let s = Subject { id: id.into(), kind };
                            let access = evaluate(&after, &s, &channel, now);
                            if access.deciding.iter().any(|d| d == "new") {
                                let before = evaluate(&grants, &s, &channel, now).verbs;
                                prop_assert!(by.verbs.union(before).contains_all(
                                    access.verbs.intersect(new.verbs)
                                ));
                            }
                        }
                    }
                }
            }

            #[test]
            fn an_authorized_removal_gives_only_what_its_issuer_holds(
                grants in any_grants(),
                issuer_subject in any_subject(),
                target in 0usize..10,
                channel in path(),
                now in 0i64..25,
            ) {
                let Some(target) = grants.get(target) else { return Ok(()); };
                let issuer = Issuer { subject: &issuer_subject, ceilings: &[], derived: false };
                if let Ok(by) = check_remove(&grants, &issuer, &target.id, now) {
                    prop_assert!(by.grantee.applies_to(&issuer_subject));
                    prop_assert!(by.is_active(now));
                    prop_assert!(by.pattern.contains(&target.pattern));
                    prop_assert!(by.verbs.contains(Verb::GrantManage));
                    let after: Vec<Grant> =
                        grants.iter().filter(|g| g.id != target.id).cloned().collect();
                    for id in IDS {
                        for kind in [ActorKind::Agent, ActorKind::Person, ActorKind::Service] {
                            let s = Subject { id: id.into(), kind };
                            let before = evaluate(&grants, &s, &channel, now).verbs;
                            let later = evaluate(&after, &s, &channel, now).verbs;
                            prop_assert!(by.verbs.union(before).contains_all(later));
                        }
                    }
                }
            }

            #[test]
            fn an_authorized_change_gives_only_what_its_issuer_holds(
                grants in any_grants(),
                issuer_subject in any_subject(),
                target in 0usize..10,
                new_verbs in any_verbs(),
                end in prop::option::of(1i64..30),
                channel in path(),
                now in 0i64..25,
            ) {
                let Some(target) = grants.get(target) else { return Ok(()); };
                let issuer = Issuer { subject: &issuer_subject, ceilings: &[], derived: false };
                if let Ok(by) = check_change(&grants, &issuer, &target.id, new_verbs, end, now) {
                    let mut after = grants.clone();
                    let changed = after.iter_mut().find(|g| g.id == target.id).unwrap();
                    changed.verbs = new_verbs;
                    changed.expires_at = end;
                    for id in IDS {
                        for kind in [ActorKind::Agent, ActorKind::Person, ActorKind::Service] {
                            let s = Subject { id: id.into(), kind };
                            let before = evaluate(&grants, &s, &channel, now).verbs;
                            let later = evaluate(&after, &s, &channel, now).verbs;
                            let removal = check_remove(&grants, &issuer, &target.id, now);
                            let held = removal.map_or(by.verbs, |r| r.verbs.union(by.verbs));
                            prop_assert!(held.union(before).contains_all(later));
                        }
                    }
                }
            }

            #[test]
            fn comparing_at_the_pattern_tells_every_channel(
                grants in any_grants(),
                removed in prop::option::of(0usize..10),
                (grantee, verbs, end) in (any_grantee(), any_verbs(), prop::option::of(1i64..30)),
                added in any::<bool>(),
                subject in any_subject(),
                pattern in any_pattern(),
                channel in path(),
                now in 0i64..25,
            ) {
                let mut before = grants.clone();
                let mut after = grants;
                // A change removes or adds grants at one pattern only.
                if let Some(n) = removed.filter(|n| *n < after.len()) {
                    before[n].pattern = pattern.clone();
                    after.remove(n);
                }
                if added && grantee != Grantee::Everyone {
                    after.push(Grant {
                        id: "new".into(),
                        pattern: pattern.clone(),
                        grantee,
                        verbs,
                        expires_at: end,
                    });
                }
                let comparison = Comparison::new(&before, &after, &pattern);
                let judged = comparison.judge(&subject, now);
                let here = probe(&pattern);
                let at_pattern = |grants: &[Grant], at| evaluate(grants, &subject, &here, at).verbs;
                let effect = judged.now();
                prop_assert_eq!(effect.before, at_pattern(&before, now));
                prop_assert_eq!(effect.after, at_pattern(&after, now));
                let inside = before
                    .iter()
                    .chain(&after)
                    .map(|grant| &grant.pattern)
                    .filter(|place| pattern.contains(place) && **place != pattern);
                prop_assert_eq!(
                    effect.varies,
                    inside.clone().any(|place| {
                        evaluate(&after, &subject, &probe(place), now).verbs != effect.after
                    })
                );
                let channels: Vec<String> = inside
                    .map(probe)
                    .chain([channel, here.clone()])
                    .filter(|channel| pattern.matches(channel))
                    .collect();
                let mut differs = false;
                for at in now..35 {
                    for channel in &channels {
                        let was = evaluate(&before, &subject, channel, at).verbs;
                        let is = evaluate(&after, &subject, channel, at).verbs;
                        if was != is {
                            differs = true;
                            prop_assert_eq!(was, at_pattern(&before, at));
                            prop_assert_eq!(is, at_pattern(&after, at));
                        }
                    }
                }
                prop_assert_eq!(judged.affected(), differs);
                let mut last = (effect.before, effect.after);
                let mut turns = Vec::new();
                for at in now + 1..35 {
                    let pair = (at_pattern(&before, at), at_pattern(&after, at));
                    if pair != last && (pair.0 != pair.1 || last.0 != last.1) {
                        turns.push((at, pair));
                    }
                    last = pair;
                }
                let told: Vec<_> = judged
                    .later()
                    .map(|(at, effect)| (at, (effect.before, effect.after)))
                    .collect();
                prop_assert_eq!(told, turns);
            }

            #[test]
            fn containment_agrees_with_matching(
                outer in any_pattern(),
                inner in any_pattern(),
                channel in path(),
            ) {
                if outer.contains(&inner) && inner.matches(&channel) {
                    prop_assert!(outer.matches(&channel));
                }
            }

            #[test]
            fn verbs_round_trip_through_text(set in any_verbs()) {
                prop_assert_eq!(Verbs::parse(&set.to_string()).unwrap(), set);
            }
        }
    }
}
