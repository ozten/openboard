use super::{error_of, Browser, Net, MESSAGES};
use openboard_api::auth::WhoAmI;
use openboard_api::tasks::ClaimReadyResponse;
use openboard_api::tokens::{
    agent_path, token_path, AgentList, TokenList, TokenMinted, AGENTS_PATH, TOKENS_PATH,
};
use openboard_api::{codes, ActorKind, Message, PostMessageResponse, Thread, PROFILE_HEADER};
use openboard_server::{operator, DB_FILE_NAME};
use reqwest::{Method, Response, StatusCode};
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const BOB: &str = "bob@example.com";
const CHANNEL: &str = "build/api";
const TASKS: &str = "/v1/boards/general/tasks";

impl Net {
    pub(super) async fn agent_board() -> (Self, String) {
        let board = Self::start_with(|config| config.open = false).await;
        let lead = board.enrol("lead").await;
        board.allow("*", "lead", "all");
        board
            .post_with_token(&lead, json!({ "channel": CHANNEL, "text": "the channel" }))
            .await;
        (board, lead)
    }

    pub(super) fn allow(&self, pattern: &str, person: &str, verbs: &str) {
        operator::grant(&self.data_dir(), "general", pattern, person, verbs, None).unwrap();
    }

    pub(super) async fn connect(&self, browser: &Browser, request: Value) -> Response {
        self.browser(Method::POST, TOKENS_PATH, browser)
            .json(&request)
            .send()
            .await
            .unwrap()
    }

    async fn connected(&self, browser: &Browser, can: &str) -> TokenMinted {
        let response = self
            .connect(
                browser,
                json!({ "board": "general", "can": [can], "profile": "worker" }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json().await.unwrap()
    }

    pub(super) async fn agent_ids(&self, browser: &Browser) -> Vec<String> {
        self.browser(Method::GET, TOKENS_PATH, browser)
            .send()
            .await
            .unwrap()
            .json::<TokenList>()
            .await
            .unwrap()
            .tokens
            .into_iter()
            .map(|token| token.credential.id)
            .collect()
    }

    pub(super) async fn revoke_agent(&self, browser: &Browser, token: &TokenMinted) -> Response {
        self.browser(
            Method::DELETE,
            &token_path(&token.info.credential.id),
            browser,
        )
        .send()
        .await
        .unwrap()
    }

    async fn whoami_with_token(&self, agent: &TokenMinted) -> Response {
        self.http
            .get(self.at("/v1/whoami"))
            .bearer_auth(&agent.token)
            .send()
            .await
            .unwrap()
    }

    async fn task_from_agent(&self, token: &str, body: Value) {
        let response = self
            .http
            .post(self.at(TASKS))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    async fn claim_ready(&self, token: &str, from: &[&str]) -> Option<Message> {
        let response = self
            .http
            .post(self.at(&format!("{TASKS}/claim")))
            .bearer_auth(token)
            .json(&json!({ "channel": "build/", "from": from }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let ready: ClaimReadyResponse = response.json().await.unwrap();
        ready.claim.map(|claim| claim.task)
    }
}

#[tokio::test]
async fn a_person_connects_and_revokes_a_named_agent() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let request = json!({ "board": "general", "can": ["build/=read"] });
    let without_csrf = board
        .cookie_only(Method::POST, TOKENS_PATH, &ada)
        .json(&request)
        .send()
        .await
        .unwrap();
    error_of(without_csrf, StatusCode::FORBIDDEN, codes::CSRF_FAILED).await;
    error_of(
        board.connect(&ada, request).await,
        StatusCode::BAD_REQUEST,
        codes::INVALID_REQUEST,
    )
    .await;

    let agent = board.connected(&ada, "build/=read,post").await;
    let credential = &agent.info.credential;
    assert_eq!(credential.parent.as_ref(), Some(&ada.credential.id));
    assert_eq!(board.agent_ids(&ada).await, vec![credential.id.clone()]);
    let posted = board
        .post_with_token(
            &agent.token,
            json!({ "channel": CHANNEL, "text": "from the agent" }),
        )
        .await;
    let by = posted.message.by;
    assert_eq!(by.kind, ActorKind::Agent);
    assert_eq!(by.handle, "ada@example.com/worker");
    let me: WhoAmI = board.whoami_with_token(&agent).await.json().await.unwrap();
    assert_eq!(me.actor, by);

    let own: PostMessageResponse = board
        .browser(Method::POST, MESSAGES, &ada)
        .header(PROFILE_HEADER, "worker")
        .json(&json!({ "channel": CHANNEL, "text": "from ada" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(own.message.by.kind, ActorKind::Person);
    assert_ne!(own.message.by.id, by.id);

    assert_eq!(
        board.revoke_agent(&ada, &agent).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        board.whoami_with_token(&agent).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(board.agent_ids(&ada).await.is_empty());
    let thread: Thread = board
        .cookie_only(
            Method::GET,
            &format!("/v1/boards/general/threads/{}", posted.message.id),
            &ada,
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(thread.root.by, by);
}

#[tokio::test]
async fn another_owner_cannot_list_or_revoke_the_agent() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    let bob = board.sign_in(BOB).await;
    for person in [ADA, BOB] {
        board.allow("build/", person, "read,post");
    }
    let adas = board.connected(&ada, "build/=read,post").await;
    let bobs = board.connected(&bob, "build/=read,post").await;
    assert_eq!(
        board.agent_ids(&bob).await,
        vec![bobs.info.credential.id.clone()]
    );
    error_of(
        board.revoke_agent(&bob, &adas).await,
        StatusCode::NOT_FOUND,
        codes::NOT_FOUND,
    )
    .await;
    let a: WhoAmI = board.whoami_with_token(&adas).await.json().await.unwrap();
    let b: WhoAmI = board.whoami_with_token(&bobs).await.json().await.unwrap();
    assert_ne!(a.actor.id, b.actor.id);
    assert_eq!(b.actor.handle, "bob@example.com/worker");
}

#[tokio::test]
async fn an_unnamed_legacy_token_cannot_act_as_a_named_agent() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    let legacy = board.connected(&ada, "build/=read,post").await;
    // Restore the shape of a token minted without a profile before named agents.
    rusqlite::Connection::open(board.data_dir().join(DB_FILE_NAME))
        .unwrap()
        .execute(
            "UPDATE credentials SET profile = NULL WHERE id = ?1",
            [&legacy.info.credential.id],
        )
        .unwrap();
    let who: WhoAmI = board
        .http
        .get(board.at("/v1/whoami"))
        .bearer_auth(&legacy.token)
        .header(PROFILE_HEADER, "worker")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(who.actor.kind, ActorKind::Person);
    let minted = board
        .http
        .post(board.at(TOKENS_PATH))
        .bearer_auth(&legacy.token)
        .json(&json!({ "board": "general", "can": ["build/=read"], "profile": "worker" }))
        .send()
        .await
        .unwrap();
    error_of(minted, StatusCode::FORBIDDEN, codes::DERIVED_TOKEN).await;
}

#[tokio::test]
async fn an_agent_never_has_more_than_its_owner() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let agent: TokenMinted = board
        .connect(
            &ada,
            json!({
                "board": "general", "can": ["*=all"], "profile": "worker"
            }),
        )
        .await
        .json()
        .await
        .unwrap();
    board
        .post_with_token(
            &agent.token,
            json!({ "channel": CHANNEL, "text": "allowed" }),
        )
        .await;
    let wider = board
        .http
        .post(board.at(MESSAGES))
        .bearer_auth(&agent.token)
        .json(&json!({ "channel": "ops", "text": "not allowed" }))
        .send()
        .await
        .unwrap();
    error_of(wider, StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
    operator::revoke_principal(&board.data_dir(), ADA).unwrap();
    assert_eq!(
        board.whoami_with_token(&agent).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_agent_claims_ready_tasks_as_its_owner() {
    let (board, lead) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    let bob = board.sign_in(BOB).await;
    for person in [ADA, BOB] {
        board.allow("build/", person, "read,post,task.create,task.claim");
    }
    let scope = "build/=read,post,task.create,task.claim";
    let adas = board.connected(&ada, scope).await;
    let bobs = board.connected(&bob, scope).await;
    board
        .task_from_agent(
            &lead,
            json!({ "channel": CHANNEL, "text": "for ada", "for": "@ada@example.com" }),
        )
        .await;
    assert!(board.claim_ready(&bobs.token, &[]).await.is_none());
    let task = board.claim_ready(&adas.token, &[]).await.unwrap();
    assert_eq!(task.text, "for ada");
    assert_eq!(
        task.task.unwrap().holder.unwrap().handle,
        "ada@example.com/worker"
    );

    board
        .task_from_agent(
            &adas.token,
            json!({ "channel": CHANNEL, "text": "from ada's agent" }),
        )
        .await;
    let task = board
        .claim_ready(&bobs.token, &["ada@example.com/worker"])
        .await
        .unwrap();
    assert_eq!(task.text, "from ada's agent");
}

impl Net {
    /// Runs SQL on the board's database, for a state that takes time to reach.
    pub(super) fn sql(&self, sql: &str) {
        rusqlite::Connection::open(self.data_dir().join(DB_FILE_NAME))
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    async fn sign_out(&self, browser: &Browser) {
        let response = self
            .browser(Method::POST, "/v1/logout", browser)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
    }

    /// A setup code from **Connect CLI**.
    async fn cli_code(&self, browser: &Browser) -> String {
        let text: String = self
            .browser(Method::POST, "/v1/web/cli-invite", browser)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        openboard_api::auth::Invite::decode(&text).unwrap().code
    }

    pub(super) async fn cli_login(&self, browser: &Browser) -> String {
        let response = self.join_raw(&self.cli_code(browser).await).await;
        assert_eq!(response.status(), StatusCode::OK);
        let joined: openboard_api::auth::JoinResponse = response.json().await.unwrap();
        joined.token
    }

    pub(super) async fn token_status(&self, token: &str) -> StatusCode {
        self.http
            .get(self.at("/v1/whoami"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
    }

    pub(super) async fn mint_with(&self, token: &str, request: Value) -> Response {
        self.http
            .post(self.at(TOKENS_PATH))
            .bearer_auth(token)
            .json(&request)
            .send()
            .await
            .unwrap()
    }
}

pub(super) fn worker() -> Value {
    json!({ "board": "general", "can": ["build/=read,post"], "profile": "worker" })
}

#[tokio::test]
async fn signing_out_ends_the_cli_login_and_keeps_the_agents() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let cli = board.cli_login(&ada).await;
    let unused = board.cli_code(&ada).await;
    let from_web = board.connected(&ada, "build/=read,post").await;
    let from_cli: TokenMinted = board.mint_with(&cli, worker()).await.json().await.unwrap();

    board.sign_out(&ada).await;
    assert_eq!(board.token_status(&cli).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        board.mint_with(&cli, worker()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_ne!(board.join_raw(&unused).await.status(), StatusCode::OK);
    for agent in [&from_web, &from_cli] {
        board
            .post_with_token(
                &agent.token,
                json!({ "channel": CHANNEL, "text": "still here" }),
            )
            .await;
    }

    // Signed in again, the person sees both agents and can end them.
    let ada = board.sign_in(ADA).await;
    assert_eq!(board.agent_ids(&ada).await.len(), 2);
    assert_eq!(
        board.revoke_agent(&ada, &from_cli).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        board.token_status(&from_cli.token).await,
        StatusCode::UNAUTHORIZED
    );
    operator::revoke_principal(&board.data_dir(), ADA).unwrap();
    assert_eq!(
        board.token_status(&from_web.token).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_agent_outlives_the_session_and_ends_at_its_own_expiry() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let agent = board.connected(&ada, "build/=read,post").await;
    let child: TokenMinted = board
        .mint_with(&agent.token, worker())
        .await
        .json()
        .await
        .unwrap();
    board.sql(&format!(
        "UPDATE credentials SET expires_ms = 1 WHERE id = '{}'",
        ada.credential.id
    ));
    assert_eq!(board.token_status(&agent.token).await, StatusCode::OK);
    assert_eq!(board.token_status(&child.token).await, StatusCode::OK);
    // What the agent minted follows the ordinary rule: it ends with the agent.
    board.sql(&format!(
        "UPDATE credentials SET expires_ms = 1 WHERE id = '{}'",
        agent.info.credential.id
    ));
    assert_eq!(
        board.token_status(&agent.token).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        board.token_status(&child.token).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_token_minted_before_the_upgrade_still_ends_with_its_session() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let earlier = board.connected(&ada, "build/=read,post").await;
    // What the migration leaves on every row that was there.
    board.sql("UPDATE credentials SET owned = 0");
    assert_eq!(board.token_status(&earlier.token).await, StatusCode::OK);
    board.sign_out(&ada).await;
    assert_eq!(
        board.token_status(&earlier.token).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_operator_limits_how_long_a_persons_agent_lasts() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    let mut request = worker();
    request["ttl_secs"] = json!(30 * 86_400);
    assert_eq!(
        board.connect(&ada, request.clone()).await.status(),
        StatusCode::CREATED
    );
    operator::set_people_settings(&board.data_dir(), Some(3600), None).unwrap();
    error_of(
        board.connect(&ada, request).await,
        StatusCode::BAD_REQUEST,
        codes::INVALID_REQUEST,
    )
    .await;
    // Without a lifetime it gets the most it may have, not an error.
    assert_eq!(
        board.connect(&ada, worker()).await.status(),
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn an_operator_can_limit_cli_logins_to_managing_agents() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("*", ADA, "all");
    let cli = board.cli_login(&ada).await;
    let post = |token: String, channel: &'static str| {
        board
            .http
            .post(board.at(MESSAGES))
            .bearer_auth(token)
            .json(&json!({ "channel": channel, "text": "hello" }))
            .send()
    };
    assert!(post(cli.clone(), CHANNEL)
        .await
        .unwrap()
        .status()
        .is_success());

    operator::set_people_settings(&board.data_dir(), None, Some(true)).unwrap();
    for channel in [CHANNEL, "new/channel"] {
        error_of(
            post(cli.clone(), channel).await.unwrap(),
            StatusCode::FORBIDDEN,
            codes::FORBIDDEN,
        )
        .await;
    }
    let grant = board
        .http
        .post(board.at("/v1/boards/general/grants"))
        .bearer_auth(&cli)
        .json(&json!({ "pattern": "*", "grantee": "lead", "verbs": ["read"] }))
        .send()
        .await
        .unwrap();
    assert!(grant.status().is_client_error(), "{}", grant.status());
    assert_eq!(
        board
            .http
            .get(board.at("/v1/boards/general/channels"))
            .bearer_auth(&cli)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    // The agent it mints, and the person in the browser, are not limited.
    let agent: TokenMinted = board.mint_with(&cli, worker()).await.json().await.unwrap();
    assert!(post(agent.token, CHANNEL)
        .await
        .unwrap()
        .status()
        .is_success());
    board
        .post_as(&ada, json!({ "channel": CHANNEL, "text": "from ada" }))
        .await;
}

#[tokio::test]
async fn an_agents_only_cli_login_cannot_change_profile_limits() {
    const LIMIT: &str = "/v1/boards/general/profiles/worker";
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("*", ADA, "all");
    let cli = board.cli_login(&ada).await;
    let request = |method: Method| {
        board
            .http
            .request(method, board.at(LIMIT))
            .bearer_auth(&cli)
    };
    let set = |can: &str| request(Method::PUT).json(&json!({ "can": [can] }));
    let limits = || async {
        let response = board
            .http
            .get(board.at("/v1/boards/general/profiles"))
            .bearer_auth(&cli)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Value>().await.unwrap()
    };
    assert_eq!(set("*=read").send().await.unwrap().status(), StatusCode::OK);
    let before = limits().await;

    operator::set_people_settings(&board.data_dir(), None, Some(true)).unwrap();
    for refused in [set("*=read,post"), request(Method::DELETE)] {
        let error = error_of(
            refused.send().await.unwrap(),
            StatusCode::FORBIDDEN,
            codes::FORBIDDEN,
        )
        .await;
        let next = error.error.next.unwrap_or_default();
        assert!(next.contains("--cli-login full"), "{next}");
    }
    assert_eq!(limits().await, before);
    let from_browser = board
        .browser(Method::PUT, LIMIT, &ada)
        .json(&json!({ "can": ["*=read,react"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(from_browser.status(), StatusCode::OK);

    operator::set_people_settings(&board.data_dir(), None, Some(false)).unwrap();
    assert_eq!(set("*=read").send().await.unwrap().status(), StatusCode::OK);
    let cleared = request(Method::DELETE).send().await.unwrap();
    assert_eq!(cleared.status(), StatusCode::NO_CONTENT);
}

impl Net {
    pub(super) async fn agents(&self, browser: &Browser) -> AgentList {
        let response = self
            .browser(Method::GET, AGENTS_PATH, browser)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    async fn connected_on(&self, browser: &Browser, machine: &str) -> TokenMinted {
        let mut request = worker();
        request["machine"] = json!(machine);
        let response = self.connect(browser, request).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json().await.unwrap()
    }

    pub(super) async fn revoke_whole(&self, browser: &Browser, id: &str) -> Response {
        self.browser(Method::DELETE, &agent_path(id), browser)
            .send()
            .await
            .unwrap()
    }
}

fn machines(list: &AgentList, at: usize) -> Vec<Option<&str>> {
    list.agents[at]
        .tokens
        .iter()
        .map(|token| token.credential.machine.as_deref())
        .collect()
}

#[tokio::test]
async fn one_agent_has_a_token_for_each_machine() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    let bob = board.sign_in(BOB).await;
    board.allow("build/", ADA, "read,post");
    board.allow("build/", BOB, "read,post");
    let empty = board.agents(&ada).await;
    assert!(empty.agents.is_empty());
    assert_eq!(empty.max_ttl_secs, 30 * 86_400);
    assert!(empty.url.starts_with("https://"), "{}", empty.url);
    assert!(empty.fingerprint.is_some());

    let laptop = board.connected_on(&ada, "laptop").await;
    let server = board.connected_on(&ada, "build server").await;
    let child: TokenMinted = board
        .mint_with(&laptop.token, worker())
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(child.info.credential.machine.as_deref(), Some("laptop"));
    board.connected_on(&bob, "laptop").await;

    let list = board.agents(&ada).await;
    assert_eq!(list.agents.len(), 1);
    let agent = &list.agents[0];
    assert_eq!(agent.name, "worker");
    assert_eq!(agent.handle, "ada@example.com/worker");
    assert_eq!(
        machines(&list, 0),
        [Some("laptop"), Some("build server"), Some("laptop")]
    );
    for token in [&laptop, &server, &child] {
        assert_eq!(token.info.credential.agent_id.as_ref(), Some(&agent.id));
        let me: WhoAmI = board.whoami_with_token(token).await.json().await.unwrap();
        assert_eq!(me.actor.handle, "ada@example.com/worker");
    }

    assert_eq!(
        board.revoke_agent(&ada, &laptop).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        board.token_status(&child.token).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(board.token_status(&server.token).await, StatusCode::OK);
    assert_eq!(
        machines(&board.agents(&ada).await, 0),
        [Some("build server")]
    );
}

#[tokio::test]
async fn revoking_an_agent_ends_every_machine_and_frees_its_name() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    let bob = board.sign_in(BOB).await;
    board.allow("build/", ADA, "read,post");
    let laptop = board.connected_on(&ada, "laptop").await;
    let server = board.connected_on(&ada, "server").await;
    let other: TokenMinted = {
        let mut request = worker();
        request["profile"] = json!("helper");
        board.connect(&ada, request).await.json().await.unwrap()
    };
    let id = laptop.info.credential.agent_id.clone().unwrap();

    error_of(
        board.revoke_whole(&bob, &id).await,
        StatusCode::NOT_FOUND,
        codes::NOT_FOUND,
    )
    .await;
    for (method, path) in [
        (Method::GET, AGENTS_PATH.to_owned()),
        (Method::DELETE, agent_path(&id)),
    ] {
        let response = board
            .http
            .request(method, board.at(&path))
            .bearer_auth(&laptop.token)
            .send()
            .await
            .unwrap();
        error_of(response, StatusCode::FORBIDDEN, codes::DERIVED_TOKEN).await;
    }
    let without_csrf = board
        .cookie_only(Method::DELETE, &agent_path(&id), &ada)
        .send()
        .await
        .unwrap();
    error_of(without_csrf, StatusCode::FORBIDDEN, codes::CSRF_FAILED).await;
    assert_eq!(board.token_status(&laptop.token).await, StatusCode::OK);

    assert_eq!(
        board.revoke_whole(&ada, &id).await.status(),
        StatusCode::NO_CONTENT
    );
    for token in [&laptop, &server] {
        assert_eq!(
            board.token_status(&token.token).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(board.token_status(&other.token).await, StatusCode::OK);
    error_of(
        board.revoke_whole(&ada, &id).await,
        StatusCode::NOT_FOUND,
        codes::NOT_FOUND,
    )
    .await;
    let list = board.agents(&ada).await;
    assert_eq!(list.agents.len(), 1);
    assert_eq!(list.agents[0].name, "helper");

    let again = board.connected_on(&ada, "laptop").await;
    assert_ne!(again.info.credential.agent_id.as_ref(), Some(&id));

    operator::revoke_principal(&board.data_dir(), ADA).unwrap();
    board.person(ADA);
    let ada = board.sign_in(ADA).await;
    assert!(board.agents(&ada).await.agents.is_empty());
}

#[tokio::test]
async fn an_agent_with_no_live_token_is_still_listed() {
    let (board, lead) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let token = board.connected_on(&ada, "laptop").await;
    board.revoke_agent(&ada, &token).await;
    let list = board.agents(&ada).await;
    assert_eq!(list.agents.len(), 1);
    assert!(list.agents[0].tokens.is_empty());

    for bad in ["", " laptop", "two\nlines", &"x".repeat(65)] {
        let mut request = worker();
        request["machine"] = json!(bad);
        error_of(
            board.connect(&ada, request).await,
            StatusCode::BAD_REQUEST,
            codes::INVALID_REQUEST,
        )
        .await;
    }
    let response = board
        .http
        .get(board.at(AGENTS_PATH))
        .bearer_auth(&lead)
        .send()
        .await
        .unwrap();
    error_of(response, StatusCode::BAD_REQUEST, codes::INVALID_REQUEST).await;
}

#[tokio::test]
async fn upgrading_records_the_agents_that_have_tokens() {
    let (board, lead) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let kept = board.connected(&ada, "build/=read,post").await;
    let gone = board.connected(&ada, "build/=read").await;
    board.revoke_agent(&ada, &gone).await;
    let mut request = worker();
    request["profile"] = json!("retired");
    let retired: TokenMinted = board.connect(&ada, request).await.json().await.unwrap();
    board.revoke_agent(&ada, &retired).await;
    let leads: TokenMinted = board.mint_with(&lead, worker()).await.json().await.unwrap();
    assert_eq!(leads.info.credential.agent_id, None);

    let dir = board.stop().await;
    rusqlite::Connection::open(super::data_dir_of(&dir).join(DB_FILE_NAME))
        .unwrap()
        .execute_batch(
            "DROP INDEX credentials_by_agent;
             ALTER TABLE credentials DROP COLUMN agent_id;
             ALTER TABLE credentials DROP COLUMN machine;
             DROP TABLE agents;
             DROP TABLE replaced_secrets;
             ALTER TABLE credentials DROP COLUMN renewable_until_ms;
             ALTER TABLE credentials DROP COLUMN renew_ttl_ms;
             ALTER TABLE credentials DROP COLUMN previous_hash;
             DROP TABLE agent_manifests;
             DROP TABLE agent_skills;
             DROP TABLE task_skills;
             ALTER TABLE principals DROP COLUMN contact;
             DROP TABLE person_invites; DROP TABLE signin_linked_addresses; DROP TABLE signin_providers;
             DROP TABLE signin_prelinks;
             ALTER TABLE credentials DROP COLUMN signin_issuer;
             ALTER TABLE invites DROP COLUMN signin_issuer;
             DROP INDEX grants_by_creation; DROP INDEX grants_by_removal; DROP INDEX grants_by_replaced; DROP INDEX grants_by_pattern;
             ALTER TABLE grants DROP COLUMN replaces;
             DROP INDEX tasks_by_not_before;
             ALTER TABLE tasks DROP COLUMN not_before_ms;
             ALTER TABLE tasks DROP COLUMN max_attempts;
             ALTER TABLE tasks DROP COLUMN attempts;
             PRAGMA user_version = 8;",
        )
        .unwrap();
    assert!(!operator::list_credentials(&super::data_dir_of(&dir))
        .unwrap()
        .is_empty());
    let board = Net::start_in(dir).await;
    let ada = board.sign_in(ADA).await;
    let list = board.agents(&ada).await;
    assert_eq!(list.agents.len(), 1, "{list:?}");
    assert_eq!(list.agents[0].name, "worker");
    assert_eq!(list.agents[0].tokens.len(), 1);
    assert_eq!(
        list.agents[0].tokens[0].credential.id,
        kept.info.credential.id
    );
    let more = board.connected_on(&ada, "laptop").await;
    assert_eq!(
        more.info.credential.agent_id.as_ref(),
        Some(&list.agents[0].id)
    );
}

#[tokio::test]
async fn a_live_token_with_no_agent_is_listed_apart() {
    let (board, _) = Net::agent_board().await;
    let ada = board.sign_in(ADA).await;
    board.allow("build/", ADA, "read,post");
    let legacy = board.connected(&ada, "build/=read,post").await;
    let id = &legacy.info.credential.id;
    board.sql(&format!(
        "UPDATE credentials SET profile = NULL, agent_id = NULL WHERE id = '{id}'"
    ));
    let list = board.agents(&ada).await;
    assert!(list.agents[0].tokens.is_empty());
    assert_eq!(list.unnamed_tokens.len(), 1);
    assert_eq!(&list.unnamed_tokens[0].credential.id, id);
    board.revoke_agent(&ada, &legacy).await;
    assert!(board.agents(&ada).await.unnamed_tokens.is_empty());
}
