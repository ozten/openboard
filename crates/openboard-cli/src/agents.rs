use std::io::{IsTerminal, Read};

use openboard_api::agents::Manifest;

use crate::error::{codes, Failure};
use crate::{render, Ctx};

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
    ctx.print(&list, || render::agents(&list, local))
}
