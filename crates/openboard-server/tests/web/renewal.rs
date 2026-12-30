//! Renewing an agent's token: the same credential gets a new secret and a
//! later expiry.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::agents::worker;
use super::{error_of, Browser, Net, MESSAGES};
use openboard_api::tokens::{
    token_path, TokenMinted, MIN_RENEWABLE_TTL_SECS, RENEW_PATH, TOKENS_PATH,
};
use openboard_api::{codes, EventsResponse, RENEW_DUE, RENEW_HEADER};
use openboard_server::{operator, DB_FILE_NAME};
use reqwest::{Method, Response, StatusCode};
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const EVENTS: &str = "/v1/boards/general/events";
const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// A request for a token that lasts an hour and renews for a day.
fn renewable_request() -> Value {
    let mut request = worker();
    request["ttl_secs"] = json!(HOUR);
    request["renew_secs"] = json!(DAY);
    request["machine"] = json!("laptop");
    request
}

fn due(response: &Response) -> bool {
    match response.headers().get(RENEW_HEADER) {
        None => false,
        Some(value) => {
            assert_eq!(value, RENEW_DUE);
            true
        }
    }
}

fn id(token: &TokenMinted) -> &str {
    &token.info.credential.id
}

impl Net {
    /// A board, ada signed in and allowed `build/`, and a renewable token of
    /// ada's agent.
    async fn renewal_board() -> (Self, Browser, TokenMinted) {
        let (board, _) = Net::agent_board().await;
        let ada = board.sign_in(ADA).await;
        board.allow("build/", ADA, "read,post");
        let agent = board.renewable(&ada).await;
        (board, ada, agent)
    }

    async fn renewable(&self, browser: &Browser) -> TokenMinted {
        let response = self.connect(browser, renewable_request()).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json().await.unwrap()
    }

    async fn renew(&self, token: &str) -> Response {
        self.http
            .post(self.at(RENEW_PATH))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    /// Puts every renewable token past half of its lifetime, without moving
    /// an expiry later.
    fn make_due(&self) {
        self.sql(&format!(
            "UPDATE credentials SET expires_ms = min(expires_ms, {})
              WHERE renew_ttl_ms IS NOT NULL",
            now_ms() + 29 * 60 * 1000
        ));
    }

    /// Renews a token that is made due first.
    async fn renewed(&self, token: &str) -> TokenMinted {
        self.make_due();
        let response = self.renew(token).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!due(&response), "a token just renewed is not due");
        response.json().await.unwrap()
    }

    async fn get_with(&self, token: &str, path: &str) -> Response {
        self.http
            .get(self.at(path))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    /// Makes the token expire this long from now, or this long ago.
    fn expires_in(&self, token: &TokenMinted, ms: i64) {
        self.sql(&format!(
            "UPDATE credentials SET expires_ms = {} WHERE id = '{}'",
            now_ms() + ms,
            id(token)
        ));
    }

    /// Moves every replacement a minute and a second into the past.
    fn age_replaced_secrets(&self) {
        self.sql("UPDATE replaced_secrets SET replaced_ms = replaced_ms - 61000");
    }

    fn count(&self, sql: &str) -> i64 {
        rusqlite::Connection::open(self.data_dir().join(DB_FILE_NAME))
            .unwrap()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }

    fn revoked(&self, token: &TokenMinted) -> bool {
        self.count(&format!(
            "SELECT count(*) FROM credentials WHERE id = '{}' AND revoked_ms IS NOT NULL",
            id(token)
        )) == 1
    }

    /// The security log entries of one kind about one credential, as
    /// `detail` texts.
    fn logged(&self, kind: &str, token: &TokenMinted) -> Vec<String> {
        operator::security_log(&self.data_dir(), None)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.kind == kind && entry.credential_id.as_deref() == Some(id(token)))
            .map(|entry| entry.detail.unwrap_or_default())
            .collect()
    }
}

#[tokio::test]
async fn renewing_keeps_the_credential_and_its_children_and_extends_it() {
    let (board, _, agent) = Net::renewal_board().await;
    assert!(agent.info.credential.renewable_until.is_some());
    let child: TokenMinted = board
        .mint_with(&agent.token, worker())
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(child.info.credential.renewable_until, None);
    board.expires_in(&agent, 60_000);
    let before: openboard_api::auth::WhoAmI = board
        .get_with(&agent.token, "/v1/whoami")
        .await
        .json()
        .await
        .unwrap();

    let renewed = board.renewed(&agent.token).await;
    assert_ne!(renewed.token, agent.token);
    assert_eq!(renewed.info.board, agent.info.board);
    assert_eq!(renewed.info.can, agent.info.can);
    let (old, new) = (&agent.info.credential, &renewed.info.credential);
    assert_eq!(new.id, old.id);
    assert_eq!(new.parent, old.parent);
    assert_eq!(new.profile, old.profile);
    assert_eq!(new.agent_id, old.agent_id);
    assert_eq!(new.machine, old.machine);
    assert_eq!(new.renewable_until, old.renewable_until);
    assert!(new.expires_at > before.credential.unwrap().expires_at);
    assert!(new.expires_at >= old.expires_at);

    assert_eq!(board.token_status(&renewed.token).await, StatusCode::OK);
    assert_eq!(board.token_status(&child.token).await, StatusCode::OK);
    assert_eq!(
        board.token_status(&agent.token).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(board.logged("token.renewed", &agent).len(), 1);
}

#[tokio::test]
async fn a_renewed_token_never_expires_after_the_date_it_is_renewable_until() {
    let (board, _, agent) = Net::renewal_board().await;
    board.sql(&format!(
        "UPDATE credentials SET renewable_until_ms = {} WHERE id = '{}'",
        now_ms() + 600_000,
        id(&agent)
    ));
    board.expires_in(&agent, 10_000);
    let renewed = board.renewed(&agent.token).await;
    let credential = &renewed.info.credential;
    assert_eq!(
        Some(&credential.expires_at),
        credential.renewable_until.as_ref()
    );
    // Past half of its lifetime, but another renewal would change nothing.
    let response = board.get_with(&renewed.token, "/v1/whoami").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!due(&response));
}

#[tokio::test]
async fn an_expired_token_can_renew_and_do_nothing_else() {
    let (board, _, agent) = Net::renewal_board().await;
    board.expires_in(&agent, -1000);
    for path in ["/v1/whoami", EVENTS, TOKENS_PATH, RENEW_PATH] {
        let response = board.get_with(&agent.token, path).await;
        assert!(due(&response), "{path}");
        error_of(response, StatusCode::UNAUTHORIZED, codes::UNAUTHENTICATED).await;
    }
    let response = board.mint_with(&agent.token, worker()).await;
    assert!(due(&response));
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = board
        .http
        .post(board.at(MESSAGES))
        .bearer_auth(&agent.token)
        .json(&json!({ "channel": "build/api", "text": "too late" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let renewed = board.renewed(&agent.token).await;
    assert_eq!(board.token_status(&renewed.token).await, StatusCode::OK);
}

#[tokio::test]
async fn after_its_date_a_token_neither_works_nor_renews() {
    let (board, ada, agent) = Net::renewal_board().await;
    board.sql(&format!(
        "UPDATE credentials SET expires_ms = 1, renewable_until_ms = 1 WHERE id = '{}'",
        id(&agent)
    ));
    let response = board.get_with(&agent.token, "/v1/whoami").await;
    assert!(!due(&response));
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = board.renew(&agent.token).await;
    assert!(!due(&response));
    error_of(response, StatusCode::UNAUTHORIZED, codes::UNAUTHENTICATED).await;
    assert!(!board.agent_ids(&ada).await.contains(&id(&agent).to_owned()));
}

#[tokio::test]
async fn only_a_renewable_token_can_renew() {
    let (board, lead) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let fixed: TokenMinted = board.connect(&ada, worker()).await.json().await.unwrap();
    let leads: TokenMinted = board.mint_with(&lead, worker()).await.json().await.unwrap();
    let cli = board.cli_login(&ada).await;
    for token in [&fixed.token, &leads.token, &lead, &cli] {
        error_of(
            board.renew(token).await,
            StatusCode::FORBIDDEN,
            codes::DERIVED_TOKEN,
        )
        .await;
        assert_eq!(board.token_status(token).await, StatusCode::OK);
    }
    // A browser session is not a token.
    let response = board
        .browser(Method::POST, RENEW_PATH, &ada)
        .send()
        .await
        .unwrap();
    assert!(!due(&response));
    error_of(response, StatusCode::FORBIDDEN, codes::DERIVED_TOKEN).await;
    // A fixed token past half of its life is not told to renew, and once
    // expired it is refused like any other.
    board.expires_in(&fixed, 1000);
    assert!(!due(&board.get_with(&fixed.token, "/v1/whoami").await));
    board.expires_in(&fixed, -1000);
    let response = board.renew(&fixed.token).await;
    assert!(!due(&response));
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_replaced_secret_used_at_once_is_only_refused() {
    let (board, _, agent) = Net::renewal_board().await;
    let renewed = board.renewed(&agent.token).await;
    assert_eq!(board.token_status(&renewed.token).await, StatusCode::OK);
    let response = board.get_with(&agent.token, "/v1/whoami").await;
    assert!(!due(&response));
    error_of(response, StatusCode::UNAUTHORIZED, codes::UNAUTHENTICATED).await;
    assert_eq!(board.renew(&agent.token).await.status(), 401);
    assert!(!board.revoked(&agent));
    assert_eq!(board.token_status(&renewed.token).await, StatusCode::OK);
    assert!(board
        .logged("auth.failed", &agent)
        .iter()
        .all(|reason| reason == "replaced token"));
    assert_eq!(board.logged("auth.failed", &agent).len(), 2);
}

#[tokio::test]
async fn a_replaced_secret_used_later_revokes_the_credential_and_its_children() {
    for renew_route in [false, true] {
        let (board, _, agent) = Net::renewal_board().await;
        let child: TokenMinted = board
            .mint_with(&agent.token, worker())
            .await
            .json()
            .await
            .unwrap();
        let renewed = board.renewed(&agent.token).await;
        assert_eq!(board.token_status(&renewed.token).await, StatusCode::OK);
        board.age_replaced_secrets();
        let response = if renew_route {
            board.renew(&agent.token).await
        } else {
            board.get_with(&agent.token, "/v1/whoami").await
        };
        assert!(!due(&response));
        error_of(response, StatusCode::UNAUTHORIZED, codes::UNAUTHENTICATED).await;
        assert!(board.revoked(&agent));
        for token in [&renewed.token, &child.token] {
            assert_eq!(board.token_status(token).await, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(board.renew(&renewed.token).await.status(), 401);
        // Once, however often it is tried.
        assert_eq!(board.token_status(&agent.token).await, 401);
        assert_eq!(
            board.logged("credential.revoked", &agent),
            ["a replaced token was used"]
        );
        let log = operator::security_log(&board.data_dir(), None).unwrap();
        let entry = log
            .iter()
            .find(|entry| entry.kind == "credential.revoked")
            .unwrap();
        assert!(entry.client.is_some());
    }
}

#[tokio::test]
async fn a_replaced_secret_revokes_even_when_the_address_is_rate_limited() {
    let board = Net::start_with(|config| {
        config.limits.auth_failures_per_minute = 1;
    })
    .await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let agent = board.renewable(&ada).await;
    let renewed = board.renewed(&agent.token).await;
    assert_eq!(board.token_status(&renewed.token).await, StatusCode::OK);
    board.age_replaced_secrets();
    assert_eq!(board.token_status("obt_nonsense").await, 401);
    assert_eq!(
        board.token_status(&agent.token).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert!(board.revoked(&agent));
}

#[tokio::test]
async fn a_replaced_secret_shown_to_a_board_under_another_url_revokes_nothing() {
    let (board, _, agent) = Net::renewal_board().await;
    let renewed = board.renewed(&agent.token).await;
    assert_eq!(board.token_status(&renewed.token).await, StatusCode::OK);
    board.age_replaced_secrets();
    board.sql("UPDATE meta SET value = 'https://elsewhere.example' WHERE key = 'public_url'");
    assert_eq!(board.token_status(&agent.token).await, 401);
    assert!(!board.revoked(&agent));
    board.sql(&format!(
        "UPDATE meta SET value = '{}' WHERE key = 'public_url'",
        board.url
    ));
    assert_eq!(board.token_status(&renewed.token).await, StatusCode::OK);
}

#[tokio::test]
async fn two_renewals_with_one_secret_leave_one_working_token_and_revoke_nothing() {
    let (board, _, agent) = Net::renewal_board().await;
    let mut current = agent.token.clone();
    for _ in 0..10 {
        board.make_due();
        let (first, second) = tokio::join!(board.renew(&current), board.renew(&current));
        // The loser of the race is refused. One that the board only saw after
        // the other had won repeats the renewal, as after a lost answer.
        let mut issued = Vec::new();
        for response in [first, second] {
            if response.status() == StatusCode::OK {
                issued.push(response.json::<TokenMinted>().await.unwrap().token);
            } else {
                error_of(response, StatusCode::UNAUTHORIZED, codes::UNAUTHENTICATED).await;
            }
        }
        let mut working = Vec::new();
        for token in &issued {
            if board.token_status(token).await == StatusCode::OK {
                working.push(token.clone());
            }
        }
        assert_eq!(working.len(), 1, "{} were issued", issued.len());
        current = working.remove(0);
    }
    assert!(!board.revoked(&agent));
}

#[tokio::test]
async fn revoking_the_owner_or_the_agent_ends_renewal() {
    for revoke_owner in [false, true] {
        let (board, ada, agent) = Net::renewal_board().await;
        board.expires_in(&agent, -1000);
        if revoke_owner {
            operator::revoke_principal(&board.data_dir(), ADA).unwrap();
        } else {
            let list = board.agents(&ada).await;
            let response = board.revoke_whole(&ada, &list.agents[0].id).await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        }
        let response = board.renew(&agent.token).await;
        assert!(!due(&response));
        error_of(response, StatusCode::UNAUTHORIZED, codes::UNAUTHENTICATED).await;
    }
}

#[tokio::test]
async fn a_token_whose_owner_lost_all_access_is_not_renewed() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    let grant = operator::grant(
        &board.data_dir(),
        "general",
        "build/",
        ADA,
        "read,post",
        None,
    )
    .unwrap();
    let agent = board.renewable(&ada).await;
    operator::ungrant(&board.data_dir(), &grant.id).unwrap();
    // A grant outside the token's scope does not keep it alive either.
    board.allow("ops/", ADA, "read,post");
    error_of(
        board.renew(&agent.token).await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    // The refusal changed nothing.
    assert_eq!(board.token_status(&agent.token).await, StatusCode::OK);
    board.expires_in(&agent, -1000);
    assert_eq!(board.renew(&agent.token).await.status(), 403);
    assert_eq!(board.count("SELECT count(*) FROM replaced_secrets"), 0);
    // One verb anywhere in the scope is enough.
    board.allow("build/deep", ADA, "read");
    board.renewed(&agent.token).await;
}

#[tokio::test]
async fn an_answer_says_a_token_is_due_past_half_of_its_life() {
    let (board, _, agent) = Net::renewal_board().await;
    assert!(!due(&board.get_with(&agent.token, "/v1/whoami").await));
    board.expires_in(&agent, 31 * 60 * 1000);
    assert!(!due(&board.get_with(&agent.token, "/v1/whoami").await));
    board.expires_in(&agent, 29 * 60 * 1000);
    let response = board.get_with(&agent.token, "/v1/whoami").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(due(&response));
    // A refusal that has nothing to do with the token's life says it too.
    let response = board.get_with(&agent.token, "/v1/nowhere").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(due(&response));
    // Unknown and revoked tokens are told nothing.
    assert!(!due(&board.get_with("obt_nonsense", "/v1/whoami").await));
    board.sql(&format!(
        "UPDATE credentials SET revoked_ms = 1 WHERE id = '{}'",
        id(&agent)
    ));
    assert!(!due(&board.get_with(&agent.token, "/v1/whoami").await));
}

#[tokio::test]
async fn a_long_poll_that_ends_because_the_token_expired_says_it_is_due() {
    let (board, _, agent) = Net::renewal_board().await;
    let events: EventsResponse = board
        .get_with(&agent.token, EVENTS)
        .await
        .json()
        .await
        .unwrap();
    // Not due when the wait starts: the lifetime is made short, not the
    // expiry near.
    board.sql(&format!(
        "UPDATE credentials SET renew_ttl_ms = 100, expires_ms = {} WHERE id = '{}'",
        now_ms() + 1000,
        id(&agent)
    ));
    let response = board
        .get_with(
            &agent.token,
            &format!("{EVENTS}?wait=10&after={}", events.cursor),
        )
        .await;
    assert!(due(&response));
    error_of(response, StatusCode::UNAUTHORIZED, codes::UNAUTHENTICATED).await;
}

#[tokio::test]
async fn an_open_stream_goes_on_across_a_renewal() {
    let (board, ada, agent) = Net::renewal_board().await;
    let mut stream = board
        .get_with(&agent.token, &format!("{EVENTS}/stream"))
        .await;
    assert_eq!(stream.status(), StatusCode::OK);
    let renewed = board.renewed(&agent.token).await;
    // Several rechecks of the credential.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let posted = board
        .post_as(
            &ada,
            json!({ "channel": "build/api", "text": "after the renewal" }),
        )
        .await;
    let mut seen = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !seen.contains(&posted.message.id) {
            let chunk = stream.chunk().await.unwrap().expect("the stream goes on");
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
    })
    .await
    .expect("the event arrives");
    assert_eq!(board.token_status(&renewed.token).await, StatusCode::OK);
}

#[tokio::test]
async fn an_expired_token_that_can_renew_is_listed_and_can_be_revoked() {
    let (board, ada, agent) = Net::renewal_board().await;
    let fixed: TokenMinted = board.connect(&ada, worker()).await.json().await.unwrap();
    board.expires_in(&agent, -1000);
    board.expires_in(&fixed, -1000);
    assert_eq!(board.agent_ids(&ada).await, [id(&agent).to_owned()]);
    let list = board.agents(&ada).await;
    let tokens: Vec<_> = list.agents[0]
        .tokens
        .iter()
        .map(|token| token.credential.id.as_str())
        .collect();
    assert_eq!(tokens, [id(&agent)]);
    let response = board
        .browser(Method::DELETE, &token_path(id(&agent)), &ada)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(board.renew(&agent.token).await.status(), 401);
    assert!(board.agent_ids(&ada).await.is_empty());
}

#[tokio::test]
async fn a_renewable_token_is_asked_for_within_limits() {
    let (board, lead) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let max = 30 * DAY;
    for (ttl, renew, said) in [
        (HOUR, 0, "more than zero".to_owned()),
        (HOUR, max + 1, max.to_string()),
        (HOUR, HOUR, HOUR.to_string()),
        (DAY, HOUR, DAY.to_string()),
    ] {
        let mut request = worker();
        request["ttl_secs"] = json!(ttl);
        request["renew_secs"] = json!(renew);
        let error = error_of(
            board.connect(&ada, request).await,
            StatusCode::BAD_REQUEST,
            codes::INVALID_REQUEST,
        )
        .await;
        assert!(error.error.message.contains(&said), "{error:?}");
    }
    // The default lifetime counts when none is asked for.
    let mut request = worker();
    request["renew_secs"] = json!(8 * HOUR);
    assert_eq!(board.connect(&ada, request).await.status(), 400);

    let mut request = worker();
    request["renew_secs"] = json!(max);
    let response = board.connect(&ada, request.clone()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let agent: TokenMinted = response.json().await.unwrap();
    assert!(agent.info.credential.renewable_until.is_some());
    assert!(board.logged("token.derived", &agent)[0].contains("renewable until "));

    // Neither an agent's token nor an agent of its own can ask.
    for parent in [&agent.token, &lead] {
        let error = error_of(
            board.mint_with(parent, request.clone()).await,
            StatusCode::BAD_REQUEST,
            codes::INVALID_REQUEST,
        )
        .await;
        assert!(error.error.message.contains("own login"), "{error:?}");
    }
}

#[tokio::test]
async fn upgrading_from_schema_9_keeps_tokens_and_the_offline_tools_read_it() {
    let (board, ada, agent) = Net::renewal_board().await;
    let fixed: TokenMinted = board.connect(&ada, worker()).await.json().await.unwrap();
    let doomed: TokenMinted = board.connect(&ada, worker()).await.json().await.unwrap();
    drop(ada);
    let dir = board.stop().await;
    let data_dir = super::data_dir_of(&dir);
    rusqlite::Connection::open(data_dir.join(DB_FILE_NAME))
        .unwrap()
        .execute_batch(
            "DROP TABLE replaced_secrets;
             ALTER TABLE credentials DROP COLUMN renewable_until_ms;
             ALTER TABLE credentials DROP COLUMN renew_ttl_ms;
             ALTER TABLE credentials DROP COLUMN previous_hash;
             PRAGMA user_version = 9;",
        )
        .unwrap();
    let listed = operator::list_credentials(&data_dir).unwrap();
    let old = listed.iter().find(|c| c.id == id(&fixed)).unwrap();
    assert_eq!(old.agent_id, fixed.info.credential.agent_id);
    assert!(listed.iter().all(|c| c.renewable_until.is_none()));
    assert!(!operator::list_principals(&data_dir).unwrap().is_empty());
    operator::revoke_credential(&data_dir, id(&doomed)).unwrap();

    let board = Net::start_in(dir).await;
    // The board has a new port, so the old tokens name another board: that
    // is what a move does, and nothing to do with the upgrade.
    assert_eq!(
        board.count("SELECT count(*) FROM credentials WHERE renewable_until_ms IS NOT NULL"),
        0
    );
    assert_eq!(board.count("PRAGMA user_version"), 10);
    let ada = board.sign_in(ADA).await;
    assert!(board.agent_ids(&ada).await.contains(&id(&agent).to_owned()));
    let new = board.renewable(&ada).await;
    board.renewed(&new.token).await;
}

#[tokio::test]
async fn no_secret_of_a_renewal_reaches_the_security_log() {
    let (board, _, agent) = Net::renewal_board().await;
    let renewed = board.renewed(&agent.token).await;
    board.get_with(&agent.token, "/v1/whoami").await;
    board.get_with(&renewed.token, "/v1/whoami").await;
    board.age_replaced_secrets();
    board.get_with(&agent.token, "/v1/whoami").await;
    let log = format!(
        "{:?}",
        operator::security_log(&board.data_dir(), None).unwrap()
    );
    for token in [&agent.token, &renewed.token] {
        let secret = token.split('_').nth(1).unwrap();
        assert!(!log.contains(secret), "{log}");
    }
    assert!(!log.contains("obt_"), "{log}");
}

#[tokio::test]
async fn replaced_secrets_are_forgotten_once_their_token_cannot_renew() {
    let (board, ada, first) = Net::renewal_board().await;
    let second = board.renewable(&ada).await;
    board.renewed(&first.token).await;
    board.sql(&format!(
        "UPDATE credentials SET renewable_until_ms = 1 WHERE id = '{}'",
        id(&first)
    ));
    board.renewed(&second.token).await;
    let kept = format!(
        "SELECT count(*) FROM replaced_secrets WHERE credential_id = '{}'",
        id(&second)
    );
    assert_eq!(board.count(&kept), 1);
    assert_eq!(board.count("SELECT count(*) FROM replaced_secrets"), 1);
}

/// The answer of a renewal that never arrived: the board renewed, and the
/// agent still holds the old secret.
#[tokio::test]
async fn a_lost_renewal_answer_does_not_cost_the_token() {
    let (board, _, agent) = Net::renewal_board().await;
    let s0 = &agent.token;
    let s1 = board.renewed(s0).await.token;
    // Refused and told to renew, however long ago it was replaced.
    for _ in 0..2 {
        let response = board.get_with(s0, "/v1/whoami").await;
        assert!(due(&response));
        error_of(response, StatusCode::UNAUTHORIZED, codes::UNAUTHENTICATED).await;
        board.age_replaced_secrets();
    }
    assert!(!board.revoked(&agent));
    // It renews again, though the new secret is nowhere near due.
    let response = board.renew(s0).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!due(&response));
    let s2 = response.json::<TokenMinted>().await.unwrap().token;
    let details = board.logged("token.renewed", &agent);
    assert_eq!(details.len(), 2);
    assert!(details[1].contains("never used"), "{details:?}");
    // The secret in between is refused and revokes nothing.
    board.age_replaced_secrets();
    let response = board.get_with(&s1, "/v1/whoami").await;
    assert!(!due(&response));
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(board.renew(&s1).await.status(), 401);
    assert!(!board.revoked(&agent));
    // Lost again, and then it arrives.
    let response = board.renew(s0).await;
    assert_eq!(response.status(), StatusCode::OK);
    let s3 = response.json::<TokenMinted>().await.unwrap().token;
    assert_eq!(board.token_status(&s2).await, StatusCode::UNAUTHORIZED);
    assert!(!board.revoked(&agent));
    assert_eq!(board.token_status(&s3).await, StatusCode::OK);
    // Now the old secret is one like any other.
    board.age_replaced_secrets();
    let response = board.get_with(s0, "/v1/whoami").await;
    assert!(!due(&response));
    assert!(board.revoked(&agent));
}

#[tokio::test]
async fn the_grace_of_the_old_secret_starts_when_the_new_one_is_first_used() {
    let (board, _, agent) = Net::renewal_board().await;
    let s0 = &agent.token;
    // The answer is lost, and it is long before the agent asks again.
    board.renewed(s0).await;
    board.age_replaced_secrets();
    let s2 = board.renewed(s0).await.token;
    assert_eq!(board.token_status(&s2).await, StatusCode::OK);
    // Another process of the agent was still sending the old one.
    assert_eq!(board.token_status(s0).await, StatusCode::UNAUTHORIZED);
    assert!(!board.revoked(&agent));
    board.age_replaced_secrets();
    assert_eq!(board.token_status(s0).await, StatusCode::UNAUTHORIZED);
    assert!(board.revoked(&agent));
}

#[tokio::test]
async fn the_old_secret_repeats_a_renewal_only_until_the_new_one_is_accepted() {
    // The renew route accepts it too, even to say that it is not due.
    let (board, _, agent) = Net::renewal_board().await;
    let renewed = board.renewed(&agent.token).await;
    error_of(
        board.renew(&renewed.token).await,
        StatusCode::FORBIDDEN,
        codes::DERIVED_TOKEN,
    )
    .await;
    board.age_replaced_secrets();
    assert_eq!(board.renew(&agent.token).await.status(), 401);
    assert!(board.revoked(&agent));

    // Expired, it is not accepted by anything but a renewal.
    let (board, _, agent) = Net::renewal_board().await;
    let renewed = board.renewed(&agent.token).await;
    board.expires_in(&renewed, -1000);
    assert_eq!(board.token_status(&renewed.token).await, 401);
    assert_eq!(board.renew(&agent.token).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_secret_replaced_two_renewals_ago_revokes_nothing_until_the_current_one_is_used() {
    let (board, _, agent) = Net::renewal_board().await;
    let s1 = board.renewed(&agent.token).await.token;
    let s2 = board.renewed(&s1).await.token;
    board.age_replaced_secrets();
    let response = board.get_with(&agent.token, "/v1/whoami").await;
    assert!(!due(&response));
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(board.renew(&agent.token).await.status(), 401);
    assert!(!board.revoked(&agent));
    assert_eq!(board.token_status(&s2).await, StatusCode::OK);
    assert_eq!(board.token_status(&agent.token).await, 401);
    assert!(board.revoked(&agent));
}

#[tokio::test]
async fn a_thief_who_uses_what_a_stolen_secret_got_is_found_out() {
    // The agent renewed but has not used the answer, and may hold either the
    // secret it sent or the one it got.
    for agent_holds_the_new_one in [false, true] {
        let (board, _, agent) = Net::renewal_board().await;
        let s1 = board.renewed(&agent.token).await.token;
        let s2 = board.renewed(&agent.token).await.token;
        assert_eq!(board.token_status(&s2).await, StatusCode::OK);
        board.age_replaced_secrets();
        let held = if agent_holds_the_new_one {
            &s1
        } else {
            &agent.token
        };
        assert_eq!(board.token_status(held).await, StatusCode::UNAUTHORIZED);
        assert!(board.revoked(&agent));
        assert_eq!(board.token_status(&s2).await, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn a_thief_who_never_uses_what_a_stolen_secret_got_locks_nobody_out() {
    let (board, _, agent) = Net::renewal_board().await;
    let _thiefs = board.renewed(&agent.token).await;
    board.age_replaced_secrets();
    let response = board.get_with(&agent.token, "/v1/whoami").await;
    assert!(due(&response));
    let agents = board.renew(&agent.token).await;
    assert_eq!(agents.status(), StatusCode::OK);
    let agents: TokenMinted = agents.json().await.unwrap();
    assert_eq!(board.token_status(&agents.token).await, StatusCode::OK);
    assert!(!board.revoked(&agent));
}

#[tokio::test]
async fn repeating_a_renewal_passes_the_same_checks_as_renewing() {
    // Revoked: the token, its agent, or its owner.
    for revoked in ["token", "agent", "owner"] {
        let (board, ada, agent) = Net::renewal_board().await;
        board.renewed(&agent.token).await;
        match revoked {
            "token" => {
                operator::revoke_credential(&board.data_dir(), id(&agent)).unwrap();
            }
            "agent" => {
                let list = board.agents(&ada).await;
                board.revoke_whole(&ada, &list.agents[0].id).await;
            }
            _ => {
                operator::revoke_principal(&board.data_dir(), ADA).unwrap();
            }
        }
        let response = board.renew(&agent.token).await;
        assert!(!due(&response), "{revoked}");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{revoked}");
    }
    // Past its date: refused, however late, and nothing is revoked.
    let (board, _, agent) = Net::renewal_board().await;
    board.renewed(&agent.token).await;
    board.age_replaced_secrets();
    board.sql(&format!(
        "UPDATE credentials SET renewable_until_ms = 1 WHERE id = '{}'",
        id(&agent)
    ));
    for response in [
        board.renew(&agent.token).await,
        board.get_with(&agent.token, "/v1/whoami").await,
    ] {
        assert!(!due(&response));
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    assert!(!board.revoked(&agent));
    // The owner lost all access.
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    let grant = operator::grant(
        &board.data_dir(),
        "general",
        "build/",
        ADA,
        "read,post",
        None,
    )
    .unwrap();
    let agent = board.renewable(&ada).await;
    board.renewed(&agent.token).await;
    operator::ungrant(&board.data_dir(), &grant.id).unwrap();
    error_of(
        board.renew(&agent.token).await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    assert_eq!(board.count("SELECT count(*) FROM replaced_secrets"), 1);
}

#[tokio::test]
async fn a_token_that_is_not_due_is_not_renewed() {
    let (board, _, agent) = Net::renewal_board().await;
    board.expires_in(&agent, 31 * 60 * 1000);
    let error = error_of(
        board.renew(&agent.token).await,
        StatusCode::FORBIDDEN,
        codes::DERIVED_TOKEN,
    )
    .await;
    assert!(error.error.message.contains("not due yet"), "{error:?}");
    assert_eq!(board.count("SELECT count(*) FROM replaced_secrets"), 0);
    assert!(board.logged("token.renewed", &agent).is_empty());
    assert_eq!(board.token_status(&agent.token).await, StatusCode::OK);
}

#[tokio::test]
async fn a_renewable_token_lasts_at_least_ten_minutes() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let mut request = renewable_request();
    request["ttl_secs"] = json!(MIN_RENEWABLE_TTL_SECS - 1);
    let error = error_of(
        board.connect(&ada, request.clone()).await,
        StatusCode::BAD_REQUEST,
        codes::INVALID_REQUEST,
    )
    .await;
    assert!(error.error.message.contains("600"), "{error:?}");
    request["ttl_secs"] = json!(MIN_RENEWABLE_TTL_SECS);
    let response = board.connect(&ada, request).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    // A token that does not renew may still be short.
    let mut fixed = worker();
    fixed["ttl_secs"] = json!(60);
    let response = board.connect(&ada, fixed).await;
    assert_eq!(response.status(), StatusCode::CREATED);
}
