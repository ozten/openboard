//! The helper exchanges GitHub OAuth credentials for a short-lived, board-bound
//! assertion. Only the assertion goes back to the browser.

use std::process::ExitCode;

use axum::http::{header, StatusCode};
use openboard_signin::{
    fetch_json, http_client, Account, App, Callback, Config, Env, Failure, Flow, Helper, Provider,
    Site,
};
use reqwest::{Client, Url};
use serde::{de::DeserializeOwned, Deserialize};

#[cfg(test)]
mod tests;

const HELPER: Helper = Helper {
    program: "openboard-signin-github",
    env: Env {
        prefix: "OPENBOARD_GITHUB",
        label: "GitHub",
    },
    port: 7879,
};

const GITHUB_FAILED: Failure = (
    StatusCode::BAD_GATEWAY,
    "Could not complete GitHub sign-in.",
);

struct Github {
    authorize: Url,
    exchange: Url,
    user: Url,
    emails: Url,
}

impl Github {
    fn new(oauth: &Url, api: &Url) -> Self {
        let mut emails = api.join("/user/emails").expect("valid GitHub API URL");
        emails.query_pairs_mut().append_pair("per_page", "100");
        Self {
            authorize: oauth
                .join("/login/oauth/authorize")
                .expect("valid GitHub OAuth URL"),
            exchange: oauth
                .join("/login/oauth/access_token")
                .expect("valid GitHub OAuth URL"),
            user: api.join("/user").expect("valid GitHub API URL"),
            emails,
        }
    }

    fn production() -> Self {
        Self::new(
            &Url::parse("https://github.com").expect("valid GitHub OAuth origin"),
            &Url::parse("https://api.github.com").expect("valid GitHub API origin"),
        )
    }
}

struct GithubProvider {
    github: Github,
    client_id: String,
    client_secret: String,
    client: Client,
}

fn app(config: Config, github: Github) -> Result<App<GithubProvider>, String> {
    let client = http_client(concat!(
        "openboard-signin-github/",
        env!("CARGO_PKG_VERSION")
    ))
    .ok_or("could not initialize the GitHub HTTP client")?;
    let provider = GithubProvider {
        github,
        client_id: config.client_id,
        client_secret: config.client_secret,
        client,
    };
    let site = Site {
        cookie: "__Host-openboard-github-flow".into(),
        provider: "github".into(),
        issuer: None,
        bad_callback: "Invalid or expired GitHub sign-in. Start again from Openboard.",
        max_code: 1024,
    };
    App::new(
        &HELPER.env,
        site,
        config.board_origin,
        &config.helper_url,
        config.signer,
        provider,
    )
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    token_type: String,
}

#[derive(Deserialize)]
struct User {
    id: u64,
    login: String,
}

#[derive(Deserialize)]
struct Email {
    email: String,
    primary: bool,
    verified: bool,
}

async fn github_json<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T, Failure> {
    fetch_json(request).await.ok_or(GITHUB_FAILED)
}

impl Provider for GithubProvider {
    async fn authorize(&self, flow: &Flow) -> Result<Url, Failure> {
        let mut authorize = self.github.authorize.clone();
        authorize.query_pairs_mut().extend_pairs([
            ("client_id", self.client_id.as_str()),
            ("redirect_uri", &flow.redirect_uri),
            ("scope", "user:email"),
            ("allow_signup", "false"),
            ("state", &flow.state),
            ("code_challenge_method", "S256"),
            ("code_challenge", &flow.challenge),
        ]);
        Ok(authorize)
    }

    async fn identify(&self, flow: &Flow, callback: &Callback) -> Result<Account, Failure> {
        let token: Token = github_json(
            self.client
                .post(self.github.exchange.clone())
                .header(header::ACCEPT, "application/json")
                .form(&[
                    ("client_id", self.client_id.as_str()),
                    ("client_secret", &self.client_secret),
                    ("code", &callback.code),
                    ("redirect_uri", &flow.redirect_uri),
                    ("code_verifier", &flow.verifier),
                ]),
        )
        .await?;
        if token.access_token.is_empty() || !token.token_type.eq_ignore_ascii_case("bearer") {
            return Err(GITHUB_FAILED);
        }
        let api = |url: &Url| {
            self.client
                .get(url.clone())
                .header(header::ACCEPT, "application/vnd.github+json")
                .bearer_auth(&token.access_token)
        };
        let user: User = github_json(api(&self.github.user)).await?;
        let emails: Vec<Email> = github_json(api(&self.github.emails)).await?;
        let email = emails
            .into_iter()
            .find(|entry| entry.primary && entry.verified && !entry.email.trim().is_empty())
            .ok_or((
                StatusCode::FORBIDDEN,
                "GitHub did not provide a verified primary email.",
            ))?;
        if user.id == 0 || user.login.trim().is_empty() {
            return Err(GITHUB_FAILED);
        }
        Ok(Account {
            subject: user.id.to_string(),
            login: user.login,
            email: email.email,
        })
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    openboard_signin::main(HELPER, |env| {
        app(Config::from_env(env)?, Github::production())
    })
    .await
}
