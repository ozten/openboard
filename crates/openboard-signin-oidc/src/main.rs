//! The helper signs a person in at an OpenID Connect provider and hands the
//! browser a short-lived, board-bound assertion.

use std::process::ExitCode;

use openboard_signin::{App, Config, Env, Helper, Site};
use url::Url;

mod oidc;
#[cfg(test)]
mod tests;
mod token;

use oidc::Oidc;

const HELPER: Helper = Helper {
    program: "openboard-signin-oidc",
    env: Env {
        prefix: "OPENBOARD_OIDC",
        label: "OIDC",
    },
    port: 7880,
};

fn valid_provider_name(name: &str) -> bool {
    name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && name != "github"
}

fn app(
    provider: String,
    issuer: String,
    config: Config,
    allow_http: bool,
) -> Result<App<Oidc>, String> {
    let env = HELPER.env;
    if !valid_provider_name(&provider) {
        return Err(format!(
            "{} must be a lowercase name of up to 32 letters, digits and hyphens, not github",
            env.name("PROVIDER")
        ));
    }
    if !valid_issuer(&issuer, allow_http) {
        return Err(format!(
            "{} must be an HTTPS URL without credentials, query or fragment, not GitHub",
            env.name("ISSUER")
        ));
    }
    let oidc = Oidc::new(
        issuer.clone(),
        config.client_id.clone(),
        config.client_secret.clone(),
        allow_http,
    )?;
    assemble(provider, issuer, config, oidc)
}

fn assemble(
    provider: String,
    issuer: String,
    config: Config,
    oidc: Oidc,
) -> Result<App<Oidc>, String> {
    let site = Site {
        cookie: format!("__Host-openboard-{provider}-flow"),
        provider,
        issuer: Some(issuer),
        bad_callback: "Invalid or expired company sign-in. Start again from Openboard.",
        // Some providers issue codes of a few thousand characters.
        max_code: 4096,
    };
    App::new(
        &HELPER.env,
        site,
        config.board_origin,
        &config.helper_url,
        config.signer,
        oidc,
    )
}

fn valid_issuer(issuer: &str, allow_http: bool) -> bool {
    issuer.trim_end_matches('/') != "https://github.com"
        && Url::parse(issuer).is_ok_and(|url| {
            oidc::allowed_scheme(&url, allow_http)
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

#[tokio::main]
async fn main() -> ExitCode {
    openboard_signin::main(HELPER, |env| {
        app(
            env.required("PROVIDER")?,
            env.required("ISSUER")?,
            Config::from_env(env)?,
            false,
        )
    })
    .await
}
