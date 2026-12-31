use super::{csrf_failed, error_of, Browser, Net};
use openboard_api::agents::{
    agent_skills_path, board_agents_path, board_skills_path, BoardAgents, BoardSkills, SkillLevel,
    SkillRecord, VouchRequest, VouchedSkills, MANIFEST_PATH, MAX_WANTED_SKILLS,
};
use openboard_api::tasks::{
    ClaimReadyResponse, CreateTaskResponse, CreateTasksResponse, TaskList, TaskView, Warning,
};
use openboard_api::tokens::{agent_path, AgentList, TokenMinted, AGENTS_PATH};
use openboard_api::{codes, Message};
use openboard_server::operator::{self, OperatorError};
use openboard_server::DB_FILE_NAME;
use reqwest::{Method, Response, StatusCode};
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const BOB: &str = "bob@example.com";
const TASKS: &str = "/v1/boards/general/tasks";
const VERBS: &str = "read,post,task.create,task.claim";

use SkillLevel::{Owner, SelfDeclared};

fn skilled(version: &str, skills: &[(&str, &str)]) -> Value {
    let skills: Vec<Value> = skills
        .iter()
        .map(|(id, description)| json!({ "id": id, "name": id, "description": description }))
        .collect();
    json!({
        "name": "Worker",
        "version": version,
        "description": "Does work.",
        "skills": skills,
    })
}

struct Agent {
    token: String,
    id: String,
    declared_at: String,
}

impl Net {
    async fn skills_board() -> (Self, String, Browser) {
        let (board, lead, ada) = Net::people_board().await;
        board.allow("build/", ADA, VERBS);
        (board, lead, ada)
    }

    async fn worker_of(&self, ada: &Browser, name: &str) -> TokenMinted {
        let request = json!({
            "board": "general",
            "can": [format!("build/={VERBS}")],
            "profile": name,
        });
        self.mint_as(ada, request).await
    }

    async fn skilled_agent(&self, ada: &Browser, name: &str, skills: &[&str]) -> Agent {
        let minted = self.worker_of(ada, name).await;
        let skills: Vec<(&str, &str)> = skills.iter().map(|id| (*id, "text")).collect();
        let declared = self.declared(&minted.token, &skilled("1", &skills)).await;
        Agent {
            id: minted.info.credential.agent_id.unwrap(),
            token: minted.token,
            declared_at: declared.declared_at,
        }
    }

    async fn vouch_raw(&self, who: &Browser, id: &str, body: Value) -> Response {
        self.browser(Method::POST, &agent_skills_path(id), who)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn vouch(
        &self,
        who: &Browser,
        agent: &Agent,
        approve: &[&str],
        withdraw: &[&str],
    ) -> Vec<SkillRecord> {
        let request = VouchRequest {
            declared_at: (!approve.is_empty()).then(|| agent.declared_at.clone()),
            approve: approve.iter().map(|s| (*s).to_owned()).collect(),
            withdraw: withdraw.iter().map(|s| (*s).to_owned()).collect(),
        };
        let response = self
            .vouch_raw(who, &agent.id, serde_json::to_value(request).unwrap())
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<VouchedSkills>().await.unwrap().vouched
    }

    async fn task_post(&self, token: &str, path: &str, body: Value) -> Response {
        self.http
            .post(self.at(&format!("{TASKS}{path}")))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn created(&self, token: &str, mut body: Value) -> CreateTaskResponse {
        if body.get("channel").is_none() {
            body["channel"] = json!("build/api");
        }
        if body.get("text").is_none() {
            body["text"] = json!("work");
        }
        let response = self.task_post(token, "", body).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json().await.unwrap()
    }

    async fn claim(&self, token: &str, task: &str) -> Response {
        self.task_post(token, &format!("/{task}/claim"), json!({}))
            .await
    }

    async fn ready(&self, token: &str, requires: Option<&str>) -> Option<Message> {
        let mut body = json!({ "channel": "build/" });
        if let Some(skill) = requires {
            body["requires"] = json!(skill);
        }
        let response = self.task_post(token, "/claim", body).await;
        assert_eq!(response.status(), StatusCode::OK);
        let found: ClaimReadyResponse = response.json().await.unwrap();
        found.claim.map(|claim| claim.task)
    }

    async fn not_eligible(&self, token: &str, task: &str, missing: &str) {
        let error = error_of(
            self.claim(token, task).await,
            StatusCode::CONFLICT,
            codes::NOT_ELIGIBLE,
        )
        .await;
        assert_eq!(
            error.error.message,
            format!("this agent lacks a skill the task requires: {missing}")
        );
        assert!(error.error.next.unwrap().contains("do not retry"));
    }

    async fn skills_seen(&self, token: &str) -> BoardSkills {
        let response = self.get_with(token, &board_skills_path("general")).await;
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }
}

fn approve_as_operator(board: &Net, name: &str, skill: &str) {
    let dir = board.data_dir();
    let read = operator::agent_skills(&dir, name).unwrap().declared_at;
    operator::vouch(&dir, name, read.as_deref(), &[skill.to_owned()], &[]).unwrap();
}

fn levels(records: &[SkillRecord]) -> Vec<(&str, SkillLevel, &str)> {
    records
        .iter()
        .map(|r| (r.id.as_str(), r.level, r.vouched_by.as_str()))
        .collect()
}

fn wanted_message(warnings: &[Warning]) -> Option<&str> {
    assert!(warnings.len() <= 1);
    warnings.first().map(|warning| {
        assert_eq!(warning.code, codes::SKILL_WANTED);
        warning.message.as_str()
    })
}

fn wanted(skills: &BoardSkills) -> Vec<(&str, SkillLevel, bool, u64)> {
    skills
        .wanted
        .iter()
        .map(|w| (w.id.as_str(), w.level, w.required, w.tasks))
        .collect()
}

#[tokio::test]
async fn a_claim_by_id_needs_the_owners_approval() {
    let (board, _, ada) = Net::skills_board().await;
    let rust = board.skilled_agent(&ada, "rust", &["coding/rust"]).await;
    let broad = board.skilled_agent(&ada, "broad", &["coding"]).await;

    let task = board
        .created(&rust.token, json!({ "requires": ["coding"] }))
        .await
        .task;
    assert_eq!(task.task.as_ref().unwrap().requires, ["coding:owner"]);
    board
        .not_eligible(&rust.token, &task.id, "coding:owner")
        .await;
    let view: TaskView = board
        .get_with(&rust.token, &format!("{TASKS}/{}", task.id))
        .await
        .json()
        .await
        .unwrap();
    let kept = view.task.task.unwrap();
    assert_eq!((kept.state.as_str(), kept.epoch), ("ready", 0));

    let vouched = board.vouch(&ada, &rust, &["coding/rust"], &[]).await;
    assert_eq!(levels(&vouched), [("coding/rust", Owner, ADA)]);
    assert_eq!(
        board.claim(&rust.token, &task.id).await.status(),
        StatusCode::OK
    );

    board.vouch(&ada, &broad, &["coding"], &[]).await;
    let narrow = board
        .created(&broad.token, json!({ "requires": ["coding/rust"] }))
        .await
        .task;
    board
        .not_eligible(&broad.token, &narrow.id, "coding/rust:owner")
        .await;

    let other = board.skilled_agent(&ada, "other", &["coding/go"]).await;
    let declared = board
        .created(&other.token, json!({ "requires": ["coding/go:self"] }))
        .await
        .task;
    assert_eq!(
        board.claim(&other.token, &declared.id).await.status(),
        StatusCode::OK
    );
    let checked = board
        .created(&rust.token, json!({ "requires": ["coding/rust:check"] }))
        .await
        .task;
    board
        .not_eligible(&rust.token, &checked.id, "coding/rust:check")
        .await;
}

#[tokio::test]
async fn a_ready_claim_skips_what_the_caller_may_not_take() {
    let (board, _, ada) = Net::skills_board().await;
    let agent = board.skilled_agent(&ada, "worker", &["coding/rust"]).await;
    let ios = board
        .created(&agent.token, json!({ "requires": ["ios-build"] }))
        .await
        .task;
    let plain = board.created(&agent.token, json!({})).await.task;
    let rust = board
        .created(&agent.token, json!({ "requires": ["coding/rust:self"] }))
        .await
        .task;

    for (filter, expected) in [
        ("coding", vec![&rust.id]),
        ("coding/rust", vec![&rust.id]),
        ("cod", vec![]),
        ("ios-build", vec![&ios.id]),
    ] {
        let list: TaskList = board
            .get_with(&agent.token, &format!("{TASKS}?requires={filter}"))
            .await
            .json()
            .await
            .unwrap();
        let found: Vec<&String> = list.tasks.iter().map(|t| &t.root.id).collect();
        assert_eq!(found, expected, "{filter}");
    }
    error_of(
        board
            .get_with(&agent.token, &format!("{TASKS}?requires=coding:owner"))
            .await,
        StatusCode::BAD_REQUEST,
        codes::INVALID_REQUEST,
    )
    .await;

    assert!(board.ready(&agent.token, Some("ios-build")).await.is_none());
    let filtered = board.ready(&agent.token, Some("coding")).await.unwrap();
    assert_eq!(filtered.id, rust.id);
    let next = board.ready(&agent.token, None).await.unwrap();
    assert_eq!(next.id, plain.id);
    assert!(board.ready(&agent.token, None).await.is_none());
}

#[tokio::test]
async fn a_preference_orders_a_ready_claim_and_refuses_nobody() {
    let (board, _, ada) = Net::skills_board().await;
    let agent = board.skilled_agent(&ada, "worker", &["coding/rust"]).await;
    let plain = board.created(&agent.token, json!({})).await.task;
    let unmet = board
        .created(&agent.token, json!({ "prefers": ["ios-build"] }))
        .await
        .task;
    let liked = board
        .created(&agent.token, json!({ "prefers": ["coding"] }))
        .await
        .task;
    let kept = board
        .created(&agent.token, json!({ "for": "worker" }))
        .await
        .task;
    assert_eq!(liked.task.unwrap().prefers, ["coding"]);
    for expected in [&kept.id, &liked.id, &plain.id, &unmet.id] {
        let claimed = board.ready(&agent.token, None).await.unwrap();
        assert_eq!(&claimed.id, expected);
    }
}

#[tokio::test]
async fn skills_named_wrongly_are_refused() {
    let (board, lead, _) = Net::skills_board().await;
    let nine: Vec<String> = (0..9).map(|n| format!("s{n}")).collect();
    for body in [
        json!({ "requires": ["Coding"] }),
        json!({ "requires": ["coding:admin"] }),
        json!({ "requires": ["coding", "coding:self"] }),
        json!({ "requires": nine }),
        json!({ "prefers": ["coding:owner"] }),
        json!({ "prefers": ["coding", "coding"] }),
    ] {
        let mut request = body.clone();
        request["channel"] = json!("build/api");
        request["text"] = json!("work");
        error_of(
            board.task_post(&lead, "", request).await,
            StatusCode::BAD_REQUEST,
            codes::INVALID_REQUEST,
        )
        .await;
    }
    assert_eq!(board.count("SELECT count(*) FROM tasks"), 0);
}

#[tokio::test]
async fn a_refused_create_with_claim_writes_nothing() {
    let (board, lead, ada) = Net::skills_board().await;
    let agent = board.skilled_agent(&ada, "worker", &["coding"]).await;
    let counts = || {
        [
            "SELECT count(*) FROM messages",
            "SELECT count(*) FROM tasks",
            "SELECT count(*) FROM task_skills",
            "SELECT count(*) FROM events",
        ]
        .map(|sql| board.count(sql))
    };
    let before = counts();
    let body = json!({
        "channel": "build/api",
        "text": "work",
        "requires": ["coding"],
        "claim": true,
    });
    for token in [&agent.token, &lead] {
        error_of(
            board.task_post(token, "", body.clone()).await,
            StatusCode::CONFLICT,
            codes::NOT_ELIGIBLE,
        )
        .await;
    }
    assert_eq!(counts(), before);

    let own = board
        .browser(Method::POST, TASKS, &ada)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(own.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn a_worker_token_holds_its_agents_skills() {
    let (board, lead, ada) = Net::skills_board().await;
    let agent = board.skilled_agent(&ada, "worker", &["coding"]).await;
    board.vouch(&ada, &agent, &["coding"], &[]).await;
    board
        .declared(&lead, &skilled("1", &[("review", "text")]))
        .await;
    approve_as_operator(&board, "lead", "review");

    let narrower = json!({ "board": "general", "can": [format!("build/={VERBS}")] });
    for (parent, skill) in [(&agent.token, "coding"), (&lead, "review")] {
        let child: TokenMinted = board
            .mint_with(parent, narrower.clone())
            .await
            .json()
            .await
            .unwrap();
        let task = board
            .created(&child.token, json!({ "requires": [skill] }))
            .await
            .task;
        assert_eq!(
            board.claim(&child.token, &task.id).await.status(),
            StatusCode::OK
        );
    }

    let task = board
        .created(&agent.token, json!({ "requires": ["coding:self"] }))
        .await
        .task;
    board.sql("UPDATE credentials SET agent_id = NULL WHERE agent_id IS NOT NULL");
    board
        .not_eligible(&agent.token, &task.id, "coding:self")
        .await;
}

#[tokio::test]
async fn a_record_lasts_while_the_skill_is_unchanged() {
    let (board, _, ada) = Net::skills_board().await;
    let mut agent = board.skilled_agent(&ada, "worker", &["b", "a"]).await;
    let worker = "ada@example.com/worker";
    board.vouch(&ada, &agent, &["a", "b"], &[]).await;

    let both = [("b", "changed"), ("a", "text")];
    let declared = board.declared(&agent.token, &skilled("2", &both)).await;
    assert!(declared.declared_at > agent.declared_at);
    agent.declared_at = declared.declared_at;
    let listed = board.listed(&agent.token, "general").await;
    let mine = listed.iter().find(|a| a.handle == worker).unwrap();
    assert_eq!(
        levels(&mine.vouched),
        [("b", SelfDeclared, worker), ("a", Owner, ADA)]
    );

    board
        .declared(&agent.token, &skilled("3", &[("b", "changed")]))
        .await;
    board.declared(&agent.token, &skilled("4", &both)).await;
    let mine: AgentList = board
        .cookie_only(Method::GET, AGENTS_PATH, &ada)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        levels(&mine.agents[0].vouched),
        [("b", SelfDeclared, worker), ("a", SelfDeclared, worker)]
    );

    let revoked = board
        .browser(Method::DELETE, &agent_path(&agent.id), &ada)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    assert_eq!(board.count("SELECT count(*) FROM agent_skills"), 0);
    let again = board.worker_of(&ada, "worker").await;
    assert_ne!(again.info.credential.agent_id.as_deref(), Some(&*agent.id));
    assert_eq!(board.count("SELECT count(*) FROM agent_skills"), 0);
}

#[tokio::test]
async fn only_the_owner_vouches_and_only_for_what_they_read() {
    let (board, lead, ada) = Net::skills_board().await;
    let agent = board
        .skilled_agent(&ada, "worker", &["coding", "docs"])
        .await;
    let bob = board.sign_in(BOB).await;
    let request = |approve: Value| json!({ "declared_at": agent.declared_at, "approve": approve });

    for token in [&agent.token, &lead] {
        let response = board
            .http
            .post(board.at(&agent_skills_path(&agent.id)))
            .bearer_auth(token)
            .json(&request(json!(["coding"])))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_client_error());
    }
    let without_csrf = board
        .cookie_only(Method::POST, &agent_skills_path(&agent.id), &ada)
        .json(&request(json!(["coding"])))
        .send()
        .await
        .unwrap();
    csrf_failed(without_csrf).await;

    let error = error_of(
        board
            .vouch_raw(&bob, &agent.id, request(json!(["coding"])))
            .await,
        StatusCode::NOT_FOUND,
        codes::NOT_FOUND,
    )
    .await;
    assert_eq!(error.error.message, "no such agent of yours");

    let stale = json!({ "declared_at": "2020-01-01T00:00:00.000Z", "approve": ["coding"] });
    error_of(
        board.vouch_raw(&ada, &agent.id, stale).await,
        StatusCode::CONFLICT,
        codes::REVISION_CONFLICT,
    )
    .await;

    let mut both = request(json!(["coding"]));
    both["withdraw"] = json!(["coding"]);
    let mut unknown = request(json!(["coding"]));
    unknown["level"] = json!("check");
    for body in [
        request(json!(["coding", "ios"])),
        request(json!(["Not A Skill"])),
        request(json!([])),
        request(json!(vec!["coding"; 33])),
        both,
        unknown,
    ] {
        let error = error_of(
            board.vouch_raw(&ada, &agent.id, body).await,
            StatusCode::BAD_REQUEST,
            codes::INVALID_REQUEST,
        )
        .await;
        assert!(!error.error.message.contains("Not A Skill"), "{error:?}");
    }
    let levels_now = "SELECT count(*) FROM agent_skills WHERE level = 'self'";
    assert_eq!(board.count(levels_now), 2);

    let approved = board.vouch(&ada, &agent, &["coding"], &[]).await;
    let again = board.vouch(&ada, &agent, &["coding"], &["docs"]).await;
    assert_eq!(again, approved);
    let withdrawn = board.vouch(&ada, &agent, &[], &["coding"]).await;
    let worker = "ada@example.com/worker";
    assert_eq!(
        levels(&withdrawn),
        [
            ("coding", SelfDeclared, worker),
            ("docs", SelfDeclared, worker)
        ]
    );
    let log: Vec<(String, String)> = operator::security_log(&board.data_dir(), None)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.kind.starts_with("skills."))
        .map(|entry| (entry.kind, entry.detail.unwrap()))
        .collect();
    let detail = format!("{}: coding", agent.id);
    assert_eq!(
        log,
        [
            ("skills.approved".to_owned(), detail.clone()),
            ("skills.withdrawn".to_owned(), detail)
        ]
    );
}

#[tokio::test]
async fn the_board_tells_which_skills_it_wants() {
    let (board, lead, ada) = Net::skills_board().await;
    let agent = board.skilled_agent(&ada, "worker", &["coding/rust"]).await;

    let created = board
        .created(
            &agent.token,
            json!({ "requires": ["coding"], "prefers": ["coding/rust", "docs"] }),
        )
        .await;
    assert_eq!(
        wanted_message(&created.warnings),
        Some("no agent on this board has: coding:owner")
    );
    let batch = board
        .task_post(
            &agent.token,
            "/batch",
            json!({ "channel": "build/api", "tasks": [
                { "text": "one", "requires": ["ios-build"] },
                { "text": "two", "requires": ["ios-build", "coding:self"] },
            ] }),
        )
        .await;
    assert_eq!(batch.status(), StatusCode::CREATED);
    let batch: CreateTasksResponse = batch.json().await.unwrap();
    assert_eq!(
        messages(&batch.warnings),
        [
            "no agent on this board has: ios-build:owner",
            "no single agent on this board has all of: coding:self, ios-build:owner",
        ]
    );
    board
        .created(
            &lead,
            json!({ "channel": "hr/pay", "requires": ["payroll"], "prefers": ["secrecy"] }),
        )
        .await;

    let seen = board.skills_seen(&agent.token).await;
    assert_eq!(
        wanted(&seen),
        [
            ("ios-build", Owner, true, 2),
            ("coding", Owner, true, 1),
            ("docs", SelfDeclared, false, 1),
        ]
    );
    assert_eq!(seen.skills.len(), 1);
    assert_eq!(seen.skills[0].id, "coding/rust");
    assert_eq!(seen.skills[0].agents[0].handle, "ada@example.com/worker");
    assert_eq!(seen.skills[0].agents[0].level, SelfDeclared);
    let all = board.skills_seen(&lead).await;
    assert!(wanted(&all).contains(&("payroll", Owner, true, 1)));

    board.vouch(&ada, &agent, &["coding/rust"], &[]).await;
    let seen = board.skills_seen(&lead).await;
    assert!(!wanted(&seen).iter().any(|w| w.0 == "coding"));
    let met = board
        .created(&agent.token, json!({ "requires": ["coding"] }))
        .await;
    assert!(met.warnings.is_empty());

    board.sql("UPDATE credentials SET expires_ms = 0 WHERE agent_id IS NOT NULL");
    let seen = board.skills_seen(&lead).await;
    assert!(wanted(&seen).contains(&("coding", Owner, true, 2)));
    assert_eq!(seen.skills.len(), 1);
}

fn messages(warnings: &[Warning]) -> Vec<&str> {
    warnings
        .iter()
        .map(|warning| {
            assert_eq!(warning.code, codes::SKILL_WANTED);
            warning.message.as_str()
        })
        .collect()
}

#[tokio::test]
async fn the_board_tells_when_no_single_agent_has_every_skill() {
    let (board, lead, ada) = Net::skills_board().await;
    let rust = board.skilled_agent(&ada, "rust", &["coding/rust"]).await;
    let ios = board.skilled_agent(&ada, "ios", &["ios-build"]).await;
    board.vouch(&ada, &rust, &["coding/rust"], &[]).await;
    board.vouch(&ada, &ios, &["ios-build"], &[]).await;
    let both = json!({ "requires": ["ios-build", "coding/rust"] });
    let split = "no single agent on this board has all of: coding/rust:owner, ios-build:owner";

    let created = board.created(&lead, both.clone()).await;
    assert_eq!(messages(&created.warnings), [split]);
    assert!(created.warnings[0]
        .next
        .as_ref()
        .unwrap()
        .contains("split the task"));
    for one in ["coding/rust", "ios-build"] {
        let created = board.created(&lead, json!({ "requires": [one] })).await;
        assert!(created.warnings.is_empty());
    }
    let unknown = board
        .created(
            &lead,
            json!({ "requires": ["ios-build", "coding/rust", "docs"] }),
        )
        .await;
    let all_three = "no single agent on this board has all of: \
                     coding/rust:owner, docs:owner, ios-build:owner";
    assert_eq!(
        messages(&unknown.warnings),
        ["no agent on this board has: docs:owner", all_three]
    );
    let neither = board
        .created(&lead, json!({ "requires": ["docs", "design"] }))
        .await;
    assert_eq!(
        messages(&neither.warnings),
        [
            "no agent on this board has: design:owner, docs:owner",
            "no single agent on this board has all of: design:owner, docs:owner",
        ]
    );
    let lone = board.created(&lead, json!({ "requires": ["docs"] })).await;
    assert_eq!(
        messages(&lone.warnings),
        ["no agent on this board has: docs:owner"]
    );

    let batch = board
        .task_post(
            &lead,
            "/batch",
            json!({ "channel": "build/api", "tasks": [
                { "text": "one", "requires": ["ios-build", "coding/rust"] },
                { "text": "two", "requires": ["coding/rust", "ios-build"] },
                { "text": "three", "requires": ["docs"] },
            ] }),
        )
        .await;
    assert_eq!(batch.status(), StatusCode::CREATED);
    let batch: CreateTasksResponse = batch.json().await.unwrap();
    assert_eq!(
        messages(&batch.warnings),
        ["no agent on this board has: docs:owner", split]
    );

    let docs = board.skilled_agent(&ada, "docs", &["docs"]).await;
    board.vouch(&ada, &docs, &["docs"], &[]).await;
    let advised = board
        .created(
            &lead,
            json!({ "requires": ["ios-build", "coding/rust", "docs"] }),
        )
        .await;
    assert_eq!(messages(&advised.warnings), [all_three]);

    board.vouch(&ada, &ios, &[], &["ios-build"]).await;
    let at_owner = board.created(&lead, both.clone()).await;
    assert_eq!(
        messages(&at_owner.warnings),
        ["no agent on this board has: ios-build:owner", split]
    );
    let at_self = board
        .created(
            &lead,
            json!({ "requires": ["coding/rust:self", "ios-build:self"] }),
        )
        .await;
    assert_eq!(
        messages(&at_self.warnings),
        ["no single agent on this board has all of: coding/rust:self, ios-build:self"]
    );

    let all = board
        .skilled_agent(&ada, "all", &["coding/rust", "ios-build"])
        .await;
    board
        .vouch(&ada, &all, &["coding/rust", "ios-build"], &[])
        .await;
    board.vouch(&ada, &ios, &["ios-build"], &[]).await;
    let met = board.created(&lead, both.clone()).await;
    assert!(met.warnings.is_empty());

    board.sql(&format!(
        "UPDATE credentials SET expires_ms = 0 WHERE agent_id = '{}'",
        all.id
    ));
    let gone = board.created(&lead, both).await;
    assert_eq!(messages(&gone.warnings), [split]);
}

#[tokio::test]
async fn a_local_board_checks_nobody() {
    let board = Net::start_as(false, |_| {}).await;
    let response = board
        .http
        .post(board.at(TASKS))
        .json(&json!({ "channel": "build", "text": "work", "requires": ["ios-build"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created: CreateTaskResponse = response.json().await.unwrap();
    assert!(created.warnings.is_empty());
    let claimed = board
        .http
        .post(board.at(&format!("{TASKS}/{}/claim", created.task.id)))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(claimed.status(), StatusCode::OK);
    let skills: BoardSkills = board
        .http
        .get(board.at(&board_skills_path("general")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(skills, BoardSkills::default());
}

#[tokio::test]
async fn upgrading_from_schema_11_starts_every_skill_at_self() {
    let (board, lead, ada) = Net::skills_board().await;
    let agent = board.skilled_agent(&ada, "worker", &["old"]).await;
    board
        .declared(&agent.token, &skilled("2", &[("coding", "text")]))
        .await;
    board
        .declared(&lead, &skilled("1", &[("review", "text")]))
        .await;
    drop(ada);
    let dir = board.stop().await;
    let data_dir = super::data_dir_of(&dir);
    rusqlite::Connection::open(data_dir.join(DB_FILE_NAME))
        .unwrap()
        .execute_batch(
            "DROP TABLE agent_skills;
             DROP TABLE task_skills;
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
             PRAGMA user_version = 11;",
        )
        .unwrap();
    assert!(matches!(
        operator::agent_skills(&data_dir, "lead"),
        Err(OperatorError::SkillsNeedMigration)
    ));
    assert!(matches!(
        operator::vouch(&data_dir, "lead", None, &["review".to_owned()], &[]),
        Err(OperatorError::SkillsNeedMigration)
    ));

    let board = Net::start_in(dir).await;
    let ada = board.sign_in(ADA).await;
    let listed: BoardAgents = board
        .cookie_only(Method::GET, &board_agents_path("general"), &ada)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let records: Vec<_> = listed
        .agents
        .iter()
        .flat_map(|a| levels(&a.vouched))
        .collect();
    assert_eq!(
        records,
        [
            ("coding", SelfDeclared, "ada@example.com/worker"),
            ("review", SelfDeclared, "lead"),
        ]
    );
}

#[tokio::test]
async fn the_operator_vouches_for_a_standalone_agent() {
    let (board, lead, _ada) = Net::skills_board().await;
    let dir = board.data_dir();
    let review = ["review".to_owned()];
    let declared = board
        .http
        .put(board.at(MANIFEST_PATH))
        .bearer_auth(&lead)
        .json(&skilled("1", &[("review", "text")]))
        .send()
        .await
        .unwrap();
    assert_eq!(declared.status(), StatusCode::OK);

    let found = operator::agent_skills(&dir, "LEAD").unwrap();
    assert_eq!(found.handle, "lead");
    assert_eq!(found.manifest.unwrap().version, "1");
    assert_eq!(levels(&found.vouched), [("review", SelfDeclared, "lead")]);
    let read = found.declared_at.unwrap();
    assert!(matches!(
        operator::vouch(&dir, "lead", None, &review, &[]),
        Err(OperatorError::InvalidSkills(_))
    ));
    assert!(matches!(
        operator::vouch(&dir, "lead", Some("2020-01-01T00:00:00.000Z"), &review, &[]),
        Err(OperatorError::SkillsChanged(_))
    ));
    let records = operator::vouch(&dir, "lead", Some(&read), &review, &[])
        .unwrap()
        .vouched;
    assert_eq!(levels(&records), [("review", Owner, "the operator")]);
    let records = operator::vouch(&dir, "lead", None, &[], &review)
        .unwrap()
        .vouched;
    assert_eq!(levels(&records), [("review", SelfDeclared, "lead")]);
    operator::vouch(&dir, "lead", None, &[], &["gone".to_owned()]).unwrap();
    assert!(operator::security_log(&dir, None)
        .unwrap()
        .iter()
        .any(|entry| entry.kind == "skills.approved"
            && entry
                .detail
                .as_deref()
                .unwrap()
                .ends_with("review, by operator")));

    assert!(matches!(
        operator::vouch(&dir, "lead", Some(&read), &["ios".to_owned()], &[]),
        Err(OperatorError::InvalidSkills(_))
    ));
    assert!(matches!(
        operator::vouch(&dir, ADA, Some(&read), &review, &[]),
        Err(OperatorError::PersonSkills(_))
    ));
    assert!(matches!(
        operator::agent_skills(&dir, "nobody"),
        Err(OperatorError::NoSuchPrincipal(_))
    ));
}

#[tokio::test]
async fn revoking_a_standalone_agent_ends_its_approvals() {
    let (board, lead, _) = Net::skills_board().await;
    let dir = board.data_dir();
    board
        .declared(&lead, &skilled("1", &[("review", "text")]))
        .await;
    approve_as_operator(&board, "lead", "review");
    operator::revoke_principal_keeping_grants(&dir, "lead").unwrap();

    let again = board.enrol("lead").await;
    assert!(operator::agent_skills(&dir, "lead")
        .unwrap()
        .vouched
        .is_empty());
    let declared = skilled("1", &[("review", "text")]);
    board.declared(&again, &declared).await;
    let records = operator::agent_skills(&dir, "lead").unwrap().vouched;
    assert_eq!(levels(&records), [("review", SelfDeclared, "lead")]);
    let task = board
        .created(&again, json!({ "requires": ["review"] }))
        .await
        .task;
    board.not_eligible(&again, &task.id, "review:owner").await;
}

#[tokio::test]
async fn an_agents_only_cli_login_approves_skills() {
    let (board, _, ada) = Net::skills_board().await;
    let agent = board.skilled_agent(&ada, "worker", &["coding"]).await;
    let cli = board.cli_login(&ada).await;
    operator::set_people_settings(&board.data_dir(), None, Some(true)).unwrap();
    let response = board
        .http
        .post(board.at(&agent_skills_path(&agent.id)))
        .bearer_auth(cli)
        .json(&json!({ "declared_at": agent.declared_at, "approve": ["coding"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn an_approval_needs_the_read_text_and_a_withdrawal_does_not() {
    let (board, _, ada) = Net::skills_board().await;
    let agent = board
        .skilled_agent(&ada, "worker", &["coding", "docs"])
        .await;
    board.vouch(&ada, &agent, &["coding", "docs"], &[]).await;
    let error = error_of(
        board
            .vouch_raw(&ada, &agent.id, json!({ "approve": ["coding"] }))
            .await,
        StatusCode::BAD_REQUEST,
        codes::INVALID_REQUEST,
    )
    .await;
    assert!(error.error.message.contains("declared_at"), "{error:?}");

    board
        .declared(&agent.token, &skilled("2", &[("coding", "text")]))
        .await;
    let response = board
        .vouch_raw(&ada, &agent.id, json!({ "withdraw": ["docs", "coding"] }))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let vouched = response.json::<VouchedSkills>().await.unwrap().vouched;
    assert_eq!(
        levels(&vouched),
        [("coding", SelfDeclared, "ada@example.com/worker")]
    );
}

#[tokio::test]
async fn any_change_to_a_skill_drops_its_approval() {
    let (board, _, ada) = Net::skills_board().await;
    let mut agent = board.skilled_agent(&ada, "worker", &["coding"]).await;
    let mut manifest = skilled("1", &[("coding", "text")]);
    for (field, value) in [
        ("name", json!("Other")),
        ("tags", json!(["new"])),
        ("examples", json!(["do it"])),
    ] {
        board.vouch(&ada, &agent, &["coding"], &[]).await;
        manifest["skills"][0][field] = value;
        agent.declared_at = board.declared(&agent.token, &manifest).await.declared_at;
        assert_eq!(
            board.count("SELECT count(*) FROM agent_skills WHERE level = 'self'"),
            1,
            "{field}"
        );
    }
}

#[tokio::test]
async fn revoking_the_last_credential_ends_approvals_by_any_path() {
    let (board, lead, _) = Net::skills_board().await;
    let dir = board.data_dir();
    board
        .declared(&lead, &skilled("1", &[("review", "text")]))
        .await;
    let approved = "SELECT count(*) FROM agent_skills WHERE level = 'owner'";
    let ids = || -> Vec<String> {
        operator::list_credentials(&dir)
            .unwrap()
            .into_iter()
            .filter(|c| c.principal == "lead" && c.revoked_at.is_none())
            .map(|c| c.id)
            .collect()
    };

    let second = board.enrol("lead").await;
    approve_as_operator(&board, "lead", "review");
    let both = ids();
    operator::revoke_credential(&dir, &both[0]).unwrap();
    assert_eq!(board.count(approved), 1);
    operator::revoke_credential(&dir, &both[1]).unwrap();
    assert_eq!(board.count(approved), 0);
    drop(second);

    let third = board.enrol("lead").await;
    assert_eq!(board.count(approved), 0);
    approve_as_operator(&board, "lead", "review");
    let response = board
        .http
        .post(board.at("/v1/logout"))
        .bearer_auth(&third)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    assert_eq!(board.count(approved), 0);
    let again = board.enrol("lead").await;
    let task = board
        .created(&again, json!({ "requires": ["review"] }))
        .await
        .task;
    board.not_eligible(&again, &task.id, "review:owner").await;
}

#[tokio::test]
async fn the_wanted_list_is_bounded() {
    let (board, lead, _) = Net::skills_board().await;
    for batch in 0..2 {
        let tasks: Vec<Value> = (0..13)
            .map(|at| {
                let skills: Vec<String> = (0..8).map(|n| format!("s{batch}-{at}-{n}")).collect();
                json!({ "text": "work", "requires": skills })
            })
            .collect();
        let response = board
            .task_post(
                &lead,
                "/batch",
                json!({ "channel": "build/api", "tasks": tasks }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let seen = board.skills_seen(&lead).await;
    assert_eq!(seen.wanted.len(), MAX_WANTED_SKILLS);
    assert!(seen.wanted_more);
}

#[tokio::test]
async fn satisfied_tasks_do_not_fill_the_wanted_window() {
    let (board, lead, _) = Net::skills_board().await;
    board
        .declared(&lead, &skilled("1", &[("review", "text")]))
        .await;
    approve_as_operator(&board, "lead", "review");
    board
        .created(&lead, json!({ "requires": ["payroll"] }))
        .await;
    let met = board
        .created(&lead, json!({ "requires": ["review"] }))
        .await
        .task
        .id;
    board.sql(&format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2100)
         INSERT INTO messages (id, board_id, channel, thread_id, actor_id, text, created_at, seq)
         SELECT 'copy' || i, board_id, channel, thread_id, actor_id, text, created_at, seq + i
           FROM n, messages WHERE id = '{met}';
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2100)
         INSERT INTO tasks (id, board_id, channel, state, creator_actor, creator_principal,
                            changed_actor, changed_at, brief_revision, created_seq)
         SELECT 'copy' || i, board_id, channel, state, creator_actor, creator_principal,
                changed_actor, changed_at, brief_revision, created_seq + i
           FROM n, tasks WHERE id = '{met}'"
    ));
    board.sql(
        "INSERT INTO task_skills (task_id, required, skill, level)
         SELECT id, 1, 'review', 'owner' FROM tasks WHERE id LIKE 'copy%'",
    );
    let seen = board.skills_seen(&lead).await;
    assert_eq!(wanted(&seen), [("payroll", Owner, true, 1)]);
    assert!(!seen.wanted_more);

    board.sql("UPDATE task_skills SET skill = 'other' WHERE task_id LIKE 'copy%'");
    let seen = board.skills_seen(&lead).await;
    assert_eq!(wanted(&seen), [("other", Owner, true, 2000)]);
    assert!(seen.wanted_more);
}

#[tokio::test]
async fn an_expired_credential_does_not_keep_approvals() {
    let (board, lead, _) = Net::skills_board().await;
    let dir = board.data_dir();
    board
        .declared(&lead, &skilled("1", &[("review", "text")]))
        .await;
    board.enrol("lead").await;
    approve_as_operator(&board, "lead", "review");
    let ids: Vec<String> = operator::list_credentials(&dir)
        .unwrap()
        .into_iter()
        .filter(|c| c.principal == "lead")
        .map(|c| c.id)
        .collect();
    board.sql(&format!(
        "UPDATE credentials SET expires_ms = 0 WHERE id = '{}'",
        ids[0]
    ));
    operator::revoke_credential(&dir, &ids[1]).unwrap();
    assert_eq!(
        board.count("SELECT count(*) FROM agent_skills WHERE level = 'owner'"),
        0
    );
    let read = operator::agent_skills(&dir, "lead").unwrap().declared_at;
    assert!(matches!(
        operator::vouch(&dir, "lead", read.as_deref(), &["review".to_owned()], &[]),
        Err(OperatorError::InvalidSkills(_))
    ));
}
