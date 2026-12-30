use std::io::{IsTerminal, Read};

use openboard_api::agents::{Manifest, Skill, SkillRecord, VouchRequest};
use openboard_api::codes as api_codes;
use openboard_api::tokens::Agent;

use crate::cli::{AgentApproveArgs, AgentSkillsArgs, SkillsArgs};
use crate::compat::SKILLS;
use crate::error::{codes, Failure};
use crate::{render, shell_quote, Ctx};

const MANIFEST_FILE_BYTES: u64 = 64 * 1024;

pub fn read_manifest(path: &str) -> Result<Manifest, Failure> {
    let mut bytes = Vec::new();
    let read = if path == "-" {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            return Err(Failure::usage("no manifest was given")
                .next("pipe it on stdin, or pass --file with a JSON file"));
        }
        stdin
            .lock()
            .take(MANIFEST_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
    } else {
        std::fs::File::open(path)
            .and_then(|file| file.take(MANIFEST_FILE_BYTES + 1).read_to_end(&mut bytes))
    };
    read.map_err(|error| {
        Failure::new(
            codes::IO,
            format!("cannot read the manifest {path}: {error}"),
        )
        .next("pass --file with a JSON file, or `-` to read it from stdin")
    })?;
    let hint = "see `openboard agent declare --help` for the fields";
    if bytes.len() as u64 > MANIFEST_FILE_BYTES {
        return Err(Failure::usage("the manifest is larger than 64 KiB").next(hint));
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        Failure::usage(format!(
            "the manifest is not valid: {}",
            render::safe(&error.to_string())
        ))
        .next(hint)
    })
}

pub async fn declare(ctx: &Ctx<'_>, manifest: &Manifest) -> Result<(), Failure> {
    let declared = ctx.client.declare_manifest(manifest).await?;
    ctx.print(&declared, || render::declared(&declared))
}

pub async fn list(ctx: &Ctx<'_>) -> Result<(), Failure> {
    let list = ctx.client.board_agents().await?;
    let local = ctx.target.url.starts_with("http://");
    let leveled = ctx.client.require(SKILLS).is_ok();
    ctx.print(&list, || render::agents(&list, local, leveled))
}

pub async fn skills(ctx: &Ctx<'_>, args: &SkillsArgs) -> Result<(), Failure> {
    let skills = ctx.client.board_skills().await?;
    let local = !ctx.target.is_network();
    ctx.print(&skills, || {
        render::board_skills(&skills, local, args.wanted)
    })
}

async fn mine(ctx: &Ctx<'_>, name: &str) -> Result<Agent, Failure> {
    if !ctx.target.is_network() {
        return Err(Failure::usage(
            "a local board has no agents of a person, and checks nobody's skills",
        )
        .next("approving skills is for network boards"));
    }
    let list = ctx.client.my_agents().await?;
    ctx.client.require(SKILLS)?;
    let names: Vec<String> = list
        .agents
        .iter()
        .map(|agent| render::safe(&agent.name))
        .collect();
    list.agents
        .into_iter()
        .find(|agent| agent.name == name)
        .ok_or_else(|| {
            Failure::new(
                api_codes::NOT_FOUND,
                format!("you have no agent named {}", render::safe(name)),
            )
            .next(if names.is_empty() {
                "make one with `openboard --as <name> agent token --can ...`".to_owned()
            } else {
                format!("your agents are: {}", names.join(", "))
            })
        })
}

fn manifest_of(agent: &Agent) -> Result<(&Manifest, &str), Failure> {
    match (&agent.manifest, &agent.declared_at) {
        (Some(manifest), Some(declared_at)) => Ok((manifest, declared_at)),
        _ => Err(Failure::new(
            api_codes::NOT_FOUND,
            format!("{} has declared no manifest", render::safe(&agent.handle)),
        )
        .next("run the agent and have it declare one with `openboard agent declare`")),
    }
}

pub async fn show_skills(ctx: &Ctx<'_>, args: &AgentSkillsArgs) -> Result<(), Failure> {
    let agent = mine(ctx, &args.name).await?;
    let (manifest, declared_at) = manifest_of(&agent)?;
    ctx.print(&agent_document(&agent), || {
        let mut out = render::own_skills(&agent.handle, Some(manifest), &agent.vouched);
        let declared_at = render::safe(declared_at);
        out.push_str(&format!("\ndeclared {declared_at}"));
        if !manifest.skills.is_empty() {
            out.push_str(&format!(
                "\nto approve after reading: `openboard agent approve {name} --all --declared-at \
                 {declared_at}` (or name skills in place of --all); to undo: \
                 `openboard agent withdraw {name} <skill>`",
                name = shell_quote(&agent.name)
            ));
        }
        out
    })
}

#[derive(serde::Serialize)]
struct OwnSkills<'a> {
    handle: &'a str,
    declared_at: Option<&'a str>,
    skills: &'a [Skill],
    vouched: &'a [SkillRecord],
}

fn agent_document(agent: &Agent) -> OwnSkills<'_> {
    OwnSkills {
        handle: &agent.handle,
        declared_at: agent.declared_at.as_deref(),
        skills: agent
            .manifest
            .as_ref()
            .map_or(&[], |manifest| &manifest.skills),
        vouched: &agent.vouched,
    }
}

pub async fn approve(ctx: &Ctx<'_>, args: &AgentApproveArgs) -> Result<(), Failure> {
    let Some(declared_at) = &args.declared_at else {
        return Err(Failure::usage(
            "approving needs --declared-at, so that it covers only what you read",
        )
        .next(format!(
            "read `openboard agent skills {}`; it prints the command",
            shell_quote(&args.name)
        )));
    };
    let agent = mine(ctx, &args.name).await?;
    let (manifest, _) = manifest_of(&agent)?;
    let approve: Vec<String> = if args.all {
        manifest.skills.iter().map(|s| s.id.clone()).collect()
    } else {
        args.skills.clone()
    };
    if approve.is_empty() {
        return Err(Failure::new(
            api_codes::NOT_FOUND,
            format!("{} declares no skills", render::safe(&agent.handle)),
        )
        .next("have the agent declare a manifest with skills"));
    }
    let request = VouchRequest {
        declared_at: Some(declared_at.clone()),
        approve: approve.clone(),
        withdraw: Vec::new(),
    };
    send(ctx, &agent, &request, "approved", &approve).await
}

pub async fn withdraw(ctx: &Ctx<'_>, name: &str, skills: &[String]) -> Result<(), Failure> {
    let agent = mine(ctx, name).await?;
    let request = VouchRequest {
        declared_at: None,
        approve: Vec::new(),
        withdraw: skills.to_vec(),
    };
    send(ctx, &agent, &request, "withdrew approval of", skills).await
}

async fn send(
    ctx: &Ctx<'_>,
    agent: &Agent,
    request: &VouchRequest,
    did: &str,
    named: &[String],
) -> Result<(), Failure> {
    let answer = ctx
        .client
        .vouch(&agent.id, request)
        .await
        .map_err(|failure| {
            let again = format!(
                "read the skills again with `openboard agent skills {}`, then retry",
                shell_quote(&agent.name)
            );
            match failure.code.as_str() {
                api_codes::REVISION_CONFLICT | api_codes::INVALID_REQUEST
                    if failure.status.is_some() =>
                {
                    failure.next(again)
                }
                _ => failure,
            }
        })?;
    ctx.print(&answer, || {
        let declared = agent.manifest.as_ref().map(|manifest| Manifest {
            skills: manifest
                .skills
                .iter()
                .filter(|skill| named.contains(&skill.id))
                .cloned()
                .collect(),
            ..manifest.clone()
        });
        let mut out = format!(
            "{did} for {}",
            render::own_skills(&answer.handle, declared.as_ref(), &answer.vouched)
        );
        for id in named {
            let shown = declared
                .as_ref()
                .is_some_and(|manifest| manifest.skills.iter().any(|skill| skill.id == *id));
            if !shown {
                out.push_str(&format!("\n  {}: not declared", render::safe(id)));
            }
        }
        out
    })
}
