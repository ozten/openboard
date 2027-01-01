use super::agents::worker;
use super::{error_of, Browser, Net, MESSAGES};
use openboard_api::agents::{
    agent_card_path, board_agents_path, AgentCard, AgentOrigin, BoardAgent, BoardAgents,
    DeclaredManifest, MANIFEST_PATH,
};
use openboard_api::tasks::{Claim, ClaimReadyResponse, CreateTaskResponse};
use openboard_api::tokens::{agent_path, TokenMinted, AGENTS_PATH};
use openboard_api::{codes, ErrorBody};
use openboard_server::operator::{self, InviteOptions, OperatorError};
use openboard_server::DB_FILE_NAME;
use reqwest::{Method, Response, StatusCode};
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const BOB: &str = "bob@example.com";

fn manifest(version: &str) -> Value {
    json!({
        "name": "Reviewer",
        "version": version,
        "description": "Reviews changes.",
        "provider": { "organization": "Example" },
        "skills": [{ "id": "code/review", "name": "Review", "description": "Reads a diff." }],
    })
}

fn request(board: &str, profile: &str) -> Value {
    json!({ "board": board, "can": ["build/=read,post"], "profile": profile })
}

fn contact(address: &str) -> InviteOptions {
    InviteOptions {
        contact: Some(address.to_owned()),
        ..InviteOptions::default()
    }
}

impl Net {
    pub(super) async fn people_board() -> (Self, String, Browser) {
        let (board, lead) = Net::agent_board().await;
        let ada = board.sign_in(ADA).await;
        board.allow("build/", ADA, "read,post");
        (board, lead, ada)
    }

    pub(super) async fn mint_as(&self, browser: &Browser, request: Value) -> TokenMinted {
        let response = self.connect(browser, request).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json().await.unwrap()
    }

    pub(super) async fn declare(&self, token: &str, manifest: &Value) -> Response {
        self.http
            .put(self.at(MANIFEST_PATH))
            .bearer_auth(token)
            .json(manifest)
            .send()
            .await
            .unwrap()
    }

    pub(super) async fn declared(&self, token: &str, manifest: &Value) -> DeclaredManifest {
        let response = self.declare(token, manifest).await;
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    pub(super) async fn listed(&self, token: &str, board: &str) -> Vec<BoardAgent> {
        let response = self.get_with(token, &board_agents_path(board)).await;
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<BoardAgents>().await.unwrap().agents
    }

    async fn handles(&self, token: &str, board: &str) -> Vec<String> {
        let agents = self.listed(token, board).await;
        agents.into_iter().map(|agent| agent.handle).collect()
    }

    fn rows(&self) -> i64 {
        self.count("SELECT count(*) FROM agent_manifests")
    }
}

const TASKS: &str = "/v1/boards/general/tasks";
const CLAIMING: &str = "build/=read,post,task.create,task.claim";

impl Net {
    async fn task_call<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        path: &str,
        body: Value,
    ) -> T {
        let response = self
            .http
            .post(self.at(&format!("{TASKS}{path}")))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        response.json().await.unwrap()
    }

    async fn claims_three_ways(&self, token: &str) -> [Claim; 3] {
        let task = json!({ "channel": "build/api", "text": "work" });
        self.task_call::<CreateTaskResponse>(token, "", task.clone())
            .await;
        let ready: ClaimReadyResponse = self
            .task_call(token, "/claim", json!({ "channel": "build/" }))
            .await;
        let open: CreateTaskResponse = self.task_call(token, "", task.clone()).await;
        let by_id = self
            .task_call(token, &format!("/{}/claim", open.task.id), json!({}))
            .await;
        let mut claiming = task;
        claiming["claim"] = json!(true);
        let created: CreateTaskResponse = self.task_call(token, "", claiming).await;
        [ready.claim.unwrap(), by_id, created.claim.unwrap()]
    }

    async fn warnings_of(&self, token: &str) -> Vec<Option<(String, String)>> {
        let claims = self.claims_three_ways(token).await;
        claims
            .into_iter()
            .map(|claim| {
                assert!(claim.warnings.len() <= 1);
                claim.warnings.into_iter().next().map(|warning| {
                    assert_eq!(warning.code, codes::NO_MANIFEST);
                    (warning.message, warning.next.unwrap())
                })
            })
            .collect()
    }
}

fn assert_warned(warnings: &[Option<(String, String)>], message: &str, next: &str) {
    for warning in warnings {
        let (got_message, got_next) = warning.as_ref().expect("a warning");
        assert!(got_message.starts_with(message), "{got_message}");
        assert!(got_next.starts_with(next), "{got_next}");
    }
}

#[tokio::test]
async fn a_claim_warns_an_agent_without_a_manifest() {
    let (board, lead, ada) = Net::people_board().await;
    board.allow("build/", ADA, "read,post,task.create,task.claim");
    let mut request = worker();
    request["can"] = json!([CLAIMING]);
    let agent = board.mint_as(&ada, request).await;
    for token in [&agent.token, &lead] {
        assert_warned(
            &board.warnings_of(token).await,
            "this agent has no manifest",
            "publish one",
        );
    }

    let claim = &board.claims_three_ways(&agent.token).await[0];
    let renewed: Claim = board
        .task_call(
            &agent.token,
            &format!("/{}/renew", claim.task.id),
            json!({ "epoch": claim.epoch, "token": claim.token }),
        )
        .await;
    assert!(renewed.warnings.is_empty());

    let mut narrower = worker();
    narrower.as_object_mut().unwrap().remove("profile");
    narrower["can"] = json!([CLAIMING]);
    for parent in [&agent.token, &lead] {
        let response = board.mint_with(parent, narrower.clone()).await;
        let child: TokenMinted = response.json().await.unwrap();
        assert_warned(
            &board.warnings_of(&child.token).await,
            "the agent that started this worker",
            "ask that agent or its owner",
        );
        board.declared(parent, &manifest("1")).await;
        assert_eq!(board.warnings_of(&child.token).await, [None, None, None]);
        assert_eq!(board.warnings_of(parent).await, [None, None, None]);
    }
}

#[tokio::test]
async fn a_claim_by_a_persons_own_login_is_not_warned() {
    let (board, _, ada) = Net::people_board().await;
    board.allow("build/", ADA, "read,post,task.create,task.claim");
    board
        .post_as(&ada, json!({ "channel": "build/api", "text": "hello" }))
        .await;
    let response = board
        .browser(Method::POST, &MESSAGES.replace("messages", "tasks"), &ada)
        .json(&json!({ "channel": "build/api", "text": "mine", "claim": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: CreateTaskResponse = response.json().await.unwrap();
    assert!(created.claim.unwrap().warnings.is_empty());
}

#[tokio::test]
async fn an_agent_declares_and_only_a_change_adds_a_row() {
    let (board, _, ada) = Net::people_board().await;
    let agent = board.mint_as(&ada, request("general", "worker")).await;
    let mut body = manifest("1");
    body["unknown"] = json!("dropped");
    let first = board.declared(&agent.token, &body).await;
    assert_eq!(first.handle, "ada@example.com/worker");
    assert_eq!(
        serde_json::to_value(&first.manifest).unwrap()["version"],
        "1"
    );
    assert_eq!(board.rows(), 1);
    let again = board.declared(&agent.token, &manifest("1")).await;
    assert_eq!(again, first);
    assert_eq!(board.rows(), 1);
    board.declared(&agent.token, &manifest("2")).await;
    assert_eq!(board.rows(), 2);
    assert_eq!(
        board.count("SELECT count(*) FROM agent_manifests WHERE manifest LIKE '%dropped%'"),
        0
    );
    for version in 3..=55 {
        board
            .declared(&agent.token, &manifest(&version.to_string()))
            .await;
    }
    assert_eq!(board.rows(), 50);
    let listed = board.listed(&agent.token, "general").await;
    let current = listed.iter().find(|a| a.handle == first.handle).unwrap();
    assert_eq!(current.manifest.as_ref().unwrap().version, "55");

    let error = error_of(
        board.declare(&agent.token, &manifest(" 1")).await,
        StatusCode::BAD_REQUEST,
        codes::INVALID_REQUEST,
    )
    .await;
    assert!(error.error.message.starts_with("version: "), "{error:?}");
}

#[tokio::test]
async fn a_manifest_is_pasted_when_the_agent_is_connected() {
    let (board, lead, ada) = Net::people_board().await;
    let mut body = request("general", "worker");
    body["manifest"] = manifest("1");
    let agent = board.mint_as(&ada, body.clone()).await;
    body["manifest"] = manifest("2");
    board.mint_as(&ada, body.clone()).await;
    assert_eq!(board.rows(), 2);
    let mine: Value = board
        .cookie_only(Method::GET, AGENTS_PATH, &ada)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mine["agents"][0]["manifest"]["version"], "2");
    assert!(mine["agents"][0]["declared_at"].is_string());

    for parent in [&agent.token, &lead] {
        let error = error_of(
            board.mint_with(parent, body.clone()).await,
            StatusCode::BAD_REQUEST,
            codes::INVALID_REQUEST,
        )
        .await;
        assert!(error.error.message.contains("own login"), "{error:?}");
    }
    body["manifest"]["skills"][0]["id"] = json!("Bad");
    let error = error_of(
        board.connect(&ada, body).await,
        StatusCode::BAD_REQUEST,
        codes::INVALID_REQUEST,
    )
    .await;
    assert!(error.error.message.starts_with("skills[0].id: "));
    assert_eq!(board.rows(), 2);
}

#[tokio::test]
async fn only_an_agent_that_can_write_declares() {
    let (board, lead, ada) = Net::people_board().await;
    let agent = board.mint_as(&ada, request("general", "worker")).await;

    let mut narrower = request("general", "worker");
    narrower.as_object_mut().unwrap().remove("profile");
    let mut children = Vec::new();
    for parent in [&agent.token, &lead] {
        let response = board.mint_with(parent, narrower.clone()).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        children.push(response.json::<TokenMinted>().await.unwrap());
    }
    for child in &children {
        let error = error_of(
            board.declare(&child.token, &manifest("1")).await,
            StatusCode::FORBIDDEN,
            codes::DERIVED_TOKEN,
        )
        .await;
        assert!(error.error.next.unwrap().contains("started this one"));
    }

    let login = board
        .browser(Method::PUT, MANIFEST_PATH, &ada)
        .json(&manifest("1"))
        .send()
        .await
        .unwrap();
    let error = error_of(login, StatusCode::FORBIDDEN, codes::DERIVED_TOKEN).await;
    assert!(error.error.next.unwrap().contains("paste the manifest"));

    let mut reading = request("general", "reader");
    reading["can"] = json!(["build/=read"]);
    let reader = board.mint_as(&ada, reading).await;
    error_of(
        board.declare(&reader.token, &manifest("1")).await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;

    assert_eq!(board.revoke_agent(&ada, &agent).await.status(), 200);
    error_of(
        board.declare(&agent.token, &manifest("1")).await,
        StatusCode::UNAUTHORIZED,
        codes::UNAUTHENTICATED,
    )
    .await;
    assert_eq!(board.rows(), 0);
}

#[tokio::test]
async fn a_standalone_agent_declares_and_shows_its_contact() {
    let (board, lead) = Net::agent_board().await;
    let dir = board.data_dir();
    let invite = |options: &InviteOptions| operator::create_invite(&dir, "lead", options).unwrap();
    assert_eq!(
        invite(&contact("Ops@Example.com")).contact.as_deref(),
        Some("ops@example.com")
    );
    assert_eq!(
        invite(&InviteOptions::default()).contact.as_deref(),
        Some("ops@example.com")
    );
    assert_eq!(
        invite(&contact("new@example.com")).contact.as_deref(),
        Some("new@example.com")
    );
    assert!(matches!(
        operator::create_invite(&dir, "lead", &contact("nobody")),
        Err(OperatorError::InvalidContact(_))
    ));
    assert!(matches!(
        operator::invite(&dir, ADA, &contact("ops@example.com")),
        Err(OperatorError::InvalidContact(_))
    ));

    let declared = board.declared(&lead, &manifest("1")).await;
    assert_eq!(declared.handle, "lead");
    let agents = board.listed(&lead, "general").await;
    assert_eq!(agents.len(), 1);
    let agent = &agents[0];
    assert!(agent.id.starts_with("prn_"));
    assert_eq!(agent.name, "lead");
    assert_eq!(agent.kind, AgentOrigin::Standalone);
    assert_eq!(agent.owner, None);
    assert_eq!(agent.contact.as_deref(), Some("new@example.com"));
    assert!(agent.connected);
    assert_eq!(agent.declared_at.as_ref(), Some(&declared.declared_at));
    assert_eq!(agent.manifest.as_ref(), Some(&declared.manifest));

    board.sql("UPDATE credentials SET expires_ms = 0");
    let ada = board.sign_in(ADA).await;
    board.allow("*", ADA, "read");
    let listed: BoardAgents = board
        .cookie_only(Method::GET, &board_agents_path("general"), &ada)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!listed.agents[0].connected);
}

#[tokio::test]
async fn the_listing_shows_only_agents_of_the_board() {
    let (board, lead, ada) = Net::people_board().await;
    let mut body = request("general", "worker");
    body["machine"] = json!("secretmachine");
    let agent = board.mint_as(&ada, body).await;

    let bob = board.sign_in(BOB).await;
    let mut unreadable = Vec::new();
    for name in ["general", "nothing"] {
        let response = board
            .cookie_only(Method::GET, &board_agents_path(name), &bob)
            .send()
            .await
            .unwrap();
        let status = response.status();
        assert!(status.is_client_error());
        unreadable.push((status, response.json::<ErrorBody>().await.unwrap()));
    }
    assert_eq!(unreadable[0], unreadable[1]);

    let mut body = request("general", "stranger");
    body["manifest"] = manifest("1");
    board.mint_as(&bob, body).await;
    operator::grant(&board.data_dir(), "other", "*", ADA, "read,post", None).unwrap();
    board.mint_as(&ada, request("other", "elsewhere")).await;

    let worker = "ada@example.com/worker".to_owned();
    assert_eq!(
        board.handles(&lead, "general").await,
        [worker.clone(), "lead".to_owned()]
    );
    let response = board.get_with(&lead, &board_agents_path("general")).await;
    let text = response.text().await.unwrap();
    for secret in [
        "secretmachine",
        "crd_",
        "obt_",
        "build/",
        "expires",
        "credential",
        "scope",
        "machine",
    ] {
        assert!(!text.contains(secret), "{secret}: {text}");
    }

    board.allow("build/", BOB, "read");
    assert_eq!(
        board.handles(&lead, "general").await,
        [
            worker,
            "bob@example.com/stranger".to_owned(),
            "lead".to_owned()
        ]
    );

    board.sql("UPDATE credentials SET expires_ms = 0 WHERE agent_id IS NOT NULL");
    let agents = board.listed(&lead, "general").await;
    assert_eq!(agents[0].kind, AgentOrigin::Personal);
    assert_eq!(agents[0].owner.as_deref(), Some(ADA));
    assert!(!agents[0].connected);

    let id = agent.info.credential.agent_id.unwrap();
    let revoked = board
        .browser(Method::DELETE, &agent_path(&id), &ada)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        board.handles(&lead, "general").await,
        ["bob@example.com/stranger", "lead"]
    );
}

#[tokio::test]
async fn a_listed_agent_with_a_manifest_has_a_card() {
    let (board, lead, ada) = Net::people_board().await;
    let agent = board.mint_as(&ada, request("general", "worker")).await;
    let id = agent.info.credential.agent_id.clone().unwrap();
    let path = agent_card_path("general", &id);
    let without = error_of(
        board.get_with(&lead, &path).await,
        StatusCode::NOT_FOUND,
        codes::NOT_FOUND,
    )
    .await;
    let unlisted = error_of(
        board
            .get_with(&lead, &agent_card_path("general", "agt_nobody"))
            .await,
        StatusCode::NOT_FOUND,
        codes::NOT_FOUND,
    )
    .await;
    assert_eq!(without, unlisted);

    board.declared(&agent.token, &manifest("1")).await;
    let response = board.get_with(&lead, &path).await;
    assert_eq!(response.status(), StatusCode::OK);
    let card: Value = response.json().await.unwrap();
    assert_eq!(
        card,
        json!({
            "name": "Reviewer",
            "description": "Reviews changes.",
            "version": "1",
            "provider": { "organization": "Example" },
            "capabilities": {},
            "defaultInputModes": ["text/plain", "text/markdown"],
            "defaultOutputModes": ["text/plain", "text/markdown"],
            "skills": [{
                "id": "code/review",
                "name": "Review",
                "description": "Reads a diff.",
                "tags": [],
            }],
        })
    );
    serde_json::from_value::<AgentCard>(card).unwrap();
}

#[tokio::test]
async fn a_person_has_at_most_100_live_agents() {
    let (board, _, ada) = Net::people_board().await;
    board.mint_as(&ada, request("general", "worker")).await;
    board.sql(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 99)
         INSERT INTO agents (id, owner_id, name, created_ms)
         SELECT 'agt_filler' || i, a.owner_id, 'filler' || i, 0 FROM n, agents a
          WHERE a.name = 'worker'",
    );
    let error = error_of(
        board.connect(&ada, request("general", "extra")).await,
        StatusCode::BAD_REQUEST,
        codes::INVALID_REQUEST,
    )
    .await;
    assert_eq!(
        error.error.message,
        "you have 100 agents, the most one person may have"
    );
    assert_eq!(
        error.error.next.as_deref(),
        Some("revoke an agent you no longer use, in the web page's Agents window")
    );
    assert_eq!(board.count("SELECT count(*) FROM agents"), 100);
    board.mint_as(&ada, request("general", "worker")).await;

    board.sql("UPDATE agents SET revoked_ms = 1 WHERE name = 'filler1'");
    board.mint_as(&ada, request("general", "extra")).await;
}

#[tokio::test]
async fn a_token_from_before_schema_8_is_its_agents_own() {
    let (board, lead, ada) = Net::people_board().await;
    let agent = board.mint_as(&ada, request("general", "worker")).await;
    let mut narrower = request("general", "worker");
    narrower.as_object_mut().unwrap().remove("profile");
    let response = board.mint_with(&agent.token, narrower).await;
    let child: TokenMinted = response.json().await.unwrap();
    board.sql("UPDATE credentials SET owned = 0");

    error_of(
        board.declare(&child.token, &manifest("1")).await,
        StatusCode::FORBIDDEN,
        codes::DERIVED_TOKEN,
    )
    .await;
    board.declared(&agent.token, &manifest("1")).await;
    let worker = "ada@example.com/worker";
    let agents = board.listed(&lead, "general").await;
    assert_eq!(agents[0].handle, worker);
    assert!(agents[0].connected);

    let login = "id IN (SELECT parent_id FROM credentials WHERE agent_id IS NOT NULL)
                 AND agent_id IS NULL";
    board.sql(&format!(
        "UPDATE credentials SET expires_ms = 0 WHERE {login}"
    ));
    let agents = board.listed(&lead, "general").await;
    assert_eq!(agents[0].handle, worker);
    assert!(!agents[0].connected);

    board.sql(&format!(
        "UPDATE credentials SET revoked_ms = 1 WHERE {login}"
    ));
    assert_eq!(board.handles(&lead, "general").await, ["lead"]);
}

#[tokio::test]
async fn revoking_an_agent_deletes_its_manifests() {
    let (board, _, ada) = Net::people_board().await;
    let gone = board.mint_as(&ada, request("general", "worker")).await;
    let kept = board.mint_as(&ada, request("general", "helper")).await;
    for version in ["1", "2"] {
        board.declared(&gone.token, &manifest(version)).await;
    }
    board.declared(&kept.token, &manifest("1")).await;
    assert_eq!(board.rows(), 3);
    let id = gone.info.credential.agent_id.unwrap();
    let revoked = board
        .browser(Method::DELETE, &agent_path(&id), &ada)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    assert_eq!(board.rows(), 1);
}

#[tokio::test]
async fn a_local_board_lists_no_agents() {
    let board = Net::start_as(false, |_| {}).await;
    let response = board
        .http
        .get(board.at(&board_agents_path("general")))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response
        .json::<BoardAgents>()
        .await
        .unwrap()
        .agents
        .is_empty());
    let card = board
        .http
        .get(board.at(&agent_card_path("general", "agt_nobody")))
        .send()
        .await
        .unwrap();
    error_of(card, StatusCode::NOT_FOUND, codes::NOT_FOUND).await;
}

#[tokio::test]
async fn the_operator_revoking_a_principal_deletes_its_manifests() {
    let (board, lead, ada) = Net::people_board().await;
    for name in ["worker", "earlier"] {
        let agent = board.mint_as(&ada, request("general", name)).await;
        board.declared(&agent.token, &manifest("1")).await;
    }
    board.sql("UPDATE agents SET revoked_ms = 1 WHERE name = 'earlier'");
    let bob = board.sign_in(BOB).await;
    board.allow("build/", BOB, "read,post");
    let other = board.mint_as(&bob, request("general", "other")).await;
    board.declared(&other.token, &manifest("1")).await;
    board.declared(&lead, &manifest("1")).await;
    assert_eq!(board.rows(), 4);

    operator::revoke_principal(&board.data_dir(), ADA).unwrap();
    assert_eq!(board.rows(), 2);
    operator::revoke_principal(&board.data_dir(), "lead").unwrap();
    assert_eq!(board.rows(), 1);
    let kept = board.count(
        "SELECT count(*) FROM agent_skills
          WHERE agent_id IS NOT (SELECT id FROM agents WHERE name = 'other')",
    );
    assert_eq!(kept, 0);
    let listed = board.listed(&other.token, "general").await;
    assert_eq!(listed.len(), 1);
    assert!(listed[0].manifest.is_some());
}

#[tokio::test]
async fn upgrading_from_schema_10_keeps_agents() {
    let (board, _, ada) = Net::people_board().await;
    let agent = board.mint_as(&ada, request("general", "worker")).await;
    drop(ada);
    let dir = board.stop().await;
    let data_dir = super::data_dir_of(&dir);
    rusqlite::Connection::open(data_dir.join(DB_FILE_NAME))
        .unwrap()
        .execute_batch(
            "DROP TABLE agent_manifests;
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
             PRAGMA user_version = 10;",
        )
        .unwrap();
    operator::revoke_principal(&data_dir, "lead").unwrap();
    let before = operator::list_invites(&data_dir).unwrap();
    assert!(matches!(
        operator::create_invite(&data_dir, "newcomer", &contact("ops@example.com")),
        Err(OperatorError::ContactNeedsMigration)
    ));
    assert_eq!(operator::list_invites(&data_dir).unwrap(), before);
    assert!(!operator::list_principals(&data_dir)
        .unwrap()
        .iter()
        .any(|principal| principal.handle == "newcomer"));
    let invite = operator::create_invite(&data_dir, "lead", &InviteOptions::default()).unwrap();
    assert_eq!(invite.contact, None);

    let board = Net::start_in(dir).await;
    assert_eq!(board.count("PRAGMA user_version"), 16);
    let ada = board.sign_in(ADA).await;
    let again = board.mint_as(&ada, request("general", "worker")).await;
    assert_eq!(
        again.info.credential.agent_id,
        agent.info.credential.agent_id
    );
    board.declared(&again.token, &manifest("1")).await;
}
