//! Operator commands: `invite` and `admin ...`.
//!
//! They act on a board's data directory on the board's own host, through
//! the server library, and work whether or not the board is running. There
//! is no network API for any of them.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use openboard_api::auth::{CredentialInfo, DEFAULT_TOKEN_TTL_SECS};
use openboard_api::ActorKind;
use openboard_server::operator::{
    self, Backup, BackupKind, InviteOptions, Invited, ManagerInvites, ManagerInvitesChange,
    ManagerInvitesReport, NewSignInProvider, OperatorError, PersonInvite, PrincipalInfo,
    SignInProviderChange, SignInProviderInfo, UpgradeAction, UpgradeCheck,
};
use openboard_server::Mode;
use serde::Serialize;
use serde_json::json;

use crate::cli::{AdminCommand, Global, InviteArgs, SigninCommand};
use crate::error::{codes, Failure};
use crate::{cli, render, shell_quote, write_stdout};
use openboard_api::agents::SkillLevel;

/// Every credential ID starts with this, and no agent name can: names have
/// no underscore. That is how `admin revoke` tells the two apart.
const CREDENTIAL_ID_PREFIX: &str = "crd_";

/// Where the restore procedure is written down, as `admin backup` points to
/// it.
const RESTORE_DOC: &str = "https://github.com/ozten/openboard/blob/main/docs/backup-and-restore.md";

/// What every backup holds, as `admin backup` and the restore document say
/// it.
const BACKUP_WARNING: &str = "the backup holds the hashes of every token and session and the \
                              text of every message, including messages deleted after it was \
                              taken, so keep it as private as the data directory";

/// The current time as the server writes timestamps: RFC 3339 in UTC with
/// milliseconds, a fixed width, so two of them compare as text.
pub fn now_rfc3339() -> String {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = since_epoch.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days, after Howard Hinnant's public domain algorithm.
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        since_epoch.subsec_millis()
    )
}

fn failure_of(error: OperatorError, data_dir: &Path) -> Failure {
    let message = error.to_string();
    let dir = shell_quote(&data_dir.display().to_string());
    let start = format!(
        "start the board with `openboard serve --network --data-dir {dir}` first; that creates \
         its certificate"
    );
    match error {
        OperatorError::NoDatabase(_) => Failure::new(codes::NOT_NETWORK, message).next(format!(
            "pass --data-dir with the directory given to `openboard serve`; if the board has \
             never run, {start}"
        )),
        OperatorError::NotNetwork => Failure::new(codes::NOT_NETWORK, message).next(format!(
            "{start} (a local board becomes a network board for good)"
        )),
        // `invite` replaces this hint when the name was an email address.
        OperatorError::InvalidName(_) => Failure::usage(message).next(
            "choose a name such as `agent-a`: a letter, then letters, digits or hyphens; to \
             invite a person, pass their email address",
        ),
        OperatorError::InvalidUrl(_) => Failure::usage(message)
            .next("pass --url as https://<host>:<port> with nothing after the port"),
        OperatorError::NoSuchCredential(_) => {
            Failure::new(openboard_api::codes::NOT_FOUND, message).next(format!(
                "list the credential IDs with `openboard admin credentials --data-dir {dir}`"
            ))
        }
        OperatorError::NoSuchPrincipal(_) => Failure::new(openboard_api::codes::NOT_FOUND, message)
            .next(format!(
                "list the agents with `openboard admin agents --data-dir {dir}` and the people \
                 with `openboard admin people --data-dir {dir}`; to revoke one credential, pass \
                 its ID, which starts with `{CREDENTIAL_ID_PREFIX}`"
            )),
        OperatorError::ManagerInvites(_) => {
            Failure::usage(message).next("see `openboard admin people-policy --help`")
        }
        OperatorError::SignIn(_) => {
            Failure::usage(message).next("see `openboard admin signin --help`")
        }
        OperatorError::NoSuchSignInProvider(_) => {
            Failure::new(openboard_api::codes::NOT_FOUND, message).next(format!(
                "list the providers with `openboard admin signin list --data-dir {dir}`"
            ))
        }
        OperatorError::SignInProviderExists(ref name) => Failure::usage(message).next(format!(
            "change it with `openboard admin signin set {name} --data-dir {dir}`"
        )),
        OperatorError::SignInNeedsStart => {
            Failure::new(codes::OPERATOR_FAILED, message).next(start)
        }
        OperatorError::NoSuchGrant(_) => Failure::new(openboard_api::codes::NOT_FOUND, message)
            .next(format!(
                "list the grants and their IDs with `openboard admin grants --data-dir {dir}`"
            )),
        OperatorError::InvalidGrant(_) => Failure::usage(message)
            .next("see `openboard admin grant --help` for patterns, names and verbs"),
        OperatorError::InvalidContact(_) => Failure::usage(message),
        OperatorError::ContactNeedsMigration => {
            Failure::new(codes::OPERATOR_FAILED, message).next(start)
        }
        OperatorError::SkillsNeedMigration => {
            Failure::new(codes::OPERATOR_FAILED, message).next(start)
        }
        OperatorError::PersonSkills(_) => Failure::usage(message)
            .next("they run `openboard agent approve <name> <skill>` from their own login"),
        OperatorError::InvalidSkills(_) => Failure::usage(message).next(format!(
            "see the agent's skills with `openboard admin skills <name> --data-dir {dir}`"
        )),
        OperatorError::SkillsChanged(_) => {
            Failure::new(openboard_api::codes::REVISION_CONFLICT, message).next(format!(
                "read the skills again with `openboard admin skills <name> --data-dir {dir}`, \
                 then retry"
            ))
        }
        OperatorError::NotMigrated => Failure::new(codes::OPERATOR_FAILED, message).next(format!(
            "run `openboard admin upgrade-check --data-dir {dir}`, then start the server once"
        )),
        OperatorError::BackupExists(_) => Failure::new(codes::FILE_EXISTS, message).next(
            "pass --to with a file name that is not taken yet, or with a directory to write a new \
             file into",
        ),
        OperatorError::BackupNotWritten(_, _) => Failure::new(codes::OPERATOR_FAILED, message)
            .next(format!(
                "pass --to with a directory this user can write to, with room for a copy of the \
                 database (`openboard admin upgrade-check --data-dir {dir}` shows its size)"
            )),
        OperatorError::Storage(_) => Failure::new(codes::OPERATOR_FAILED, message)
            .next("check that you can read and write the data directory, then retry"),
    }
}

/// Runs an operator function, which blocks on disk I/O, off the runtime.
async fn operate<T: Send + 'static>(
    data_dir: &Path,
    work: impl FnOnce(&Path) -> Result<T, OperatorError> + Send + 'static,
) -> Result<T, Failure> {
    let dir = data_dir.to_path_buf();
    tokio::task::spawn_blocking(move || work(&dir))
        .await
        .map_err(|error| Failure::new(codes::OPERATOR_FAILED, error.to_string()))?
        .map_err(|error| failure_of(error, data_dir))
}

fn kind_name(kind: openboard_api::ActorKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|kind| kind.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn or_dash(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| "-".to_owned())
}

/// `invite <name-or-email>`.
pub async fn invite(global: &Global, args: &InviteArgs) -> Result<(), Failure> {
    let options = InviteOptions {
        ttl_secs: args.ttl.as_secs(),
        // Only when asked: the default differs between a token and a session.
        token_ttl_secs: args.token_ttl.map(|ttl| ttl.as_secs()),
        // Only the flag: BOARD_URL says which board a client talks to, not
        // what an invite should carry.
        url: global.url_flag().map(str::to_owned),
        contact: args.contact.clone(),
    };
    let name = args.name.clone();
    // As the board decides it: an `@` makes the name an email address.
    let email = name.contains('@');
    if email && args.contact.is_some() {
        return Err(Failure::usage("only an agent has a contact address")
            .next("invite a person without --contact"));
    }
    let invited = operate(&args.data.data_dir, move |dir| {
        operator::invite(dir, &name, &options)
    })
    .await
    .map_err(|failure| {
        if email && failure.message.starts_with("invalid name") {
            failure.next(
                "write the address as name@example.com: letters, digits and single '.', '_', \
                 '+' or '-' between them, around one '@'; to invite an agent instead, pass a \
                 name without '@', such as `agent-a`",
            )
        } else {
            failure
        }
    })?;
    let handle = match &invited {
        Invited::Person(person) => person.principal.clone(),
        Invited::Agent(created) => created.principal.clone(),
    };
    // The invite is made. If this cannot be told, say nothing about it.
    let has_access = {
        let handle = handle.clone();
        operate(&args.data.data_dir, move |dir| {
            operator::has_access(dir, &handle)
        })
        .await
        .ok()
    };
    let hint = if has_access == Some(false) {
        no_access_hint(&handle, &args.data.data_dir)
    } else {
        String::new()
    };
    let created = match invited {
        Invited::Person(person) => {
            return person_invited(global.json, args, &person, has_access, &hint)
        }
        Invited::Agent(created) => created,
    };
    let invite = created.invite.encode();
    let join = format!("openboard join {invite}");
    if global.json {
        return write_stdout(
            &json!({
                "kind": "agent",
                "invite": invite,
                "id": created.id,
                "principal": created.principal,
                "new_principal": created.new_principal,
                "url": created.invite.url,
                "fingerprint": created.invite.fingerprint,
                "expires_at": created.expires_at,
                "token_ttl_secs": options_token_ttl(args),
                "join_command": join,
                "has_access": has_access,
                "contact": created.contact,
            })
            .to_string(),
        );
    }
    let contact = created
        .contact
        .as_ref()
        .map(|contact| format!("contact: {}\n", render::safe(contact)))
        .unwrap_or_default();
    let who = if created.new_principal {
        format!("{} (a new agent)", created.principal)
    } else {
        format!(
            "{} (one more credential for an agent that already exists)",
            created.principal
        )
    };
    let certificate = match &created.invite.fingerprint {
        Some(fingerprint) => format!("certificate fingerprint: {fingerprint}"),
        None => "certificate: checked against the agent's certificate authorities".to_owned(),
    };
    write_stdout(&format!(
        "invite {} for {who}\n\
         board: {}\n\
         {certificate}\n\
         {contact}\
         expires: {} (in {}); it works once and is a secret until then\n\
         \n\
         {invite}\n\
         \n\
         on the agent's machine, run:\n  {join}{hint}",
        created.id,
        created.invite.url,
        created.expires_at,
        cli::format_duration(args.ttl),
    ))
}

/// What `invite` adds for someone who holds no grant yet, and so could join
/// and then do nothing.
fn no_access_hint(handle: &str, data_dir: &Path) -> String {
    let who = render::safe(handle);
    let dir = crate::shell_quote(&data_dir.display().to_string());
    format!(
        "\n\n{who} has no access to any channel yet. Grant it some on this host, for example:\n  \
         openboard admin grant build/ {who} read,post,react,label,create --data-dir {dir}\n\
         or make it an administrator of the whole board:\n  \
         openboard admin grant '*' {who} all --data-dir {dir}"
    )
}

/// How long an agent's token will last, as `invite --json` reports it.
fn options_token_ttl(args: &InviteArgs) -> u64 {
    args.token_ttl
        .map_or(DEFAULT_TOKEN_TTL_SECS, |ttl| ttl.as_secs())
}

/// What `invite <email>` prints: the sign-in link and what to do with it.
fn person_invited(
    json_output: bool,
    args: &InviteArgs,
    person: &PersonInvite,
    has_access: Option<bool>,
    hint: &str,
) -> Result<(), Failure> {
    if json_output {
        return write_stdout(
            &json!({
                "kind": "person",
                "link": person.link,
                "code": person.code,
                "id": person.id,
                "principal": person.principal,
                "new_principal": person.new_principal,
                "url": person.url,
                "expires_at": person.expires_at,
                "session_ttl_secs": person.session_ttl_secs,
                "certificate_warning": !person.trusted,
                "has_access": has_access,
            })
            .to_string(),
        );
    }
    let email = render::safe(&person.principal);
    let who = if person.new_principal {
        format!("{email} (a new person)")
    } else {
        format!("{email} (one more sign-in for a person the board already knows)")
    };
    write_stdout(&format!(
        "sign-in link {} for {who}\n\
         board: {}\n\
         expires: {} (in {}); it works once and is a secret until then\n\
         session: the browser that signs in stays signed in for {}\n\
         \n\
         one-time sign-in link:\n\
         {}\n\
         \n\
         Send this link to {email} yourself, over a channel you trust: no email is sent, and \
         whoever opens it first becomes {email} on the board.\n\
         Opening it and pressing \"Sign in\" signs that browser in. It works once.\n\
         {}{hint}",
        person.id,
        person.url,
        person.expires_at,
        cli::format_duration(args.ttl),
        cli::format_duration(Duration::from_secs(person.session_ttl_secs)),
        person.link,
        if person.trusted {
            format!(
                "The browser shows no certificate warning. If it does, they should not go on: \
                 the address is not {}, or the connection is being intercepted.",
                person.url
            )
        } else {
            format!(
                "The browser will show a certificate warning, because the board's certificate \
                 is self-signed. Before accepting it, they should check that the address is {}.",
                person.url
            )
        },
    ))
}

/// A credential with what an operator wants to know first.
#[derive(Serialize)]
struct CredentialRow {
    #[serde(flatten)]
    info: CredentialInfo,
    /// `token` for an agent's token, `session` for a person's login.
    #[serde(rename = "type")]
    credential_type: &'static str,
    /// `active`, `revoked`, `expired` or `renewable`.
    status: &'static str,
}

/// Only a person holds sessions; everything else is a token.
fn credential_type(kind: ActorKind) -> &'static str {
    match kind {
        ActorKind::Person => "session",
        _ => "token",
    }
}

/// One line per principal, for `admin agents` and `admin people`.
fn principals_document(key: &str, principals: &[PrincipalInfo]) -> serde_json::Value {
    let rows: Vec<serde_json::Value> = principals
        .iter()
        .map(|principal| {
            let mut row = json!({
                "id": principal.id,
                "handle": principal.handle,
                "kind": principal.kind,
                "created_at": principal.created_at,
                "active_credentials": principal.active_credentials,
                "pending_invites": principal.pending_invites,
            });
            if !principal.invited_by.is_empty() {
                row["invited_by"] = principal
                    .invited_by
                    .iter()
                    .map(|by| json!({ "inviter": by.inviter, "board": by.board }))
                    .collect();
            }
            row
        })
        .collect();
    json!({ key: rows })
}

fn status_of(credential: &CredentialInfo, now: &str) -> &'static str {
    if credential.revoked_at.is_some() {
        "revoked"
    } else if credential.expires_at.as_str() <= now {
        let renewable = credential.renewable_until.as_deref();
        if renewable.is_some_and(|until| until > now) {
            "renewable"
        } else {
            "expired"
        }
    } else {
        "active"
    }
}

fn manager_invites_json(setting: &ManagerInvites) -> serde_json::Value {
    let domains = match &setting.domains {
        Some(domains) => json!(domains),
        None => json!("any"),
    };
    json!({
        "provider": setting.provider,
        "issuer": setting.issuer,
        "domains": domains,
        "boards": setting.boards,
    })
}

fn manager_invites_line(setting: Option<&ManagerInvites>) -> String {
    match setting {
        None => "invites by managers: off".to_owned(),
        Some(setting) => format!(
            "invites by managers: through {}, domains {}, boards {}",
            setting.provider,
            setting
                .domains
                .as_ref()
                .map_or_else(|| "any".to_owned(), |domains| domains.join(", ")),
            setting
                .boards
                .iter()
                .map(|board| format!("\"{}\"", render::safe(board)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn ended_invite_json(invite: &operator::EndedPersonInvite) -> serde_json::Value {
    json!({ "id": invite.id, "email": invite.email, "board": invite.board })
}

const ANY_DOMAIN_WARNING: &str = "any domain is allowed: a manager can invite any address the \
                                  provider confirms, a second one of their own included";
const ADDRESS_LIMITS: [&str; 2] = [
    "a manager can invite a second address of their own",
    "a confirmed address shows who controls it at the provider, not that they still work at the \
     company",
];

fn invites_report_json(report: &ManagerInvitesReport) -> serde_json::Value {
    let any = report
        .setting
        .as_ref()
        .is_some_and(|setting| setting.domains.is_none());
    json!({
        "saved": report.saved,
        "manager_invites": report.setting.as_ref().map(manager_invites_json),
        "inviters": report.inviters.iter().map(|at| json!({
            "board": at.board,
            "people": at.people,
            "blocked": at.blocked,
        })).collect::<Vec<_>>(),
        "people_grants": report.people_grants.iter().map(grant_json).collect::<Vec<_>>(),
        "warnings": if any { vec![ANY_DOMAIN_WARNING] } else { Vec::new() },
        (if report.saved { "ended_person_invites" } else { "would_end_person_invites" }):
            report.ended.iter().map(ended_invite_json).collect::<Vec<_>>(),
    })
}

fn invites_report(
    report: &ManagerInvitesReport,
    change: &ManagerInvitesChange,
    dir: &Path,
) -> String {
    let mut lines = vec![manager_invites_line(report.setting.as_ref())];
    if let Some(setting) = &report.setting {
        for at in &report.inviters {
            let board = render::safe(&at.board);
            lines.push(match (at.blocked, at.people.as_slice()) {
                (true, _) => {
                    format!("on {board} nobody can invite: all people can manage access there")
                }
                (false, []) => format!("on {board} nobody can invite yet"),
                (false, people) => format!("on {board} can invite: {}", people.join(", ")),
            });
        }
        if report.people_grants.is_empty() {
            lines.push("no grant gives all people access".to_owned());
        } else {
            lines.push("whoever is invited also gets what all people have:".to_owned());
            lines.extend(report.people_grants.iter().map(|grant| {
                format!(
                    "  {} at {} on {}",
                    grant.verbs,
                    grant.pattern,
                    render::safe(&grant.board)
                )
            }));
        }
        if setting.domains.is_none() {
            lines.push(format!("warning: {ANY_DOMAIN_WARNING}"));
        }
        lines.push("limits of what a confirmed address proves:".to_owned());
        lines.extend(ADDRESS_LIMITS.map(|limit| format!("  {limit}")));
    }
    if !report.ended.is_empty() {
        let ended: Vec<String> = report
            .ended
            .iter()
            .map(|invite| format!("{} ({})", invite.id, invite.email))
            .collect();
        let did = if report.saved {
            "ended"
        } else {
            "saving would end"
        };
        lines.push(format!("{did} open invite(s): {}", ended.join(", ")));
    }
    if !report.saved {
        let mut again = "openboard admin people-policy".to_owned();
        let domains = change.domains.as_ref().map(|domains| domains.join(","));
        let flags = (change
            .provider
            .iter()
            .map(|name| ("--manager-invites", name)))
        .chain(domains.iter().map(|domains| ("--invite-domains", domains)))
        .chain(
            change
                .boards
                .iter()
                .flatten()
                .map(|board| ("--invite-boards", board)),
        );
        for (flag, value) in flags {
            let joined = if value.starts_with('-') { '=' } else { ' ' };
            again.push_str(&format!(" {flag}{joined}{}", shell_quote(value)));
        }
        lines.push(format!(
            "nothing was saved; to save it: {again} --yes --data-dir {}",
            shell_quote(&dir.display().to_string())
        ));
    }
    lines.join("\n")
}

fn data_dir_of(command: &AdminCommand) -> PathBuf {
    match command {
        AdminCommand::Info(args)
        | AdminCommand::UpgradeCheck(args)
        | AdminCommand::Agents(args)
        | AdminCommand::People(args)
        | AdminCommand::Credentials(args)
        | AdminCommand::Invites(args) => args.data_dir.clone(),
        AdminCommand::Skills(args) => args.data.data_dir.clone(),
        AdminCommand::Revoke(args) => args.data.data_dir.clone(),
        AdminCommand::SecurityLog(args) => args.data.data_dir.clone(),
        AdminCommand::Backup(args) => args.data.data_dir.clone(),
        AdminCommand::Backups(args) => args.data.data_dir.clone(),
        AdminCommand::VerifyLog(args) => args.data_dir.clone(),
        AdminCommand::Grant(args) => args.data.data_dir.clone(),
        AdminCommand::Grants(args) => args.data.data_dir.clone(),
        AdminCommand::Ungrant(args) => args.data.data_dir.clone(),
        AdminCommand::Explain(args) => args.data.data_dir.clone(),
        AdminCommand::Access(args) => args.data.data_dir.clone(),
        AdminCommand::PeoplePolicy(args) => args.data.data_dir.clone(),
        AdminCommand::Signin(command) => match command {
            SigninCommand::Add(args) => args.data.data_dir.clone(),
            SigninCommand::Set(args) => args.data.data_dir.clone(),
            SigninCommand::List(args) => args.data_dir.clone(),
            SigninCommand::Link(args) => args.data.data_dir.clone(),
            SigninCommand::Unlink(args) => args.data.data_dir.clone(),
            SigninCommand::Remove(args) => args.data.data_dir.clone(),
        },
    }
}

fn grant_json(grant: &operator::GrantInfo) -> serde_json::Value {
    json!({
        "id": grant.id,
        "board": grant.board,
        "pattern": grant.pattern,
        "grantee": grant.grantee,
        "verbs": grant.verbs,
        "expires_at": grant.expires_at,
        "expired": grant.expired,
        "created_by": grant.created_by,
        "created_at": grant.created_at,
    })
}

fn grant_line(grant: &operator::GrantInfo) -> String {
    let mut line = format!(
        "{}  {}  {}  {}  {}",
        render::safe(&grant.id),
        render::safe(&grant.board),
        render::safe(&grant.pattern),
        render::safe(&grant.grantee),
        render::safe(&grant.verbs)
    );
    match (&grant.expires_at, grant.expired) {
        (Some(at), true) => line.push_str(&format!("  expired {}", render::safe(at))),
        (Some(at), false) => line.push_str(&format!("  until {}", render::safe(at))),
        (None, _) => {}
    }
    line
}

/// A byte count for people: `512 B`, `3.4 MiB`.
fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// An age for people: `45s`, `3h`, `12d`.
fn age(secs: u64) -> String {
    match secs {
        s if s < 120 => format!("{s}s"),
        s if s < 2 * 3600 => format!("{}m", s / 60),
        s if s < 2 * 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// Who last started a server on the directory, for people.
fn started_by(check: &UpgradeCheck) -> String {
    match &check.last_started_by {
        Some(by) => {
            let mut text = format!("Openboard {}", render::safe(&by.version));
            if let Some(commit) = &by.commit {
                text.push_str(&format!(" ({})", render::safe(commit)));
            }
            if let Some(at) = &by.at {
                text.push_str(&format!(" at {}", render::safe(at)));
            }
            text
        }
        None => "not recorded (a version older than 0.1.0, or never started)".to_owned(),
    }
}

/// What the next start does, for people.
fn next_start(check: &UpgradeCheck) -> String {
    match check.action {
        UpgradeAction::None => "nothing to migrate: the schema is this version's".to_owned(),
        UpgradeAction::Migrate { from, to } => format!(
            "migrate the database from schema version {from} to {to}, after writing a backup"
        ),
        UpgradeAction::Refuse => format!(
            "refuse to start: the database is newer than this openboard ({}) supports",
            openboard_api::build::DESCRIBE
        ),
    }
}

fn last_started_json(check: &UpgradeCheck) -> serde_json::Value {
    match &check.last_started_by {
        Some(by) => json!({ "version": by.version, "commit": by.commit, "at": by.at }),
        None => serde_json::Value::Null,
    }
}

/// `admin upgrade-check`. Read-only.
async fn upgrade_check(json_output: bool, dir: &Path) -> Result<(), Failure> {
    let check = operate(dir, operator::upgrade_check).await?;
    let backup = check
        .backup_name
        .as_ref()
        .map(|name| check.backup_dir.join(name).display().to_string());
    let (migrates, to) = match check.action {
        UpgradeAction::Migrate { to, .. } => (true, Some(to)),
        _ => (false, None),
    };
    // Moving to schema 5 brings grants (M4). Everyone keeps the access they
    // had, and nobody may change grants until the operator says who may.
    let grants_note = (check.schema_version < 5 && check.supported_schema_version >= 5)
        .then_some(
            "grants arrive with this upgrade: agents and people keep the access they have, and              nobody can change who may do what until you run `openboard admin grant '*' <your              name or email> all --data-dir <dir>` (or start once with `serve --admin <name>`)",
        );
    let failure = match check.action {
        UpgradeAction::Refuse => Some(
            Failure::new(
                codes::SCHEMA_TOO_NEW,
                format!(
                    "the database has schema version {}, newer than this openboard supports ({})",
                    check.schema_version, check.supported_schema_version
                ),
            )
            .next(
                "install the version of Openboard that last started this board, or a newer one \
                 (`last started by` above), or restore a backup taken before the upgrade",
            ),
        ),
        UpgradeAction::Migrate { .. } if check.room_for_backup == Some(false) => Some(
            Failure::new(
                codes::NO_ROOM_FOR_BACKUP,
                format!(
                    "a migration is due, but the file system holding {} has {} free and the \
                     backup needs about {}",
                    dir.display(),
                    bytes(check.free_bytes.unwrap_or(0)),
                    bytes(check.database_bytes)
                ),
            )
            .next(
                "free some space in the data directory's file system: the server refuses to \
                 migrate without its backup",
            ),
        ),
        _ => None,
    };
    if json_output {
        let mut document = json!({
            "data_dir": dir.display().to_string(),
            "schema_version": check.schema_version,
            "supported_schema_version": check.supported_schema_version,
            "openboard": {
                "version": openboard_api::build::VERSION,
                "commit": openboard_api::build::commit(),
            },
            "last_started_by": last_started_json(&check),
            "action": match check.action {
                UpgradeAction::None => "none",
                UpgradeAction::Migrate { .. } => "migrate",
                UpgradeAction::Refuse => "refuse",
            },
            "would_migrate": migrates,
            "migrate_to": to,
            "backup_path": backup,
            "database_bytes": check.database_bytes,
            "free_bytes": check.free_bytes,
            "room_for_backup": check.room_for_backup,
            "notes": grants_note.into_iter().collect::<Vec<_>>(),
        });
        if let Some(failure) = &failure {
            let error: serde_json::Value =
                serde_json::from_str(&failure.to_json()).unwrap_or_default();
            document["error"] = error["error"].clone();
        }
        write_stdout(&document.to_string())?;
    } else {
        let mut human = format!(
            "data directory: {}\n\
             database schema version: {}\n\
             this openboard: {}, schema version {}\n\
             last started by: {}\n\
             on next start: {}",
            dir.display(),
            check.schema_version,
            openboard_api::build::DESCRIBE,
            check.supported_schema_version,
            started_by(&check),
            next_start(&check),
        );
        if let Some(backup) = &backup {
            let room = match check.room_for_backup {
                Some(true) => "yes",
                Some(false) => "NO",
                None => "unknown",
            };
            human.push_str(&format!(
                "\nbackup: {backup}\ndatabase size: {}; free space: {}; room for the backup: \
                 {room}",
                bytes(check.database_bytes),
                check.free_bytes.map_or_else(|| "unknown".to_owned(), bytes),
            ));
        }
        if let Some(note) = grants_note {
            human.push_str(&format!(
                "
note: {note}"
            ));
        }
        write_stdout(&human)?;
    }
    match failure {
        Some(mut failure) => {
            failure.no_stdout = true;
            Err(failure)
        }
        None => Ok(()),
    }
}

/// `admin backup [--to <file-or-dir>]`.
async fn backup(json_output: bool, dir: &Path, to: Option<PathBuf>) -> Result<(), Failure> {
    let (written, info) = operate(dir, move |dir| {
        let written = operator::backup(dir, to.as_deref())?;
        // Only to say whether the certificate files matter; the backup is
        // written either way.
        Ok((written, operator::board_info(dir).ok()))
    })
    .await?;
    if json_output {
        return write_stdout(
            &json!({
                "path": written.path.display().to_string(),
                "bytes": written.bytes,
                "schema_version": written.schema_version,
                "created_at": written.created_at,
            })
            .to_string(),
        );
    }
    let mut human = format!(
        "backup written: {} ({}, readable only by its owner)\n\
         taken at {}, schema version {}\n\
         {BACKUP_WARNING}",
        written.path.display(),
        bytes(written.bytes),
        written.created_at,
        written.schema_version,
    );
    let self_signed = info.is_some_and(|info| info.mode == Mode::Network && !info.trusted);
    if self_signed {
        human.push_str(&format!(
            "\nthe board's certificate is not in it: keep {} and {} from {} with it, or every \
             agent must enrol again after a restore",
            openboard_server::CERT_FILE_NAME,
            openboard_server::KEY_FILE_NAME,
            dir.display(),
        ));
    }
    human.push_str(&format!("\nto restore it, follow {RESTORE_DOC}"));
    write_stdout(&human)
}

/// What a backup is, for people.
fn backup_kind(kind: BackupKind) -> &'static str {
    match kind {
        BackupKind::PreMigration => "pre-migration",
        BackupKind::OnDemand => "on-demand",
    }
}

/// `admin backups [--prune]`.
async fn backups(json_output: bool, dir: &Path, prune: bool) -> Result<(), Failure> {
    let found: Vec<Backup> = if prune {
        operate(dir, operator::prune_backups).await?
    } else {
        operate(dir, operator::list_backups).await?
    };
    // What --prune leaves, so that it can say so.
    let kept = if prune {
        operate(dir, operator::list_backups).await?.len()
    } else {
        0
    };
    if json_output {
        let rows: Vec<serde_json::Value> = found
            .iter()
            .map(|backup| {
                json!({
                    "kind": backup.kind.as_str(),
                    "path": backup.path.display().to_string(),
                    "file_name": backup.file_name,
                    "size_bytes": backup.size_bytes,
                    "modified_at": backup.modified_at,
                    "age_secs": backup.age_secs,
                    "migrated_to_schema_version": backup.before_schema_version,
                })
            })
            .collect();
        return write_stdout(&json!({ "backups": rows, "pruned": prune }).to_string());
    }
    let dir_flag = shell_quote(&dir.display().to_string());
    let on_demand_kept = format!(
        "{kept} on-demand backup(s) taken with `openboard admin backup` are kept: --prune never \
         deletes them"
    );
    if prune {
        let mut human = if found.is_empty() {
            format!("no pre-migration backups in {}", dir.display())
        } else {
            let names: Vec<String> = found.iter().map(|b| render::safe(&b.file_name)).collect();
            format!(
                "deleted {} pre-migration backup(s) from {}: {}",
                found.len(),
                dir.display(),
                names.join(", ")
            )
        };
        if kept > 0 {
            human.push_str(&format!("\n{on_demand_kept}"));
        }
        return write_stdout(&human);
    }
    if found.is_empty() {
        return write_stdout(&format!("no backups in {}", dir.display()));
    }
    let rows: Vec<Vec<String>> = found
        .iter()
        .map(|backup| {
            vec![
                backup.file_name.clone(),
                backup_kind(backup.kind).to_owned(),
                bytes(backup.size_bytes),
                backup.age_secs.map_or_else(|| "-".to_owned(), age),
                or_dash(&backup.modified_at),
            ]
        })
        .collect();
    let mut human = format!(
        "{}\n\
         each backup keeps the text of messages deleted or edited since it was taken",
        render::table(&["FILE", "KIND", "SIZE", "AGE", "WRITTEN"], &rows)
    );
    if found
        .iter()
        .any(|backup| backup.kind == BackupKind::PreMigration)
    {
        human.push_str(&format!(
            "\nonce the upgrade is confirmed, delete the pre-migration ones with: openboard \
             admin backups --prune --data-dir {dir_flag}"
        ));
    }
    if found
        .iter()
        .any(|backup| backup.kind == BackupKind::OnDemand)
    {
        human.push_str(
            "\n--prune leaves the on-demand ones alone: delete those yourself once a newer copy \
             is kept off the machine",
        );
    }
    write_stdout(&human)
}

/// What an empty listing means on this data directory.
fn nothing(what: &str, mode: Mode) -> String {
    match mode {
        Mode::Network => format!("no {what}"),
        Mode::Local => format!(
            "no {what}: this is a local board, which has no agents, people, credentials or \
             invites until it is started with `openboard serve --network`"
        ),
    }
}

fn read_public_key(path: &Path) -> Result<String, Failure> {
    std::fs::read_to_string(path)
        .map(|key| key.trim().to_owned())
        .map_err(|error| {
            Failure::usage(format!(
                "cannot read the public key file {}: {error}",
                path.display()
            ))
        })
}

fn provider_json(provider: &SignInProviderInfo) -> serde_json::Value {
    json!({
        "name": provider.name,
        "kind": provider.kind,
        "issuer": provider.issuer,
        "label": provider.label,
        "helper_url": provider.helper_url,
        "session_ttl_secs": provider.session_ttl_secs,
        "linked_people": provider.linked_people,
        "waiting_links": provider.waiting_links,
    })
}

fn session_ttl(secs: u64) -> String {
    cli::format_duration(Duration::from_secs(secs))
}

fn session_count(count: usize) -> String {
    match count {
        1 => "1 session".to_owned(),
        n => format!("{n} sessions"),
    }
}

async fn signin(json_output: bool, dir: &Path, command: &SigninCommand) -> Result<(), Failure> {
    let print = |document: serde_json::Value, human: String| {
        write_stdout(&if json_output {
            document.to_string()
        } else {
            human
        })
    };
    match command {
        SigninCommand::Add(args) => {
            let new = NewSignInProvider {
                name: args.name.clone(),
                issuer: args.issuer.clone(),
                helper_url: args.helper_url.clone(),
                public_key: read_public_key(&args.public_key)?,
                label: args.label.clone(),
                session_ttl_secs: args.session_ttl.map(|ttl| ttl.as_secs()),
            };
            let added = operate(dir, move |dir| operator::add_signin_provider(dir, &new)).await?;
            let human = format!(
                "added the sign-in provider {}: sessions last {}",
                added.name,
                session_ttl(added.session_ttl_secs)
            );
            print(provider_json(&added), human)
        }
        SigninCommand::Set(args) => {
            let change = SignInProviderChange {
                helper_url: args.helper_url.clone(),
                public_key: args
                    .public_key
                    .as_deref()
                    .map(read_public_key)
                    .transpose()?,
                label: args.label.clone(),
                session_ttl_secs: args.session_ttl.map(|ttl| ttl.as_secs()),
            };
            let name = args.name.clone();
            let changed = operate(dir, move |dir| {
                operator::set_signin_provider(dir, &name, &change)
            })
            .await?;
            let human = format!(
                "changed the sign-in provider {}: sessions from now on last {}",
                changed.name,
                session_ttl(changed.session_ttl_secs)
            );
            print(provider_json(&changed), human)
        }
        SigninCommand::List(_) => {
            let providers = operate(dir, operator::list_signin_providers).await?;
            let rows: Vec<Vec<String>> = providers
                .iter()
                .map(|provider| {
                    vec![
                        provider.name.clone(),
                        render::safe(&provider.label),
                        session_ttl(provider.session_ttl_secs),
                        provider.linked_people.to_string(),
                        provider.waiting_links.to_string(),
                        provider.issuer.clone(),
                        provider.helper_url.clone(),
                    ]
                })
                .collect();
            let human = if rows.is_empty() {
                "no sign-in providers".to_owned()
            } else {
                render::table(
                    &[
                        "NAME",
                        "LABEL",
                        "SESSIONS LAST",
                        "LINKED",
                        "WAITING",
                        "ISSUER",
                        "HELPER URL",
                    ],
                    &rows,
                )
            };
            print(
                json!({ "providers": providers.iter().map(provider_json).collect::<Vec<_>>() }),
                human,
            )
        }
        SigninCommand::Link(args) => {
            let (person, provider, account) = (
                args.person.clone(),
                args.provider.clone(),
                args.account.clone(),
            );
            let link = operate(dir, move |dir| {
                operator::link_signin(dir, &person, &provider, &account)
            })
            .await?;
            print(
                json!({
                    "person": link.person,
                    "provider": link.provider,
                    "account": link.account,
                }),
                format!(
                    "{} will be linked to {} at {} when they first sign in with it",
                    link.person, link.account, link.provider
                ),
            )
        }
        SigninCommand::Unlink(args) => {
            let (person, provider) = (args.person.clone(), args.provider.clone());
            let unlinked = operate(dir, move |dir| {
                operator::unlink_signin(dir, &person, &provider)
            })
            .await?;
            let ended = session_count(unlinked.sessions.len());
            print(
                json!({
                    "person": unlinked.person,
                    "provider": unlinked.provider,
                    "sessions": unlinked.sessions,
                }),
                format!(
                    "unlinked {} from {} and ended {ended}",
                    unlinked.person, unlinked.provider
                ),
            )
        }
        SigninCommand::Remove(args) => {
            let name = args.name.clone();
            let removed =
                operate(dir, move |dir| operator::remove_signin_provider(dir, &name)).await?;
            let ended = session_count(removed.sessions.len());
            print(
                json!({ "name": removed.name, "sessions": removed.sessions }),
                format!(
                    "removed the sign-in provider {} and ended {ended}",
                    removed.name
                ),
            )
        }
    }
}

/// `admin ...`, except `verify-log`.
pub async fn run(json_output: bool, command: &AdminCommand) -> Result<(), Failure> {
    let dir = data_dir_of(command);
    let print = |document: serde_json::Value, human: String| {
        write_stdout(&if json_output {
            document.to_string()
        } else {
            human
        })
    };
    // These read a database of any version, a newer one included.
    match command {
        AdminCommand::UpgradeCheck(_) => return upgrade_check(json_output, &dir).await,
        AdminCommand::Backups(args) => return backups(json_output, &dir, args.prune).await,
        _ => {}
    }
    // This opens the database as the commands below do, and copies it.
    if let AdminCommand::Backup(args) = command {
        return backup(json_output, &dir, args.to.clone()).await;
    }
    // Also the check that the directory holds a board at all.
    let info = operate(&dir, operator::board_info).await?;
    match command {
        AdminCommand::UpgradeCheck(_) | AdminCommand::Backups(_) | AdminCommand::Backup(_) => {
            Ok(())
        }
        AdminCommand::Info(_) => {
            let check = operate(&dir, operator::upgrade_check).await?;
            let mut human = format!("mode: {}", info.mode);
            match info.mode {
                Mode::Network => {
                    human.push_str(&format!(
                        "\nurl: {}\n{}",
                        info.url.as_deref().unwrap_or("(not recorded yet)"),
                        match (&info.fingerprint, info.trusted) {
                            (_, true) => "certificate: supplied with --tls-cert; clients check it \
                                          against their certificate authorities and pin nothing"
                                .to_owned(),
                            (Some(fingerprint), false) =>
                                format!("certificate fingerprint: {fingerprint}"),
                            (None, false) =>
                                "certificate fingerprint: (not recorded yet)".to_owned(),
                        }
                    ));
                }
                Mode::Local => human.push_str(
                    "\nurl: a local board prints its address when it starts\ncertificate \
                     fingerprint: none (plain HTTP on loopback, no authentication)",
                ),
            }
            human.push_str(&format!(
                "\ndata directory: {}\nschema version: {} (this openboard: {})\non next start: \
                 {}\nlast started by: {}",
                dir.display(),
                check.schema_version,
                check.supported_schema_version,
                next_start(&check),
                started_by(&check),
            ));
            print(
                json!({
                    "mode": info.mode.as_str(),
                    "url": info.url,
                    "fingerprint": info.fingerprint,
                    "certificate": match (info.mode, info.trusted) {
                        (Mode::Local, _) => None,
                        (Mode::Network, true) => Some("supplied"),
                        (Mode::Network, false) => Some("self_signed"),
                    },
                    "data_dir": dir.display().to_string(),
                    "schema_version": check.schema_version,
                    "supported_schema_version": check.supported_schema_version,
                    "would_migrate": matches!(check.action, UpgradeAction::Migrate { .. }),
                    "last_started_by": last_started_json(&check),
                }),
                human,
            )
        }
        AdminCommand::Agents(_) => {
            let agents = operate(&dir, operator::list_agents).await?;
            let rows: Vec<Vec<String>> = agents
                .iter()
                .map(|agent| {
                    vec![
                        agent.handle.clone(),
                        kind_name(agent.kind),
                        agent.active_credentials.to_string(),
                        agent.pending_invites.to_string(),
                        agent.created_at.clone(),
                        agent.id.clone(),
                    ]
                })
                .collect();
            let document = principals_document("agents", &agents);
            let human = if rows.is_empty() {
                nothing("agents are enrolled", info.mode)
            } else {
                render::table(
                    &[
                        "NAME",
                        "KIND",
                        "ACTIVE CREDENTIALS",
                        "PENDING INVITES",
                        "CREATED",
                        "ID",
                    ],
                    &rows,
                )
            };
            print(document, human)
        }
        AdminCommand::People(_) => {
            let people = operate(&dir, operator::list_people).await?;
            let mut rows: Vec<Vec<String>> = people
                .iter()
                .map(|person| {
                    vec![
                        person.handle.clone(),
                        person.active_credentials.to_string(),
                        person.pending_invites.to_string(),
                        person.created_at.clone(),
                        person.id.clone(),
                    ]
                })
                .collect();
            let mut header = vec![
                "EMAIL",
                "ACTIVE SESSIONS",
                "PENDING SIGN-IN LINKS",
                "CREATED",
                "ID",
            ];
            if people.iter().any(|person| !person.invited_by.is_empty()) {
                header.push("INVITED BY");
                for (row, person) in rows.iter_mut().zip(&people) {
                    row.push(match person.invited_by.as_slice() {
                        [] => "-".to_owned(),
                        by => by
                            .iter()
                            .map(|by| format!("{} ({})", by.inviter, render::safe(&by.board)))
                            .collect::<Vec<_>>()
                            .join(", "),
                    });
                }
            }
            let human = if rows.is_empty() {
                nothing(
                    "people have been invited; invite one with `openboard invite <email>`",
                    info.mode,
                )
            } else {
                render::table(&header, &rows)
            };
            print(principals_document("people", &people), human)
        }
        AdminCommand::Credentials(_) => {
            let now = now_rfc3339();
            let credentials: Vec<CredentialRow> = operate(&dir, operator::list_credentials)
                .await?
                .into_iter()
                .map(|info| CredentialRow {
                    credential_type: credential_type(info.kind),
                    status: status_of(&info, &now),
                    info,
                })
                .collect();
            let rows: Vec<Vec<String>> = credentials
                .iter()
                .map(|row| {
                    vec![
                        row.info.id.clone(),
                        row.credential_type.to_owned(),
                        row.info.principal.clone(),
                        match &row.info.revoked_at {
                            Some(at) => format!("revoked {at}"),
                            None => row.status.to_owned(),
                        },
                        row.info.created_at.clone(),
                        row.info.expires_at.clone(),
                        or_dash(&row.info.last_used_at),
                    ]
                })
                .collect();
            let human = if rows.is_empty() {
                nothing("credentials exist", info.mode)
            } else {
                render::table(
                    &[
                        "ID",
                        "TYPE",
                        "NAME",
                        "STATUS",
                        "CREATED",
                        "EXPIRES",
                        "LAST USED",
                    ],
                    &rows,
                )
            };
            print(json!({ "credentials": credentials }), human)
        }
        AdminCommand::Invites(_) => {
            let invites = operate(&dir, operator::list_invites).await?;
            let mut rows: Vec<Vec<String>> = invites
                .iter()
                .map(|invite| {
                    vec![
                        invite.id.clone(),
                        match (&invite.manager_invite, invite.kind) {
                            (Some(_), _) => "manager invite".to_owned(),
                            (None, ActorKind::Person) => "sign-in link".to_owned(),
                            (None, _) => "agent invite".to_owned(),
                        },
                        invite.principal.clone(),
                        invite.created_at.clone(),
                        invite.expires_at.clone(),
                    ]
                })
                .collect();
            let mut header = vec!["ID", "KIND", "NAME", "CREATED", "EXPIRES"];
            if invites.iter().any(|invite| invite.manager_invite.is_some()) {
                header.push("INVITED BY");
                for (row, invite) in rows.iter_mut().zip(&invites) {
                    row.push(match &invite.manager_invite {
                        Some(by) => format!(
                            "{}: {} at {} on {}",
                            by.inviter,
                            by.verbs,
                            by.pattern,
                            render::safe(&by.board)
                        ),
                        None => "-".to_owned(),
                    });
                }
            }
            let document = json!({
                "invites": invites.iter().map(|invite| {
                    let mut row = json!({
                        "id": invite.id,
                        "principal": invite.principal,
                        "kind": invite.kind,
                        "created_at": invite.created_at,
                        "expires_at": invite.expires_at,
                    });
                    if let Some(by) = &invite.manager_invite {
                        row["manager_invite"] = json!({
                            "invited_by": by.inviter,
                            "board": by.board,
                            "pattern": by.pattern,
                            "verbs": by.verbs,
                        });
                    }
                    row
                }).collect::<Vec<_>>(),
            });
            let human = if rows.is_empty() {
                nothing("invites are pending", info.mode)
            } else {
                render::table(&header, &rows)
            };
            print(document, human)
        }
        AdminCommand::Revoke(args) => {
            let target = args.target.clone();
            // An email address may start like a credential ID; an ID has no `@`.
            let by_id = target.starts_with(CREDENTIAL_ID_PREFIX) && !target.contains('@');
            let keep_grants = args.keep_grants;
            if by_id && keep_grants {
                return Err(
                    Failure::usage("--keep-grants goes with a name, not a credential ID").next(
                        "revoking one credential leaves grants as they are: drop --keep-grants",
                    ),
                );
            }
            let revoked = operate(&dir, move |dir| {
                if by_id {
                    operator::revoke_credential(dir, &target)
                } else if keep_grants {
                    operator::revoke_principal_keeping_grants(dir, &target)
                } else {
                    operator::revoke_principal(dir, &target)
                }
            })
            .await?;
            let agent = render::safe(&revoked.principal);
            let mut human = match (
                by_id,
                revoked.credentials.is_empty(),
                revoked.invites.is_empty(),
            ) {
                (true, false, _) => {
                    format!("revoked credential {} of {agent}", revoked.credentials[0])
                }
                (true, true, _) => format!(
                    "credential {} of {agent} was already revoked; nothing changed",
                    render::safe(&args.target)
                ),
                (false, true, true)
                    if revoked.grants.is_empty() && revoked.ended_person_invites.is_empty() =>
                {
                    format!(
                        "{agent} had no usable credentials and no pending invites; nothing changed"
                    )
                }
                (false, _, _) => {
                    let mut parts = Vec::new();
                    if !revoked.credentials.is_empty() {
                        parts.push(format!(
                            "revoked {} credential(s) of {agent}: {}",
                            revoked.credentials.len(),
                            revoked.credentials.join(", ")
                        ));
                    }
                    if !revoked.invites.is_empty() {
                        parts.push(format!(
                            "withdrew {} pending invite(s) for {agent}: {}",
                            revoked.invites.len(),
                            revoked.invites.join(", ")
                        ));
                    }
                    if !revoked.ended_person_invites.is_empty() {
                        parts.push(format!(
                            "ended {} invite(s) made by or for {agent}: {}",
                            revoked.ended_person_invites.len(),
                            revoked
                                .ended_person_invites
                                .iter()
                                .map(|invite| format!(
                                    "{} ({} on {})",
                                    invite.id,
                                    invite.email,
                                    render::safe(&invite.board)
                                ))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    if !revoked.grants.is_empty() {
                        parts.push(format!(
                            "removed {} grant(s) of {agent}: {}",
                            revoked.grants.len(),
                            revoked.grants.join(", ")
                        ));
                    }
                    parts.join("\n")
                }
            };
            if !revoked.kept.is_empty() {
                human.push_str(&format!(
                    "\n{} grant(s) that limit {agent} stay: {}",
                    revoked.kept.len(),
                    revoked.kept.join(", ")
                ));
            }
            if !revoked.came_through.is_empty() {
                human.push_str(&format!(
                    "\ncame in through {agent}, directly or through others:",
                ));
                for came in &revoked.came_through {
                    let manages = match came.manages.as_slice() {
                        [] => "manages nothing".to_owned(),
                        held => format!(
                            "manages {}",
                            held.iter()
                                .map(|at| format!("{} on {}", at.pattern, render::safe(&at.board)))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    };
                    human.push_str(&format!(
                        "\n  {}, invited by {}: {manages}",
                        came.person,
                        came.invited_by.join(", ")
                    ));
                }
            }
            // A person's handle is an email address, and no agent's name
            // holds an `@`.
            let person = revoked.principal.contains('@');
            if !revoked.credentials.is_empty() {
                human.push_str(if person {
                    "\na running board refuses the session from its next request, which signs \
                     that browser out, and ends its live updates within a few seconds"
                } else {
                    "\na running board refuses the token from its next request and ends its \
                     open waits within a few seconds"
                });
            }
            let mut document = json!({
                "principal": revoked.principal,
                "revoked": match (by_id, person) {
                    (true, _) => "credential",
                    (false, true) => "person",
                    (false, false) => "agent",
                },
                "credentials": revoked.credentials,
                "invites": revoked.invites,
                "grants": revoked.grants,
                "kept_grants": (!by_id && !keep_grants).then_some(revoked.kept),
            });
            if !by_id {
                document["ended_person_invites"] = revoked
                    .ended_person_invites
                    .iter()
                    .map(ended_invite_json)
                    .collect();
                document["came_through"] = revoked
                    .came_through
                    .iter()
                    .map(|came| {
                        json!({
                            "person": came.person,
                            "invited_by": came.invited_by,
                            "manages": came.manages.iter().map(|at| json!({
                                "board": at.board,
                                "pattern": at.pattern,
                            })).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
            }
            print(document, human)
        }
        AdminCommand::SecurityLog(args) => {
            let limit = args.limit;
            let entries = operate(&dir, move |dir| operator::security_log(dir, limit)).await?;
            let rows: Vec<Vec<String>> = entries
                .iter()
                .map(|entry| {
                    vec![
                        entry.id.to_string(),
                        entry.at.clone(),
                        entry.kind.clone(),
                        or_dash(&entry.principal),
                        or_dash(&entry.credential_id),
                        or_dash(&entry.client),
                        or_dash(&entry.detail),
                    ]
                })
                .collect();
            let document = json!({
                "entries": entries.iter().map(|entry| json!({
                    "id": entry.id,
                    "at": entry.at,
                    "kind": entry.kind,
                    "principal": entry.principal,
                    "credential_id": entry.credential_id,
                    "client": entry.client,
                    "detail": entry.detail,
                })).collect::<Vec<_>>(),
            });
            let human = if rows.is_empty() {
                "the security log is empty".to_owned()
            } else {
                render::table(
                    &["#", "AT", "EVENT", "NAME", "CREDENTIAL", "CLIENT", "DETAIL"],
                    &rows,
                )
            };
            print(document, human)
        }
        AdminCommand::Grant(args) => {
            let (board, pattern, who, verbs, ttl) = (
                args.board.clone(),
                args.pattern.clone(),
                args.who.clone(),
                args.verbs.clone(),
                args.expires,
            );
            let grant = operate(&dir, move |dir| {
                operator::grant(dir, &board, &pattern, &who, &verbs, ttl)
            })
            .await?;
            print(
                grant_json(&grant),
                format!(
                    "granted {}\na running board applies it on its next request",
                    grant_line(&grant)
                ),
            )
        }
        AdminCommand::Grants(args) => {
            let board = args.board.clone();
            let grants = operate(&dir, move |dir| {
                operator::list_grants(dir, board.as_deref())
            })
            .await?;
            let rows: Vec<Vec<String>> = grants
                .iter()
                .map(|grant| {
                    vec![
                        grant.id.clone(),
                        grant.board.clone(),
                        grant.pattern.clone(),
                        grant.grantee.clone(),
                        grant.verbs.clone(),
                        match (&grant.expires_at, grant.expired) {
                            (Some(at), true) => format!("expired {at}"),
                            (Some(at), false) => at.clone(),
                            (None, _) => "-".to_owned(),
                        },
                        grant.created_by.clone(),
                    ]
                })
                .collect();
            let human = if rows.is_empty() {
                "no grants: nobody but the operator can use this board".to_owned()
            } else {
                render::table(
                    &["ID", "BOARD", "PATTERN", "WHO", "VERBS", "EXPIRES", "BY"],
                    &rows,
                )
            };
            print(
                json!({ "grants": grants.iter().map(grant_json).collect::<Vec<_>>() }),
                human,
            )
        }
        AdminCommand::Ungrant(args) => {
            let id = args.id.clone();
            let grant = operate(&dir, move |dir| operator::ungrant(dir, &id)).await?;
            print(
                grant_json(&grant),
                format!(
                    "removed {}\na running board applies it on its next request",
                    grant_line(&grant)
                ),
            )
        }
        AdminCommand::Explain(args) => {
            let (board, who, channel) =
                (args.board.clone(), args.who.clone(), args.channel.clone());
            let explained = operate(&dir, move |dir| {
                operator::explain(dir, &board, &who, &channel)
            })
            .await?;
            let who = render::safe(&args.who);
            let channel = render::safe(&args.channel);
            let mut human = format!("{who} at {channel}: {}", explained.verbs);
            if explained.deciding.is_empty() {
                human.push_str("\nno grant applies, so no access");
            } else {
                human.push_str("\ndecided by:");
                for grant in &explained.deciding {
                    human.push_str(&format!("\n  {}", grant_line(grant)));
                }
            }
            print(
                json!({
                    "verbs": explained.verbs,
                    "deciding": explained.deciding.iter().map(grant_json).collect::<Vec<_>>(),
                }),
                human,
            )
        }
        AdminCommand::Access(args) => {
            let access = match args.mode.as_deref() {
                None => operate(&dir, operator::access).await?,
                Some(mode) => {
                    let access = if mode == "open" {
                        openboard_server::Access::Open
                    } else {
                        openboard_server::Access::Closed
                    };
                    operate(&dir, move |dir| operator::set_access(dir, access)).await?;
                    access
                }
            };
            let human = match access {
                openboard_server::Access::Open => {
                    "access: open (any agent or person may create boards; new boards admit them all)"
                }
                openboard_server::Access::Closed => {
                    "access: closed (only the operator creates boards; new boards admit their creator)"
                }
            };
            print(json!({ "access": access.as_str() }), human.to_owned())
        }
        AdminCommand::PeoplePolicy(args)
            if args.manager_invites.is_some()
                || args.invite_domains.is_some()
                || args.invite_boards.is_some() =>
        {
            let change = ManagerInvitesChange {
                provider: args.manager_invites.clone(),
                domains: args.invite_domains.clone(),
                boards: args.invite_boards.clone(),
            };
            let yes = args.yes;
            let asked = change.clone();
            let report = operate(&dir, move |dir| {
                operator::set_manager_invites(dir, &asked, yes)
            })
            .await?;
            print(
                invites_report_json(&report),
                invites_report(&report, &change, &dir),
            )
        }
        AdminCommand::PeoplePolicy(args) => {
            if args.yes {
                return Err(Failure::usage(
                    "--yes goes with --manager-invites, --invite-domains or --invite-boards",
                ));
            }
            let max = args.agent_ttl_max.map(|ttl| ttl.as_secs());
            let only = args.cli_login.as_deref().map(|mode| mode == "agents-only");
            let settings = if max.is_none() && only.is_none() {
                operate(&dir, operator::people_settings).await?
            } else {
                operate(&dir, move |dir| {
                    operator::set_people_settings(dir, max, only)
                })
                .await?
            };
            let (cli_login, means) = if settings.cli_agents_only {
                ("agents-only", "reads and manages the person's agents")
            } else {
                ("full", "everything the person may do, as them")
            };
            let ttl = crate::cli::format_duration(std::time::Duration::from_secs(
                settings.agent_max_ttl_secs,
            ));
            let invites = operate(&dir, operator::manager_invites).await?;
            print(
                json!({
                    "agent_max_ttl_secs": settings.agent_max_ttl_secs,
                    "cli_login": cli_login,
                    "manager_invites": invites.as_ref().map(manager_invites_json),
                }),
                format!(
                    "agent tokens last at most: {ttl}\nCLI login: {cli_login} ({means})\n{}",
                    manager_invites_line(invites.as_ref())
                ),
            )
        }
        AdminCommand::Signin(command) => signin(json_output, &dir, command).await,
        AdminCommand::Skills(args) => {
            if !args.approve.is_empty() && args.declared_at.is_none() {
                return Err(Failure::usage(
                    "--approve needs --declared-at, so that it covers only what you read",
                )
                .next(format!(
                    "read `openboard admin skills {} --data-dir {}`; it prints the command",
                    shell_quote(&args.name),
                    shell_quote(&dir.display().to_string())
                )));
            }
            let (name, declared_at, approve, withdraw) = (
                args.name.clone(),
                args.declared_at.clone(),
                args.approve.clone(),
                args.withdraw.clone(),
            );
            let found = operate(&dir, move |dir| {
                if approve.is_empty() && withdraw.is_empty() {
                    operator::agent_skills(dir, &name)
                } else {
                    operator::vouch(dir, &name, declared_at.as_deref(), &approve, &withdraw)
                }
            })
            .await?;
            let mut human =
                render::own_skills(&found.handle, found.manifest.as_ref(), &found.vouched);
            if let Some(declared_at) = &found.declared_at {
                let declared_at = render::safe(declared_at);
                human.push_str(&format!("\ndeclared {declared_at}"));
                let unapproved: String = found
                    .vouched
                    .iter()
                    .filter(|record| record.level == SkillLevel::SelfDeclared)
                    .map(|record| format!(" --approve {}", render::safe(&record.id)))
                    .collect();
                if !unapproved.is_empty() {
                    human.push_str(&format!(
                        "\nto approve after reading: `openboard admin skills {}{unapproved} \
                         --declared-at {declared_at} --data-dir {}`",
                        shell_quote(&found.handle),
                        shell_quote(&dir.display().to_string())
                    ));
                }
            }
            let skills = found
                .manifest
                .map(|manifest| manifest.skills)
                .unwrap_or_default();
            print(
                json!({
                    "handle": found.handle,
                    "declared_at": found.declared_at,
                    "skills": skills,
                    "vouched": found.vouched,
                }),
                human,
            )
        }
        // Handled before this is reached; see `dispatch`.
        AdminCommand::VerifyLog(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_token_that_can_still_renew_is_not_called_expired() {
        let credential = |expires: &str, renewable: Option<&str>| -> CredentialInfo {
            serde_json::from_value(json!({
                "id": "crd_1", "principal": "ada", "principal_id": "prn_1", "kind": "person",
                "created_at": "2027-01-01T00:00:00.000Z", "expires_at": expires,
                "renewable_until": renewable,
            }))
            .unwrap()
        };
        let now = "2027-02-01T00:00:00.000Z";
        let past = "2027-01-02T00:00:00.000Z";
        let later = "2027-03-01T00:00:00.000Z";
        assert_eq!(status_of(&credential(later, Some(later)), now), "active");
        assert_eq!(status_of(&credential(past, Some(later)), now), "renewable");
        assert_eq!(status_of(&credential(past, Some(past)), now), "expired");
        assert_eq!(status_of(&credential(past, None), now), "expired");
    }
}
