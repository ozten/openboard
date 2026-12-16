use super::{error_of, Browser, Net, MESSAGES};
use openboard_api::auth::WhoAmI;
use openboard_api::tasks::ClaimReadyResponse;
use openboard_api::tokens::{token_path, TokenList, TokenMinted, MAX_TOKEN_TTL_SECS, TOKENS_PATH};
use openboard_api::{codes, ActorKind, Message, PostMessageResponse, Thread, PROFILE_HEADER};
use openboard_server::{operator, DB_FILE_NAME};
use reqwest::{Method, Response, StatusCode};
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const BOB: &str = "bob@example.com";
const CHANNEL: &str = "build/api";
const TASKS: &str = "/v1/boards/general/tasks";

impl Net {
    async fn agent_board() -> (Self, String) {
        let board = Self::start_with(|config| config.open = false).await;
        let lead = board.enrol("lead").await;
        board.allow("*", "lead", "all");
        board
            .post_with_token(&lead, json!({ "channel": CHANNEL, "text": "the channel" }))
            .await;
        (board, lead)
    }

    fn allow(&self, pattern: &str, person: &str, verbs: &str) {
        operator::grant(&self.data_dir(), "general", pattern, person, verbs, None).unwrap();
    }

    async fn connect(&self, browser: &Browser, request: Value) -> Response {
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

    async fn agent_ids(&self, browser: &Browser) -> Vec<String> {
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

    async fn revoke_agent(&self, browser: &Browser, token: &TokenMinted) -> Response {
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
    let agent: TokenMinted = board.connect(&ada, json!({
        "board": "general", "can": ["*=all"], "profile": "worker", "ttl_secs": MAX_TOKEN_TTL_SECS
    })).await.json().await.unwrap();
    assert_eq!(agent.info.credential.expires_at, ada.credential.expires_at);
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
