//! Grants on a network board (milestone M4): default deny, subtree access,
//! delegation, private channels, admin visibility and `explain`, end to
//! end over HTTPS. `docs/permissions.md` is the specification; the
//! evaluator's own tests are in `src/grants.rs`.

mod common;

use std::time::Duration;

use common::{error_of, Board};
use openboard_api::grants::{
    ChannelCreated, Explained, Grant, GrantChanged, GrantEffect, GrantList, GrantPreview,
    HistoryList,
};
use openboard_api::{codes, Thread};
use openboard_server::operator::{self, log_kinds, InviteOptions};
use reqwest::StatusCode;
use serde_json::{json, Value};

#[tokio::test]
async fn a_closed_board_admits_nobody_until_the_operator_grants() {
    let board = Board::closed().await;
    let agent = board.enrol("agent-a").await;
    error_of(
        board.post(&agent, "notes", "hello").await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    let read = board
        .get(&agent, "/v1/boards/general/threads?channel=notes")
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::FORBIDDEN);
    // A board the agent cannot create, either.
    let other = board
        .post_json(
            &agent,
            "/v1/boards/other/messages",
            json!({ "channel": "notes", "text": "hi" }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), StatusCode::FORBIDDEN);

    board.grant("*", "agent-a", "read,post,create");
    board.posted(&agent, "notes", "hello").await;
    let other = board
        .post_json(
            &agent,
            "/v1/boards/other/messages",
            json!({ "channel": "notes", "text": "hi" }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        other.status(),
        StatusCode::FORBIDDEN,
        "still closed to new boards"
    );
}

#[tokio::test]
async fn a_worker_narrowed_to_a_subtree_sees_and_writes_nothing_else() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let worker = board.enrol("worker").await;
    board.grant("*", "admin", "all");
    board.grant("build/", "worker", "read,post,react,label,task.claim");
    board.posted(&admin, "build/api", "build work").await;
    board.posted(&admin, "docs", "docs work").await;
    board.posted(&admin, "buildings", "not under build/").await;

    assert_eq!(board.channels_seen(&worker).await, ["build/api"]);
    assert_eq!(
        board.channels_seen(&admin).await,
        ["build/api", "buildings", "docs"]
    );
    board.posted(&worker, "build/api", "on it").await;
    error_of(
        board.post(&worker, "docs", "sneaky").await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    // It can claim work but not create it.
    let created = board
        .post_json(
            &worker,
            "/v1/boards/general/tasks",
            json!({ "channel": "build/api", "text": "a task" }),
        )
        .send()
        .await
        .unwrap();
    error_of(created, StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
}

#[tokio::test]
async fn authority_is_checked_before_the_grantee_is_looked_up() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let reader = board.enrol("reader").await;
    board.enrol("worker").await;
    board.grant("*", "admin", "all");
    board.grant("*", "reader", "read");

    let mut answers = Vec::new();
    for who in ["worker", "nobody-by-this-name"] {
        let response = board.add_grant(&reader, "build/", who, "read").await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        answers.push(response.text().await.unwrap());
    }
    assert_eq!(answers[0], answers[1]);
    error_of(
        board
            .add_grant(&admin, "build/", "nobody-by-this-name", "read")
            .await,
        StatusCode::NOT_FOUND,
        codes::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn granting_needs_authority_that_holds_every_verb_given() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let lead = board.enrol("lead").await;
    let worker = board.enrol("worker").await;
    board.grant("*", "admin", "all");

    // Nobody but the admin may grant.
    error_of(
        board.add_grant(&lead, "build/", "worker", "read").await,
        StatusCode::FORBIDDEN,
        codes::NO_AUTHORITY,
    )
    .await;
    // The admin delegates build/ to the lead.
    let added = board
        .add_grant(&admin, "build/", "lead", "read,post,task,grant.manage")
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    let added: GrantChanged = added.json().await.unwrap();
    assert_eq!(added.grant.grantee, "lead");
    assert!(added.notices.is_empty());

    // Within build/ and its own verbs: yes.
    let ok = board
        .add_grant(&lead, "build/api", "worker", "read,post,task.claim")
        .await;
    assert_eq!(ok.status(), StatusCode::CREATED);
    // A verb it does not hold, or outside build/: no.
    error_of(
        board
            .add_grant(&lead, "build/", "worker", "read,delete")
            .await,
        StatusCode::FORBIDDEN,
        codes::NO_AUTHORITY,
    )
    .await;
    error_of(
        board.add_grant(&lead, "docs/", "worker", "read").await,
        StatusCode::FORBIDDEN,
        codes::NO_AUTHORITY,
    )
    .await;
    // A grant to everyone can only close.
    error_of(
        board.add_grant(&admin, "*", "everyone", "read").await,
        StatusCode::BAD_REQUEST,
        codes::INVALID_GRANT,
    )
    .await;
    error_of(
        board
            .add_grant(&admin, "*", "nobody-by-this-name", "read")
            .await,
        StatusCode::NOT_FOUND,
        codes::NOT_FOUND,
    )
    .await;

    // Each sees the grants it manages.
    let lists = |token: String| {
        let request = board.get(&token, "/v1/boards/general/grants");
        async move {
            let list: GrantList = request.send().await.unwrap().json().await.unwrap();
            list.grants
                .into_iter()
                .map(|grant| format!("{} {} {}", grant.pattern, grant.grantee, grant.verbs))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        lists(lead.clone()).await,
        [
            "build/ lead read,post,task.create,task.claim,grant.manage",
            "build/api worker read,post,task.claim"
        ]
    );
    assert_eq!(lists(admin.clone()).await.len(), 3);
    assert!(lists(worker.clone()).await.is_empty());

    // The lead removes its own grant to the worker; the worker cannot.
    let worker_grant = added_id(&board, &lead, "build/api").await;
    let removed = board
        .http
        .delete(board.at(&format!("/v1/boards/general/grants/{worker_grant}")))
        .bearer_auth(&worker)
        .send()
        .await
        .unwrap();
    error_of(removed, StatusCode::FORBIDDEN, codes::NO_AUTHORITY).await;
    let removed = board
        .http
        .delete(board.at(&format!("/v1/boards/general/grants/{worker_grant}")))
        .bearer_auth(&lead)
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::OK);
}

async fn added_id(board: &Board, token: &str, pattern: &str) -> String {
    let list: GrantList = board
        .get(token, "/v1/boards/general/grants")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    list.grants
        .into_iter()
        .find(|grant| grant.pattern == pattern)
        .unwrap()
        .id
}

async fn put_grant(board: &Board, token: &str, id: &str, body: Value) -> reqwest::Response {
    board
        .http
        .put(board.at(&format!("/v1/boards/general/grants/{id}")))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn preview(board: &Board, token: &str, body: Value) -> reqwest::Response {
    board
        .post_json(token, "/v1/boards/general/grants/preview", body)
        .send()
        .await
        .unwrap()
}

async fn previewed(board: &Board, token: &str, body: Value) -> GrantPreview {
    let response = preview(board, token, body).await;
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

async fn all_grants(board: &Board, token: &str) -> Vec<Grant> {
    let response = board.get(token, "/v1/boards/general/grants").send().await;
    response.unwrap().json::<GrantList>().await.unwrap().grants
}

fn entries(list: &[GrantEffect]) -> Vec<String> {
    list.iter()
        .map(|e| {
            let later = if e.at.is_some() { "later " } else { "" };
            format!("{later}{} {} {} > {}", e.who, e.pattern, e.before, e.after)
        })
        .collect()
}

fn effects(preview: &GrantPreview) -> Vec<String> {
    entries(&preview.effects)
}

fn grant_for(board: &Board, pattern: &str, who: &str, verbs: &str, secs: u64) -> String {
    let lasting = Some(Duration::from_secs(secs));
    operator::grant(&board.data_dir(), "general", pattern, who, verbs, lasting)
        .unwrap()
        .id
}

#[tokio::test]
async fn a_grant_changes_in_one_step_and_keeps_its_pattern_and_grantee() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("worker").await;
    board.grant("*", "admin", "all");
    let old = board.grant("build/", "worker", "read,post");

    let changed = put_grant(&board, &admin, &old, json!({ "expires_in_secs": 3600 })).await;
    assert_eq!(changed.status(), StatusCode::OK);
    let changed: GrantChanged = changed.json().await.unwrap();
    assert_ne!(changed.grant.id, old);
    assert_eq!(changed.grant.pattern, "build/");
    assert_eq!(changed.grant.grantee, "worker");
    assert_eq!(changed.grant.verbs, "read,post");
    assert_eq!(changed.grant.created_by, "admin");
    let end = changed.grant.expires_at.clone().unwrap();

    let again = put_grant(
        &board,
        &admin,
        &changed.grant.id,
        json!({ "verbs": "read" }),
    )
    .await;
    let again: GrantChanged = again.json().await.unwrap();
    assert_eq!(again.grant.verbs, "read");
    assert_eq!(again.grant.expires_at, Some(end));

    let endless = put_grant(
        &board,
        &admin,
        &again.grant.id,
        json!({ "no_expiry": true }),
    )
    .await;
    let endless: GrantChanged = endless.json().await.unwrap();
    assert_eq!(endless.grant.expires_at, None);
    let held = all_grants(&board, &admin).await;
    assert_eq!(held.len(), 2);

    for body in [
        json!({ "expires_in_secs": 60, "no_expiry": true }),
        json!({ "expires_in_secs": 0 }),
        json!({ "verbs": "rede" }),
    ] {
        error_of(
            put_grant(&board, &admin, &endless.grant.id, body).await,
            StatusCode::BAD_REQUEST,
            codes::INVALID_GRANT,
        )
        .await;
    }
    error_of(
        put_grant(&board, &admin, &old, json!({ "verbs": "read" })).await,
        StatusCode::NOT_FOUND,
        codes::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn an_area_manager_changes_only_within_what_it_holds() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let lead = board.enrol("lead").await;
    board.grant("*", "admin", "all");
    board.grant("*", "agents", "read,post,delete");
    let group = board.grant("build/", "agents", "read");
    let own = operator::grant(
        &board.data_dir(),
        "general",
        "build/",
        "lead",
        "read,grant.manage",
        Some(Duration::from_secs(3600)),
    )
    .unwrap()
    .id;

    let before = all_grants(&board, &admin).await;
    for (id, change, message) in [
        (
            &group,
            json!({ "expires_in_secs": 60 }),
            "you do not hold post,",
        ),
        (
            &group,
            json!({ "verbs": "read,post" }),
            "you do not hold post at build/",
        ),
        (&own, json!({ "no_expiry": true }), "must expire by then"),
        (
            &own,
            json!({ "expires_in_secs": 7200 }),
            "must expire by then",
        ),
    ] {
        let refused = error_of(
            put_grant(&board, &lead, id, change.clone()).await,
            StatusCode::FORBIDDEN,
            codes::NO_AUTHORITY,
        )
        .await;
        if message.contains("expire") {
            let end = refused.error.message.rsplit_once('(').unwrap().1;
            assert!(
                end.ends_with("Z)") && end.contains('T'),
                "{}",
                refused.error.message
            );
        }
        assert!(
            refused.error.message.contains(message),
            "{}",
            refused.error.message
        );
        let mut body = change;
        body["id"] = json!(id);
        let same = error_of(
            preview(&board, &lead, json!({ "change": body })).await,
            StatusCode::FORBIDDEN,
            codes::NO_AUTHORITY,
        )
        .await;
        assert!(same.error.message.contains(message));
    }
    assert_eq!(all_grants(&board, &admin).await, before);
}

#[tokio::test]
async fn a_preview_and_the_change_are_refused_alike() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let reader = board.enrol("reader").await;
    board.grant("*", "admin", "all");
    let id = board.grant("*", "reader", "read");

    let add = |grantee: &str, pattern: &str, verbs: &str| json!({ "pattern": pattern, "grantee": grantee, "verbs": verbs });
    for (token, new) in [
        (&reader, add("admin", "build/", "read")),
        (&admin, add("nobody-by-this-name", "build/", "read")),
        (&admin, add("everyone", "build/", "read")),
        (&admin, add("reader", "no spaces", "read")),
        (&admin, add("reader", "build/", "rede")),
    ] {
        let real = board
            .post_json(token, "/v1/boards/general/grants", new.clone())
            .send()
            .await
            .unwrap();
        let tried = preview(&board, token, json!({ "add": new })).await;
        assert!(real.status().is_client_error());
        assert_eq!(tried.status(), real.status());
        assert_eq!(tried.text().await.unwrap(), real.text().await.unwrap());
    }
    for (token, id) in [(&reader, id.as_str()), (&admin, "grt_0000000000000000")] {
        let removal = board
            .http
            .delete(board.at(&format!("/v1/boards/general/grants/{id}")))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        for (real, body) in [
            (removal, json!({ "remove": { "id": id } })),
            (
                put_grant(&board, token, id, json!({ "verbs": "read" })).await,
                json!({ "change": { "id": id, "verbs": "read" } }),
            ),
        ] {
            let tried = preview(&board, token, body).await;
            assert!(real.status().is_client_error());
            assert_eq!(tried.status(), real.status());
            assert_eq!(tried.text().await.unwrap(), real.text().await.unwrap());
        }
    }

    let derived = board.minted(&admin, &["*=read"]).await.token;
    error_of(
        preview(&board, &derived, json!({ "remove": { "id": id } })).await,
        StatusCode::FORBIDDEN,
        codes::DERIVED_TOKEN,
    )
    .await;
}

#[tokio::test]
async fn a_preview_tells_the_effect_and_changes_nothing() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("worker").await;
    board.grant("*", "admin", "all");
    board.grant("*", "worker", "read,post");
    board.grant("build/api", "worker", "read,post");
    board.posted(&admin, "hr/pay", "payroll").await;
    board.grant("hr/", "everyone", "none");
    let before = all_grants(&board, &admin).await;
    let last = || async {
        let events: Value = board
            .get(&admin, "/v1/boards/general/events?after=start&limit=1000")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        events
    };
    let events = last().await;

    let narrowed = previewed(
        &board,
        &admin,
        json!({ "add": { "pattern": "build/", "grantee": "worker", "verbs": "read" } }),
    )
    .await;
    assert_eq!(
        effects(&narrowed),
        ["worker build/ read,post > read"],
        "build/api has its own grant"
    );
    assert!(!narrowed.opens_reading && !narrowed.loses_manage && !narrowed.leaves_unmanaged);

    let opening = previewed(
        &board,
        &admin,
        json!({ "add": { "pattern": "hr/", "grantee": "admin", "verbs": "read" } }),
    )
    .await;
    assert_eq!(effects(&opening), ["admin hr/ none > read"]);
    assert!(opening.opens_reading);

    let everyone = previewed(
        &board,
        &admin,
        json!({ "add": { "pattern": "ops/", "grantee": "everyone", "verbs": "none" } }),
    )
    .await;
    assert_eq!(
        effects(&everyone),
        [
            "people ops/ none > none",
            "agents ops/ none > none",
            "services ops/ none > none",
            "admin ops/ all > none",
            "worker ops/ read,post > none",
        ]
    );
    assert!(everyone.loses_read && !everyone.others_affected);

    let own = before.iter().find(|g| g.grantee == "admin").unwrap();
    for body in [
        json!({ "remove": { "id": own.id } }),
        json!({ "change": { "id": own.id, "verbs": "read" } }),
        json!({ "change": { "id": own.id, "expires_in_secs": 60 } }),
    ] {
        let lockout = previewed(&board, &admin, body.clone()).await;
        assert!(lockout.loses_manage, "{body}");
        assert!(lockout.leaves_unmanaged, "{body}");
    }

    assert_eq!(all_grants(&board, &admin).await, before);
    assert_eq!(last().await, events);
}

async fn notices_of(response: reqwest::Response) -> usize {
    assert!(response.status().is_success(), "{}", response.status());
    response.json::<GrantChanged>().await.unwrap().notices.len()
}

#[tokio::test]
async fn reading_that_starts_when_a_grant_ends_is_announced_at_the_change() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.grant("*", "admin", "all");
    board.posted(&admin, "hr/pay", "payroll").await;
    board.posted(&admin, "ops/run", "rota").await;

    let shut = board.grant("hr/", "admin", "none");
    let change = json!({ "change": { "id": shut, "expires_in_secs": 3600 } });
    let told = previewed(&board, &admin, change).await;
    assert!(told.opens_reading && !told.loses_read);
    assert_eq!(effects(&told), ["admin hr/ none > none"]);
    assert_eq!(entries(&told.ending), ["admin hr/ none > all"]);
    let changed = put_grant(&board, &admin, &shut, json!({ "expires_in_secs": 3600 })).await;
    assert_eq!(notices_of(changed).await, 1);

    let closed = board.grant("ops/", "everyone", "none");
    let own =
        json!({ "pattern": "ops/", "grantee": "admin", "verbs": "none", "expires_in_secs": 3600 });
    let added = board
        .post_json(&admin, "/v1/boards/general/grants", own)
        .send()
        .await
        .unwrap();
    assert_eq!(notices_of(added).await, 0);
    let removal = json!({ "remove": { "id": closed } });
    assert!(previewed(&board, &admin, removal).await.opens_reading);
    let removed = board
        .http
        .delete(board.at(&format!("/v1/boards/general/grants/{closed}")))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(notices_of(removed).await, 1);
}

#[tokio::test]
async fn a_board_left_to_a_manager_who_ends_is_left_unmanaged() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("other").await;
    let own = board.grant("*", "admin", "all");
    operator::grant(
        &board.data_dir(),
        "general",
        "*",
        "other",
        "all",
        Some(Duration::from_secs(60)),
    )
    .unwrap();
    let told = previewed(&board, &admin, json!({ "remove": { "id": own } })).await;
    assert!(told.leaves_unmanaged && told.loses_manage);
    let grants = all_grants(&board, &admin).await;
    let other = grants.iter().find(|g| g.grantee == "other").unwrap();
    assert_eq!(told.unmanaged_from, other.expires_at);
}

#[tokio::test]
async fn a_manager_that_can_no_longer_act_keeps_no_board_managed() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("gone").await;
    let own = board.grant("*", "admin", "all");
    board.grant("*", "gone", "all");
    board.grant("*", "services", "all");
    board.grant("*", "people", "all");
    let removal = json!({ "remove": { "id": own } });
    let alone = || async { previewed(&board, &admin, removal.clone()).await };

    assert!(!alone().await.leaves_unmanaged);
    operator::revoke_principal(&board.data_dir(), "gone").unwrap();
    let told = alone().await;
    assert!(told.leaves_unmanaged && told.unmanaged_from.is_none());
    // A group counts once it has a member that can act.
    let email = "eve@example.com";
    operator::create_person_invite(&board.data_dir(), email, &InviteOptions::default()).unwrap();
    assert!(!alone().await.leaves_unmanaged);
    operator::revoke_principal(&board.data_dir(), email).unwrap();
    assert!(alone().await.leaves_unmanaged);
}

async fn remove_if_managed(board: &Board, token: &str, id: &str, query: &str) -> reqwest::Response {
    board
        .http
        .delete(board.at(&format!("/v1/boards/general/grants/{id}{query}")))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn a_conditional_change_is_refused_when_nobody_would_manage_the_board() {
    let board = Board::closed().await;
    let first = board.enrol("first").await;
    let second = board.enrol("second").await;
    let of_first = board.grant("*", "first", "all");
    let of_second = board.grant("*", "second", "all");

    let removed = remove_if_managed(&board, &first, &of_first, "?keep_managed=true").await;
    assert_eq!(removed.status(), StatusCode::OK);
    let before = all_grants(&board, &second).await;

    let removal = remove_if_managed(&board, &second, &of_second, "?keep_managed=true").await;
    error_of(removal, StatusCode::CONFLICT, codes::LEAVES_UNMANAGED).await;
    for body in [
        json!({ "verbs": "read" }),
        json!({ "expires_in_secs": 3600 }),
    ] {
        let url = format!("/v1/boards/general/grants/{of_second}?keep_managed=true");
        let change = board.http.put(board.at(&url)).bearer_auth(&second);
        let change = change.json(&body).send().await.unwrap();
        error_of(change, StatusCode::CONFLICT, codes::LEAVES_UNMANAGED).await;
    }
    let unclear = remove_if_managed(&board, &second, &of_second, "?keep_managed=perhaps").await;
    assert_eq!(unclear.status(), StatusCode::BAD_REQUEST);
    assert_eq!(all_grants(&board, &second).await, before);

    let anyway = remove_if_managed(&board, &second, &of_second, "").await;
    assert_eq!(anyway.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_preview_names_those_whose_grants_there_the_caller_manages() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let lead = board.enrol("lead").await;
    for name in ["worker", "inside", "above"] {
        board.enrol(name).await;
    }
    board.grant("*", "admin", "all");
    board.grant("*", "worker", "read,post");
    board.grant("build/", "lead", "read,grant.manage");
    board.grant("build/x", "inside", "read,post");
    board.grant("build/y", "above", "read,post");
    board.grant("*", "above", "read,post");
    let new = json!({ "add": { "pattern": "build/", "grantee": "agents", "verbs": "read" } });

    let all = previewed(&board, &admin, new.clone()).await;
    assert_eq!(
        effects(&all),
        [
            "agents build/ none > read",
            "admin build/ all > read",
            "above build/ read,post > read",
            "inside build/ none > read",
            "worker build/ read,post > read",
        ]
    );
    assert!(!all.others_affected);
    assert!(!all.effects[0].varies);
    assert!(all.effects[3].varies);

    let some = previewed(&board, &lead, new).await;
    assert_eq!(
        effects(&some),
        ["agents build/ none > read", "inside build/ none > read"]
    );
    assert!(some.others_affected);

    let own = json!({ "add": { "pattern": "build/x", "grantee": "lead", "verbs": "read" } });
    assert!(!previewed(&board, &lead, own).await.others_affected);
}

#[tokio::test]
async fn a_grant_elsewhere_on_the_board_is_no_part_of_a_preview() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let lead = board.enrol("lead").await;
    board.enrol("elsewhere").await;
    board.grant("*", "admin", "all");
    // So that the change leaves the admin as it is.
    board.grant("build/", "admin", "all");
    board.grant("build/", "lead", "read,grant.manage");
    board.grant("docs/", "elsewhere", "post");
    let new = json!({ "add": { "pattern": "build/", "grantee": "agents", "verbs": "read" } });

    let all = previewed(&board, &admin, new.clone()).await;
    assert_eq!(effects(&all), ["agents build/ none > read"]);
    assert!(!previewed(&board, &lead, new.clone()).await.others_affected);
    board.grant("*", "elsewhere", "post");
    assert!(previewed(&board, &lead, new).await.others_affected);
}

#[tokio::test]
async fn a_difference_that_starts_later_is_listed_with_its_moment() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let lead = board.enrol("lead").await;
    board.enrol("dana").await;
    board.enrol("eve").await;
    board.grant("*", "admin", "all");
    board.grant("build/", "lead", "read,grant.manage");
    grant_for(&board, "*", "dana", "read", 3600);
    grant_for(&board, "build/", "eve", "read,post", 7200);

    let new = json!({ "add": { "pattern": "build/", "grantee": "dana", "verbs": "read" } });
    let told = previewed(&board, &admin, new).await;
    assert_eq!(
        effects(&told),
        ["dana build/ read > read", "later dana build/ none > read"]
    );
    assert!(told.effects[1].at.is_some() && told.ending.is_empty());

    // An agent shadowed by its own grant until that ends, and one nobody
    // may be told about.
    let group = json!({ "add": { "pattern": "build/", "grantee": "agents", "verbs": "read" } });
    let told = previewed(&board, &admin, group.clone()).await;
    let eve: Vec<String> = effects(&told)
        .into_iter()
        .filter(|line| line.contains("eve "))
        .collect();
    assert_eq!(eve, ["later eve build/ none > read"]);
    let some = previewed(&board, &lead, group).await;
    assert_eq!(
        effects(&some),
        ["agents build/ none > read", "later eve build/ none > read"]
    );
    assert!(some.others_affected);

    // What the ending entry says is not said twice.
    let lasting = grant_for(&board, "docs/", "dana", "post", 7200);
    let sooner = json!({ "change": { "id": lasting, "expires_in_secs": 60 } });
    let told = previewed(&board, &admin, sooner).await;
    // Without the change dana would have kept post after the read grant ends.
    assert_eq!(
        effects(&told),
        [
            "dana docs/ post > post",
            "later dana docs/ post > none",
            "later dana docs/ none > none"
        ]
    );
    assert_eq!(entries(&told.ending), ["dana docs/ post > read"]);
}

#[tokio::test]
async fn a_preview_names_at_most_fifty_others() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.grant("*", "admin", "all");
    // Ten whose own grant there keeps them as they are, named before the rest.
    for n in 0..10 {
        let name = format!("kept-{n}");
        board.enrol(&name).await;
        board.grant("build/", &name, "read,post");
    }
    for n in 0..50 {
        let name = format!("worker-{n:02}");
        board.enrol(&name).await;
        board.grant("*", &name, "read,post");
    }

    let new = json!({ "add": { "pattern": "build/", "grantee": "agents", "verbs": "read" } });
    let workers = |told: &GrantPreview| {
        let named = told.effects.iter().filter(|e| e.who.starts_with("worker-"));
        named.count()
    };
    let told = previewed(&board, &admin, new.clone()).await;
    assert_eq!(workers(&told), 50);
    assert!(!told.others_affected);

    board.enrol("worker-50").await;
    board.grant("*", "worker-50", "read,post");
    let told = previewed(&board, &admin, new).await;
    assert_eq!(workers(&told), 50);
    assert!(told.others_affected);
}

#[tokio::test]
async fn a_change_that_opens_a_channel_to_its_maker_posts_a_notice() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.grant("*", "admin", "all");
    board.posted(&admin, "hr/pay", "payroll").await;
    board.grant("hr/", "everyone", "none");
    let id = board.grant("hr/", "admin", "post");

    let change = json!({ "change": { "id": id, "verbs": "read,post" } });
    assert!(previewed(&board, &admin, change).await.opens_reading);
    let changed = put_grant(&board, &admin, &id, json!({ "verbs": "read,post" })).await;
    let changed: GrantChanged = changed.json().await.unwrap();
    assert_eq!(changed.notices.len(), 1);
}

#[tokio::test]
async fn a_private_channel_admits_its_creator_and_whom_it_admits() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let ada = board.enrol("ada").await;
    let bob = board.enrol("bob").await;
    board.grant("*", "admin", "all");
    board.grant("*", "agents", "read,post,create");

    let made = board
        .post_json(
            &ada,
            "/v1/boards/general/channels",
            json!({ "path": "plans", "private": true }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(made.status(), StatusCode::CREATED);
    let made: ChannelCreated = made.json().await.unwrap();
    assert_eq!(made.grants.len(), 2);
    board.posted(&ada, "plans/q3", "secret plan").await;
    assert_eq!(board.channels_seen(&bob).await, Vec::<String>::new());
    error_of(
        board.post(&bob, "plans", "let me in").await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;

    // Not where it exists or a grant reaches.
    let again = board
        .post_json(
            &bob,
            "/v1/boards/general/channels",
            json!({ "path": "plans", "private": true }),
        )
        .send()
        .await
        .unwrap();
    error_of(again, StatusCode::CONFLICT, codes::CHANNEL_EXISTS).await;

    // The owner admits bob.
    assert_eq!(
        board
            .add_grant(&ada, "plans/", "bob", "read,post")
            .await
            .status(),
        StatusCode::CREATED
    );
    assert_eq!(board.channels_seen(&bob).await, ["plans", "plans/q3"]);

    // The admin can let themselves in, and it shows in the channel (Z9).
    assert_eq!(board.channels_seen(&admin).await, Vec::<String>::new());
    let me = board.add_grant(&admin, "plans/", "admin", "read").await;
    assert_eq!(me.status(), StatusCode::CREATED);
    let me: GrantChanged = me.json().await.unwrap();
    assert_eq!(me.notices.len(), 2, "plans and plans/q3 both exist");
    let thread: Thread = board
        .get(
            &bob,
            &format!("/v1/boards/general/threads/{}", me.notices[0]),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        thread.root.text.contains("Admin access"),
        "{}",
        thread.root.text
    );
    assert_eq!(
        thread
            .root
            .labels
            .get(openboard_api::grants::NOTICE_LABEL)
            .map(String::as_str),
        Some(openboard_api::grants::NOTICE_ACCESS_GRANTED)
    );
    assert_eq!(thread.root.by.handle, "admin");
}

#[tokio::test]
async fn explain_names_the_deciding_grant_and_guards_others_access() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let worker = board.enrol("worker").await;
    board.grant("*", "admin", "all");
    let narrow = board.grant("build/", "worker", "read,post");

    let explained: Explained = board
        .get(&worker, "/v1/boards/general/explain?channel=build/api")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(explained.verbs, "read,post");
    assert_eq!(explained.principal, "worker");
    assert_eq!(explained.deciding[0].id, narrow);

    let nothing: Explained = board
        .get(&worker, "/v1/boards/general/explain?channel=docs")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nothing.verbs, "none");
    assert!(nothing.deciding.is_empty());

    let refused = board
        .get(&worker, "/v1/boards/general/explain?channel=docs&for=admin")
        .send()
        .await
        .unwrap();
    error_of(refused, StatusCode::FORBIDDEN, codes::NO_AUTHORITY).await;
    let about: Explained = board
        .get(
            &admin,
            "/v1/boards/general/explain?channel=build/x&for=worker",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(about.principal, "worker");
    assert_eq!(about.verbs, "read,post");
}

#[tokio::test]
async fn a_manager_of_an_area_explains_access_there_and_only_there() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let lead = board.enrol("lead").await;
    board.enrol("worker").await;
    board.enrol("other").await;
    board.grant("*", "admin", "all");
    let narrow = board.grant("build/", "lead", "read,post,grant.manage");
    let wide = board.grant("*", "worker", "read");
    let inside = board.grant("build/api", "other", "post");

    let explain = |channel: &str, who: &str| {
        board.get(
            &lead,
            &format!("/v1/boards/general/explain?channel={channel}&for={who}"),
        )
    };

    let about: Explained = explain("build/api", "worker")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(about.verbs, "read");
    assert!(about.deciding.is_empty());
    assert!(about.wider);
    let about: Explained = explain("build/api", "other")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(about.deciding[0].id, inside);
    assert!(!about.wider);

    for who in ["worker", "nobody-by-this-name"] {
        let refused = explain("docs", who).send().await.unwrap();
        error_of(refused, StatusCode::FORBIDDEN, codes::NO_AUTHORITY).await;
    }
    let unknown = explain("build", "nobody-by-this-name")
        .send()
        .await
        .unwrap();
    error_of(unknown, StatusCode::NOT_FOUND, codes::NOT_FOUND).await;

    let own: Explained = board
        .get(&lead, "/v1/boards/general/explain?channel=build/api")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(own.deciding[0].id, narrow);
    assert!(!own.wider);
    let all: Explained = board
        .get(
            &admin,
            "/v1/boards/general/explain?channel=build/api&for=worker",
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all.deciding[0].id, wide);
    assert!(!all.wider);
}

#[tokio::test]
async fn task_manage_lets_an_admin_change_tasks_it_did_not_create() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let lead = board.enrol("lead").await;
    let other = board.enrol("other").await;
    board.grant("*", "admin", "all");
    board.grant("*", "agents", "read,post,create,task");
    let created: Value = board
        .post_json(
            &lead,
            "/v1/boards/general/tasks",
            json!({ "channel": "build", "text": "do it" }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["task"]["id"].as_str().unwrap().to_owned();
    let cancel = |token: &str| {
        board.post_json(
            token,
            &format!("/v1/boards/general/tasks/{id}/cancel"),
            json!({ "reason": "not needed" }),
        )
    };
    error_of(
        cancel(&other).send().await.unwrap(),
        StatusCode::FORBIDDEN,
        codes::NOT_TASK_CREATOR,
    )
    .await;
    assert_eq!(
        cancel(&admin).send().await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn an_open_board_admits_everyone_and_its_creators_own_their_boards() {
    let board = Board::start(true).await;
    let ada = board.enrol("ada").await;
    let bob = board.enrol("bob").await;
    board.posted(&ada, "notes", "general is open").await;
    let created = board
        .post_json(
            &ada,
            "/v1/boards/ada-board/messages",
            json!({ "channel": "notes", "text": "mine" }),
        )
        .send()
        .await
        .unwrap();
    assert!(created.status().is_success());
    // Bob can read it, and Ada holds grant.manage there.
    let list: GrantList = board
        .get(&ada, "/v1/boards/ada-board/grants")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list
        .grants
        .iter()
        .any(|grant| grant.grantee == "ada" && grant.verbs == "all"));
    let read = board
        .get(&bob, "/v1/boards/ada-board/threads?channel=notes")
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    error_of(
        board
            .post_json(
                &bob,
                "/v1/boards/ada-board/grants",
                json!({ "pattern": "*", "grantee": "bob", "verbs": "all" }),
            )
            .send()
            .await
            .unwrap(),
        StatusCode::FORBIDDEN,
        codes::NO_AUTHORITY,
    )
    .await;
}

// ---------------------------------------------------------------------------
// Derived tokens (A9, A10)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_derived_token_only_narrows_and_dies_with_its_parent() {
    let board = Board::closed().await;
    let lead = board.enrol("lead").await;
    board.grant("*", "lead", "all");
    board.posted(&lead, "docs", "not for the worker").await;
    board.posted(&lead, "build/api", "work here").await;

    let worker = board
        .minted(&lead, &["build/=read,post,react,label,task.claim"])
        .await;
    assert_eq!(worker.info.can, ["build/=read,post,react,label,task.claim"]);
    assert!(worker.info.credential.parent.is_some());
    let token = worker.token.clone();

    board.posted(&token, "build/api", "within scope").await;
    error_of(
        board.post(&token, "docs", "outside").await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    assert_eq!(board.channels_seen(&token).await, ["build/api"]);
    // It holds what the lead holds there, no more: no task.create.
    let created = board
        .post_json(
            &token,
            "/v1/boards/general/tasks",
            json!({ "channel": "build/api", "text": "a task" }),
        )
        .send()
        .await
        .unwrap();
    error_of(created, StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
    // A derived token cannot change grants, even with grant.manage in scope.
    let wide = board.minted(&lead, &["*=all"]).await;
    error_of(
        board.add_grant(&wide.token, "build/", "lead", "read").await,
        StatusCode::FORBIDDEN,
        codes::DERIVED_TOKEN,
    )
    .await;
    // Nor create a board or a private channel.
    let other = board
        .post_json(
            &wide.token,
            "/v1/boards/general/channels",
            json!({ "path": "secret", "private": true }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), StatusCode::FORBIDDEN);
    // A token for general is nothing on another board.
    operator::grant(&board.data_dir(), "other", "*", "lead", "all", None).unwrap();
    let elsewhere = board
        .get(&wide.token, "/v1/boards/other/threads?channel=notes")
        .send()
        .await
        .unwrap();
    assert_eq!(elsewhere.status(), StatusCode::FORBIDDEN);

    // Minting from a derived token: the child is still within the parent.
    let grandchild = board.minted(&token, &["*=read,post"]).await;
    error_of(
        board.post(&grandchild.token, "docs", "still outside").await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    board
        .posted(&grandchild.token, "build/api", "inside both")
        .await;

    // The lead lists and revokes; everything below goes with it.
    let listed: openboard_api::tokens::TokenList = board
        .get(&lead, "/v1/tokens")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed.tokens.len(), 3);
    let mine: openboard_api::tokens::TokenList = board
        .get(&token, "/v1/tokens")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        mine.tokens.len(),
        1,
        "a derived token sees only its own children"
    );
    let revoked = board
        .http
        .delete(board.at(&format!("/v1/tokens/{}", worker.info.credential.id)))
        .bearer_auth(&lead)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::OK);
    for dead in [&token, &grandchild.token] {
        let response = board.get(dead, "/v1/whoami").send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    board.posted(&lead, "docs", "the parent lives on").await;
    board
        .posted(&wide.token, "docs", "and its other child")
        .await;
}

#[tokio::test]
async fn a_derived_token_cannot_outlive_its_parent_and_binds_its_profile() {
    let board = Board::closed().await;
    let lead = board.enrol("lead").await;
    board.grant("*", "lead", "all");
    let short = board
        .mint(
            &lead,
            json!({ "board": "general", "can": ["*=all"], "ttl_secs": 60 }),
        )
        .await;
    let short: openboard_api::tokens::TokenMinted = short.json().await.unwrap();
    let child = board
        .mint(
            &short.token,
            json!({ "board": "general", "can": ["*=all"], "ttl_secs": 86_400, "profile": "fx" }),
        )
        .await;
    assert_eq!(child.status(), StatusCode::CREATED);
    let child: openboard_api::tokens::TokenMinted = child.json().await.unwrap();
    assert!(child.info.credential.expires_at <= short.info.credential.expires_at);
    assert_eq!(child.info.credential.profile.as_deref(), Some("fx"));

    let posted = board.posted(&child.token, "notes", "as fx").await;
    assert_eq!(posted.message.by.profile.as_deref(), Some("fx"));
    let other = board
        .post_json(
            &child.token,
            "/v1/boards/general/messages",
            json!({ "channel": "notes", "text": "as ops" }),
        )
        .header(openboard_api::PROFILE_HEADER, "ops")
        .send()
        .await
        .unwrap();
    error_of(other, StatusCode::BAD_REQUEST, codes::INVALID_PROFILE).await;

    for bad in [
        json!({ "board": "general", "can": [] }),
        json!({ "board": "general", "can": ["build/"] }),
        json!({ "board": "general", "can": ["build/=fly"] }),
        json!({ "board": "general", "can": ["*=read"], "ttl_secs": 0 }),
    ] {
        let response = board.mint(&lead, bad.clone()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
}

// ---------------------------------------------------------------------------
// Profile limits (A8)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_limited_profile_narrows_only_on_its_board_and_only_when_declared() {
    let board = Board::closed().await;
    let ada = board.enrol("ada").await;
    board.grant("*", "ada", "all");
    operator::grant(&board.data_dir(), "other", "*", "ada", "all", None).unwrap();
    board.posted(&ada, "build/api", "work").await;
    board.posted(&ada, "docs", "words").await;

    let set = board
        .http
        .put(board.at("/v1/boards/general/profiles/fx"))
        .bearer_auth(&ada)
        .json(&json!({ "can": ["build/=read,post"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(set.status(), StatusCode::OK);
    let as_fx = |channel: &str| {
        board
            .post_json(
                &ada,
                "/v1/boards/general/messages",
                json!({ "channel": channel, "text": "as fx" }),
            )
            .header(openboard_api::PROFILE_HEADER, "fx")
    };
    assert!(as_fx("build/api")
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    error_of(
        as_fx("docs").send().await.unwrap(),
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    // Undeclared, or declared on another board: Ada's own access.
    board.posted(&ada, "docs", "as ada").await;
    let elsewhere = board
        .post_json(
            &ada,
            "/v1/boards/other/messages",
            json!({ "channel": "docs", "text": "fx elsewhere" }),
        )
        .header(openboard_api::PROFILE_HEADER, "fx")
        .send()
        .await
        .unwrap();
    assert!(elsewhere.status().is_success());
    let explained: Explained = board
        .get(&ada, "/v1/boards/general/explain?channel=build/api")
        .header(openboard_api::PROFILE_HEADER, "fx")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(explained.verbs, "read,post");
    assert!(explained.narrowed);

    // A token bound to fx carries the limit; it cannot lift it.
    let bound = board
        .mint(
            &ada,
            json!({ "board": "general", "can": ["*=all"], "profile": "fx" }),
        )
        .await;
    let bound: openboard_api::tokens::TokenMinted = bound.json().await.unwrap();
    error_of(
        board.post(&bound.token, "docs", "via token").await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    let lift = board
        .http
        .delete(board.at("/v1/boards/general/profiles/fx"))
        .bearer_auth(&bound.token)
        .send()
        .await
        .unwrap();
    error_of(lift, StatusCode::FORBIDDEN, codes::DERIVED_TOKEN).await;

    let lift = board
        .http
        .delete(board.at("/v1/boards/general/profiles/fx"))
        .bearer_auth(&ada)
        .send()
        .await
        .unwrap();
    assert_eq!(lift.status(), StatusCode::NO_CONTENT);
    board.posted(&bound.token, "docs", "lifted").await;
}

// ---------------------------------------------------------------------------
// Delivery-time checks (Z14) and claims across a subtree
// ---------------------------------------------------------------------------

#[tokio::test]
async fn removing_a_grant_ends_open_waits_and_streams() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let worker = board.enrol("worker").await;
    board.grant("*", "admin", "all");
    let grant = board.grant("build/", "worker", "read,post");
    board.posted(&admin, "build/api", "work").await;

    let poll = board
        .get(
            &worker,
            "/v1/boards/general/events?channel=build/api&wait=30",
        )
        .send();
    let stream = board
        .get(&worker, "/v1/boards/general/events/stream?channel=build/")
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    let data_dir = board.data_dir();
    let revoke = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        tokio::task::spawn_blocking(move || operator::ungrant(&data_dir, &grant))
            .await
            .unwrap()
            .unwrap();
    };
    let (response, ()) =
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(poll, revoke) })
            .await
            .expect("the long-poll ends promptly");
    error_of(response.unwrap(), StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
    let sent = tokio::time::timeout(Duration::from_secs(5), stream.text())
        .await
        .expect("the stream ends promptly")
        .unwrap();
    assert!(!sent.contains("data:"), "{sent}");
}

#[tokio::test]
async fn a_narrowed_grant_filters_what_an_open_wait_delivers() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let worker = board.enrol("worker").await;
    board.grant("*", "admin", "all");
    board.grant("*", "worker", "read");
    board.posted(&admin, "docs", "open for now").await;
    let start: Value = board
        .get(&worker, "/v1/boards/general/events")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cursor = start["cursor"].as_str().unwrap().to_owned();
    let poll = board
        .get(
            &worker,
            &format!("/v1/boards/general/events?after={cursor}&wait=10"),
        )
        .send();
    let narrow = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let response = board.add_grant(&admin, "docs", "worker", "none").await;
        assert_eq!(response.status(), StatusCode::CREATED);
        // Past the next recheck.
        tokio::time::sleep(Duration::from_millis(300)).await;
        board.posted(&admin, "docs", "closed now").await;
        board.posted(&admin, "build", "still open").await;
    };
    let (response, ()) = tokio::join!(poll, narrow);
    let events: Value = response.unwrap().json().await.unwrap();
    let channels: Vec<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["channel"].as_str().unwrap())
        .collect();
    assert!(!channels.contains(&"docs"), "{events}");
}

#[tokio::test]
async fn a_claim_across_a_subtree_takes_only_what_the_caller_may_claim() {
    let board = Board::closed().await;
    let lead = board.enrol("lead").await;
    let worker = board.enrol("worker").await;
    board.grant("*", "lead", "all");
    board.grant("build/", "worker", "read,post");
    board.grant("build/api", "worker", "read,post,task.claim");
    for channel in ["build/web", "build/api"] {
        let created = board
            .post_json(
                &lead,
                "/v1/boards/general/tasks",
                json!({ "channel": channel, "text": format!("work in {channel}") }),
            )
            .send()
            .await
            .unwrap();
        assert!(created.status().is_success(), "{}", created.status());
    }
    let claimed: Value = board
        .post_json(
            &worker,
            "/v1/boards/general/tasks/claim",
            json!({ "channel": "build/", "from": ["lead"] }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        claimed["claim"]["task"]["channel"], "build/api",
        "{claimed}"
    );
    let again: Value = board
        .post_json(
            &worker,
            "/v1/boards/general/tasks/claim",
            json!({ "channel": "build/", "from": ["lead"] }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(again["claim"].is_null(), "{again}");
    // Where it holds no task.claim at all, the claim is refused outright.
    let refused = board
        .post_json(
            &worker,
            "/v1/boards/general/tasks/claim",
            json!({ "channel": "build/web" }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------------------
// Intake channels (S4)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn requests_arrive_in_intake_and_only_task_creators_promote_them() {
    let board = Board::closed().await;
    let lead = board.enrol("lead").await;
    let worker = board.enrol("worker").await;
    let customer = board.enrol("customer").await;
    board.grant("*", "lead", "all");
    board.grant("inbox", "customer", "read,post");
    board.grant("inbox", "worker", "read");
    board.grant("build/", "worker", "read,post,react,label,task.claim");

    let made = board
        .post_json(
            &lead,
            "/v1/boards/general/channels",
            json!({ "path": "inbox", "intake": true }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(made.status(), StatusCode::CREATED);
    let request = board
        .posted(&customer, "inbox", "please add CSV export")
        .await;
    let request_id = request.message.id.clone();

    // No tasks in intake: not created there, not made from its threads.
    let create = |token: &str, body: Value| {
        board
            .post_json(token, "/v1/boards/general/tasks", body)
            .send()
    };
    error_of(
        create(&lead, json!({ "channel": "inbox", "text": "a task" }))
            .await
            .unwrap(),
        StatusCode::CONFLICT,
        codes::INTAKE_CHANNEL,
    )
    .await;
    error_of(
        create(&lead, json!({ "thread_id": request_id }))
            .await
            .unwrap(),
        StatusCode::CONFLICT,
        codes::INTAKE_CHANNEL,
    )
    .await;

    // The worker cannot promote it: it lacks task.create in build/.
    error_of(
        create(
            &worker,
            json!({ "channel": "build/api", "text": "CSV export", "origin": request_id }),
        )
        .await
        .unwrap(),
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    board.posted(&lead, "build/api", "the work channel").await;
    let promoted: Value = create(
        &lead,
        json!({ "channel": "build/api", "text": "CSV export", "origin": request_id }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(
        promoted["task"]["labels"]["board.origin"], request_id,
        "{promoted}"
    );

    // The worker claims, replies and completes it with post and task.claim.
    let claimed: Value = board
        .post_json(
            &worker,
            "/v1/boards/general/tasks/claim",
            json!({ "channel": "build/", "from": ["lead"] }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let claim = &claimed["claim"];
    let id = claim["task"]["id"].as_str().unwrap().to_owned();
    let reply = board
        .post_json(
            &worker,
            "/v1/boards/general/messages",
            json!({ "thread_id": id, "text": "halfway" }),
        )
        .send()
        .await
        .unwrap();
    assert!(reply.status().is_success(), "{}", reply.status());
    let done = board
        .post_json(
            &worker,
            &format!("/v1/boards/general/tasks/{id}/complete"),
            json!({ "epoch": claim["epoch"], "token": claim["token"], "result": "shipped" }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        done.status(),
        StatusCode::OK,
        "{}",
        done.text().await.unwrap()
    );

    // An origin in a work channel is refused; changing a mode takes
    // grant.manage there.
    let wrong = create(
        &lead,
        json!({ "channel": "build/api", "text": "again", "origin": id }),
    )
    .await
    .unwrap();
    assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
    let mode = |token: &str| {
        board
            .post_json(
                token,
                "/v1/boards/general/channels/mode",
                json!({ "path": "inbox", "intake": false }),
            )
            .send()
    };
    error_of(
        mode(&worker).await.unwrap(),
        StatusCode::FORBIDDEN,
        codes::NO_AUTHORITY,
    )
    .await;
    assert_eq!(mode(&lead).await.unwrap().status(), StatusCode::OK);
    let channels: Value = board
        .get(&lead, "/v1/boards/general/channels")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        channels["channels"]
            .as_array()
            .unwrap()
            .iter()
            .all(|channel| channel.get("intake").is_none()),
        "{channels}"
    );
}

#[tokio::test]
async fn deleting_someone_elses_message_takes_delete() {
    let board = Board::closed().await;
    let ada = board.enrol("ada").await;
    let bob = board.enrol("bob").await;
    let moderator = board.enrol("moderator").await;
    board.grant("*", "agents", "read,post,create");
    board.grant("*", "moderator", "read,post,delete");
    let posted = board.posted(&ada, "notes", "spam").await;
    let delete = |token: &str| {
        board
            .http
            .delete(board.at(&format!(
                "/v1/boards/general/messages/{}",
                posted.message.id
            )))
            .bearer_auth(token)
            .send()
    };
    error_of(
        delete(&bob).await.unwrap(),
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
    let deleted: Value = delete(&moderator).await.unwrap().json().await.unwrap();
    assert!(deleted["deleted_at"].is_string(), "{deleted}");
}

#[tokio::test]
async fn a_notice_goes_only_to_the_channels_the_change_opens() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("other").await;
    board.grant("*", "admin", "all");
    for channel in ["hr/pay", "hr/own", "ops/run"] {
        board.posted(&admin, channel, "before").await;
    }
    board.grant("hr/", "everyone", "none");
    board.grant("hr/own", "admin", "none");

    for (grantee, opened) in [("other", 0), ("admin", 1)] {
        let new = json!({ "pattern": "hr/", "grantee": grantee, "verbs": "read" });
        let told = previewed(&board, &admin, json!({ "add": new })).await;
        assert_eq!(told.opens_reading, opened > 0);
        let added = board
            .post_json(&admin, "/v1/boards/general/grants", new)
            .send()
            .await
            .unwrap();
        assert_eq!(notices_of(added).await, opened);
    }
}

#[tokio::test]
async fn a_later_moment_that_differs_from_now_is_listed() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("w").await;
    board.grant("*", "admin", "all");
    board.grant("*", "agents", "read,post,delete");
    grant_for(&board, "ops/", "agents", "none", 3600);
    let own = board.grant("ops/", "w", "read");

    let told = previewed(&board, &admin, json!({ "remove": { "id": own } })).await;
    assert_eq!(
        effects(&told),
        ["w ops/ read > none", "later w ops/ read > read,post,delete"]
    );
}

#[tokio::test]
async fn a_difference_after_the_grant_ends_is_still_listed() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("w").await;
    board.grant("*", "admin", "all");
    board.grant("*", "agents", "read,post,delete");
    grant_for(&board, "ops/", "agents", "none", 7 * 86400);
    let own = board.grant("ops/", "w", "read");

    let sooner = json!({ "change": { "id": own, "expires_in_secs": 86400 } });
    let told = previewed(&board, &admin, sooner).await;
    assert_eq!(
        effects(&told),
        ["w ops/ read > read", "later w ops/ read > read,post,delete"]
    );
    assert_eq!(entries(&told.ending), ["w ops/ read > none"]);
    // The first difference is at the grant's end, before the later entry.
    assert!(told.effects[0].until < told.effects[1].at);
    assert!(told.effects[0].until.is_some());
}

#[tokio::test]
async fn a_difference_that_returns_after_stopping_is_listed() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("w").await;
    board.grant("*", "admin", "all");
    board.grant("*", "agents", "read,post,delete");
    grant_for(&board, "eng/", "agents", "read", 7200);
    grant_for(&board, "eng/deep/", "agents", "none", 3600);
    let own = board.grant("eng/deep/", "w", "read");

    let told = previewed(&board, &admin, json!({ "remove": { "id": own } })).await;
    assert_eq!(
        effects(&told),
        [
            "w eng/deep/ read > none",
            "later w eng/deep/ read > read",
            "later w eng/deep/ read > read,post,delete"
        ]
    );
    assert!(told.more_later.is_empty());
}

#[tokio::test]
async fn a_preview_lists_at_most_five_later_moments_for_each() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("w").await;
    board.grant("*", "admin", "all");
    for (n, verbs) in ["post", "react", "label", "create", "delete", "task"]
        .into_iter()
        .enumerate()
    {
        grant_for(&board, "ops/", "agents", verbs, 3600 * (n as u64 + 1));
    }
    let own = board.grant("ops/", "w", "read");

    let told = previewed(&board, &admin, json!({ "remove": { "id": own } })).await;
    let later = told.effects.iter().filter(|e| e.at.is_some());
    assert_eq!(later.count(), 5);
    assert_eq!(told.more_later, ["w"]);
}

#[tokio::test]
async fn a_change_is_refused_when_the_board_would_be_unmanaged_too_early() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("other").await;
    let own = board.grant("*", "admin", "all");
    let other = grant_for(&board, "*", "other", "all", 30 * 86_400);
    let removal = json!({ "remove": { "id": own } });
    let told = previewed(&board, &admin, removal).await;
    let shown = told.unmanaged_from.unwrap();
    let remove = |query: String| {
        let (board, admin, own) = (&board, &admin, &own);
        async move { remove_if_managed(board, admin, own, &query).await }
    };

    // A millisecond later than the board stays managed, or for good.
    let (start, rest) = shown.split_at(20);
    let millis: u32 = rest.trim_end_matches('Z').parse().unwrap();
    let mut refused = vec![format!("?keep_managed_until={shown}&keep_managed=true")];
    if millis < 999 {
        refused.push(format!("?keep_managed_until={start}{:03}Z", millis + 1));
    }
    for query in refused {
        error_of(
            remove(query).await,
            StatusCode::CONFLICT,
            codes::LEAVES_UNMANAGED,
        )
        .await;
    }
    for query in ["?keep_managed_until=soon", "?keep_managed_until="] {
        assert_eq!(remove(query.into()).await.status(), StatusCode::BAD_REQUEST);
    }
    // Exactly what was shown is not too early.
    let url = format!("/v1/boards/general/grants/{own}");
    let change = json!({ "expires_in_secs": 3600 });
    let preview = json!({ "change": { "id": own, "expires_in_secs": 3600 } });
    board.grant("*", "people", "read");
    let moving = previewed(&board, &admin, preview)
        .await
        .unmanaged_from
        .unwrap();
    assert_eq!(moving, shown);
    let kept = format!("{url}?keep_managed_until={shown}");
    let response = board.http.put(board.at(&kept)).bearer_auth(&admin);
    let response = response.json(&change).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let own = response.json::<GrantChanged>().await.unwrap().grant.id;
    let url = format!("/v1/boards/general/grants/{own}");

    let revoked = remove_if_managed(&board, &admin, &other, "").await;
    assert_eq!(revoked.status(), StatusCode::OK);
    let query = format!("?keep_managed_until={shown}");
    let late = remove_if_managed(&board, &admin, &own, &query).await;
    error_of(late, StatusCode::CONFLICT, codes::LEAVES_UNMANAGED).await;
    // Nor is a shown end that was counted from the time of the preview.
    let change = json!({ "expires_in_secs": 1800 });
    let preview = json!({ "change": { "id": own, "expires_in_secs": 1800 } });
    let moving = previewed(&board, &admin, preview)
        .await
        .unmanaged_from
        .unwrap();
    let kept = format!("{url}?keep_managed_until={moving}");
    let response = board.http.put(board.at(&kept)).bearer_auth(&admin);
    let response = response.json(&change).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

// Removing a principal

fn grant_on(board: &Board, name: &str, pattern: &str, who: &str, verbs: &str) -> String {
    operator::grant(&board.data_dir(), name, pattern, who, verbs, None)
        .unwrap()
        .id
}

/// `pattern grantee verbs` of each grant of `board`, sorted.
fn held(board: &Board, name: &str) -> Vec<String> {
    let mut held: Vec<String> = operator::list_grants(&board.data_dir(), Some(name))
        .unwrap()
        .into_iter()
        .map(|grant| format!("{} {} {}", grant.pattern, grant.grantee, grant.verbs))
        .collect();
    held.sort();
    held
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

#[tokio::test]
async fn revoking_removes_grants_on_every_board_and_keeps_those_given() {
    let board = Board::closed().await;
    for name in ["general", "other"] {
        grant_on(&board, name, "*", "agents", "read");
    }
    let lead = board.enrol("lead").await;
    board.enrol("worker").await;
    let theirs = [
        board.grant("*", "lead", "all"),
        grant_on(&board, "other", "build/", "lead", "read,post,create"),
    ];
    added_id_for(&board, &lead, "docs", "worker", "read,post").await;

    let revoked = operator::revoke_principal(&board.data_dir(), "LEAD").unwrap();
    assert_eq!(sorted(revoked.grants), sorted(theirs.to_vec()));
    assert_eq!(
        held(&board, "general"),
        ["* agents read", "docs worker read,post"]
    );
    assert_eq!(held(&board, "other"), ["* agents read"]);

    let back = board.enrol("lead").await;
    board.grant("*", "worker", "post,create");
    let response = board
        .get(&back, "/v1/boards/general/explain?channel=docs")
        .send()
        .await
        .unwrap();
    let explained: Explained = response.json().await.unwrap();
    assert_eq!(explained.verbs, "read");
    let again = operator::revoke_principal(&board.data_dir(), "lead").unwrap();
    assert!(again.grants.is_empty(), "{again:?}");
}

async fn added_id_for(board: &Board, token: &str, pattern: &str, who: &str, verbs: &str) {
    let response = board.add_grant(token, pattern, who, verbs).await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn revoking_keeps_what_holds_a_principal_below_its_group() {
    let board = Board::closed().await;
    board.grant("*", "agents", "read,post");
    board.enrol("agent-a").await;
    let closed = board.grant("secret/", "Agent-A", "none");
    let narrower = board.grant("build/", "agent-a", "read");
    let mixed = operator::grant(
        &board.data_dir(),
        "general",
        "docs",
        "agent-a",
        "post,create",
        Some(Duration::from_secs(3600)),
    )
    .unwrap();
    let wider = board.grant("*", "agent-a", "read,post,react");
    let same = board.grant("notes", "agent-a", "read,post");
    // As narrow as the group grant there, which ends before it does.
    operator::grant(
        &board.data_dir(),
        "general",
        "temp/",
        "agents",
        "none",
        Some(Duration::from_secs(3600)),
    )
    .unwrap();
    board.grant("temp/", "agent-a", "none");

    let revoked = operator::revoke_principal(&board.data_dir(), "AGENT-A").unwrap();
    assert_eq!(sorted(revoked.grants), sorted(vec![mixed.id, wider, same]));
    assert_eq!(
        held(&board, "general"),
        [
            "* agents read,post",
            "build/ agent-a read",
            "docs agent-a post",
            "secret/ agent-a none",
            "temp/ agent-a none",
            "temp/ agents none",
        ]
    );
    let after = operator::list_grants(&board.data_dir(), Some("general")).unwrap();
    for id in [closed, narrower] {
        assert!(after.iter().any(|grant| grant.id == id), "{after:?}");
    }
    let docs = after.iter().find(|grant| grant.pattern == "docs").unwrap();
    assert_eq!(docs.expires_at, mixed.expires_at);
    let again = operator::revoke_principal(&board.data_dir(), "agent-a").unwrap();
    assert!(again.grants.is_empty(), "{again:?}");
}

#[tokio::test]
async fn revoking_can_keep_grants_and_a_later_run_removes_them() {
    let board = Board::closed().await;
    let email = "ada@example.com";
    operator::create_person_invite(&board.data_dir(), email, &InviteOptions::default()).unwrap();
    let id = board.grant("*", email, "read,post");

    let kept =
        operator::revoke_principal_keeping_grants(&board.data_dir(), "Ada@Example.com").unwrap();
    assert_eq!((kept.invites.len(), kept.grants.len()), (1, 0));
    assert_eq!(held(&board, "general"), [format!("* {email} read,post")]);

    let revoked = operator::revoke_principal(&board.data_dir(), email).unwrap();
    assert!(revoked.invites.is_empty(), "{revoked:?}");
    assert_eq!(revoked.grants, [id]);
    assert!(held(&board, "general").is_empty());
}

// Names that do not exist

async fn few_names(budget: u32) -> Board {
    Board::start_with(false, |limits| limits.unknown_names = budget).await
}

async fn explain_for(board: &Board, token: &str, who: &str) -> reqwest::Response {
    let path = format!("/v1/boards/general/explain?channel=notes&for={who}");
    board.get(token, &path).send().await.unwrap()
}

async fn task_for(board: &Board, token: &str, assignee: Option<&str>) -> reqwest::Response {
    let body = json!({ "channel": "notes", "text": "a task", "for": assignee });
    board
        .post_json(token, "/v1/boards/general/tasks", body)
        .send()
        .await
        .unwrap()
}

async fn refused_for_names(response: reqwest::Response) {
    assert!(response.headers().contains_key("retry-after"));
    let body = error_of(response, StatusCode::TOO_MANY_REQUESTS, codes::RATE_LIMITED).await;
    assert!(body.error.message.contains("do not exist"), "{body:?}");
}

#[tokio::test]
async fn unknown_names_share_one_budget_across_routes_and_credentials() {
    let board = few_names(5).await;
    let admin = board.enrol("admin").await;
    let second = board.enrol("admin").await;
    let other = board.enrol("other").await;
    board.enrol("worker").await;
    board.grant("*", "admin", "all");
    board.grant("*", "other", "all");
    let made: Value = task_for(&board, &admin, None).await.json().await.unwrap();
    let task = made["task"]["id"].as_str().unwrap().to_owned();
    let act = format!("/v1/boards/general/tasks/{task}/assign");

    let missing = StatusCode::NOT_FOUND;
    let response = board.add_grant(&admin, "a", "nobody-1", "read").await;
    error_of(response, missing, codes::NOT_FOUND).await;
    let change = json!({ "add": { "pattern": "a", "grantee": "nobody-2", "verbs": "read" } });
    error_of(
        preview(&board, &second, change).await,
        missing,
        codes::NOT_FOUND,
    )
    .await;
    let response = explain_for(&board, &second, "nobody-3").await;
    error_of(response, missing, codes::NOT_FOUND).await;
    let response = task_for(&board, &admin, Some("@nobody-4")).await;
    error_of(response, StatusCode::BAD_REQUEST, codes::INVALID_ASSIGNEE).await;
    let response = board
        .post_json(&second, &act, json!({ "assignee": "nobody-5/w" }))
        .send()
        .await
        .unwrap();
    error_of(response, StatusCode::BAD_REQUEST, codes::INVALID_ASSIGNEE).await;

    for name in ["worker", "nobody-6", "admin"] {
        refused_for_names(board.add_grant(&admin, "a", name, "read").await).await;
        refused_for_names(explain_for(&board, &second, name).await).await;
        refused_for_names(task_for(&board, &admin, Some(&format!("@{name}"))).await).await;
        let change = json!({ "add": { "pattern": "a", "grantee": name, "verbs": "read" } });
        refused_for_names(preview(&board, &admin, change).await).await;
        let body = json!({ "assignee": format!("@{name}") });
        refused_for_names(board.post_json(&admin, &act, body).send().await.unwrap()).await;
        let batch = json!({
            "channel": "notes",
            "tasks": [{ "text": "a task", "for": format!("@{name}") }],
        });
        refused_for_names(
            board
                .post_json(&admin, "/v1/boards/general/tasks/batch", batch)
                .send()
                .await
                .unwrap(),
        )
        .await;
    }
    for group in ["agents", "people"] {
        let response = board.add_grant(&admin, "b", group, "read").await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    assert_eq!(
        board
            .add_grant(&admin, "c", "everyone", "none")
            .await
            .status(),
        StatusCode::CREATED
    );
    for assignee in [None, Some("worker-1")] {
        let response = task_for(&board, &admin, assignee).await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let response = explain_for(&board, &other, "nobody-1").await;
    error_of(response, missing, codes::NOT_FOUND).await;
    let response = explain_for(&board, &other, "worker").await;
    assert_eq!(response.status(), StatusCode::OK);

    let limited = operator::security_log(&board.data_dir(), None)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.kind == log_kinds::RATE_LIMITED)
        .count();
    assert_eq!(limited, 1);
}

#[tokio::test]
async fn names_that_exist_and_refused_changes_cost_nothing() {
    let board = few_names(1).await;
    let admin = board.enrol("admin").await;
    let reader = board.enrol("reader").await;
    board.enrol("worker").await;
    board.grant("*", "admin", "all");
    board.grant("*", "reader", "read");

    for round in 0..4 {
        let pattern = format!("c{round}");
        let response = board.add_grant(&admin, &pattern, "worker", "read").await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let response = explain_for(&board, &admin, "Worker").await;
        assert_eq!(response.status(), StatusCode::OK);
        let response = task_for(&board, &admin, Some("@admin")).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let response = board.add_grant(&reader, "a", "nobody", "read").await;
        error_of(response, StatusCode::FORBIDDEN, codes::NO_AUTHORITY).await;
    }
    let response = board.add_grant(&admin, "a", "nobody", "read").await;
    error_of(response, StatusCode::NOT_FOUND, codes::NOT_FOUND).await;
    refused_for_names(board.add_grant(&admin, "a", "worker", "read").await).await;
}

#[tokio::test]
async fn parallel_requests_stay_within_the_budget() {
    let board = std::sync::Arc::new(few_names(5).await);
    let admin = board.enrol("admin").await;
    board.grant("*", "admin", "all");
    let mut requests = tokio::task::JoinSet::new();
    for n in 0..24 {
        let (board, admin) = (board.clone(), admin.clone());
        requests.spawn(async move {
            let name = format!("nobody-{n}");
            explain_for(&board, &admin, &name).await.status()
        });
    }
    let answers = requests.join_all().await;
    let count = |status| answers.iter().filter(|answer| **answer == status).count();
    assert_eq!(count(StatusCode::NOT_FOUND), 5, "{answers:?}");
    assert_eq!(count(StatusCode::TOO_MANY_REQUESTS), 19, "{answers:?}");
}

/// The handles a posted, edited or created message mentions.
async fn mentioned(response: reqwest::Response, at: &str) -> Vec<String> {
    assert!(response.status().is_success(), "{}", response.status());
    let body: Value = response.json().await.unwrap();
    body.pointer(at)
        .unwrap_or(&body)
        .get("mentions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|mention| mention["handle"].as_str().unwrap().to_owned())
        .collect()
}

async fn edit_text(board: &Board, token: &str, id: &str, text: &str) -> reqwest::Response {
    board
        .http
        .patch(board.at(&format!("/v1/boards/general/messages/{id}")))
        .bearer_auth(token)
        .json(&json!({ "text": text }))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn mentioned_addresses_have_their_own_budget_and_writes_go_through() {
    let board = few_names(3).await;
    let admin = board.enrol("admin").await;
    board.enrol("worker").await;
    let email = "ada@example.com";
    operator::create_person_invite(&board.data_dir(), email, &InviteOptions::default()).unwrap();
    board.grant("*", "admin", "all");

    for _ in 0..4 {
        let response = board
            .post(&admin, "notes", "@ada@example.com @nobody @types/node")
            .await;
        assert_eq!(mentioned(response, "/message").await, [email]);
    }
    let text = "@no1@example.com and again @no1@example.com";
    let posted = board.posted(&admin, "notes", text).await;
    let id = posted.message.id;
    let response = edit_text(&board, &admin, &id, "@no2@example.com").await;
    assert!(mentioned(response, "").await.is_empty());
    let body = json!({ "channel": "notes", "text": "@no3@example.com" });
    let response = board
        .post_json(&admin, "/v1/boards/general/tasks", body)
        .send()
        .await
        .unwrap();
    assert!(mentioned(response, "/task").await.is_empty());
    let logged = || {
        operator::security_log(&board.data_dir(), None)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.kind == log_kinds::RATE_LIMITED)
            .count()
    };
    assert_eq!(logged(), 0);

    let text = "@ada@example.com @worker";
    for _ in 0..2 {
        let response = board.post(&admin, "notes", text).await;
        assert_eq!(mentioned(response, "/message").await, ["worker"]);
    }
    assert_eq!(logged(), 1);
    let response = edit_text(&board, &admin, &id, text).await;
    assert_eq!(mentioned(response, "").await, ["worker"]);
    let batch = json!({ "channel": "notes", "tasks": [{ "text": text }] });
    let response = board
        .post_json(&admin, "/v1/boards/general/tasks/batch", batch)
        .send()
        .await
        .unwrap();
    assert_eq!(mentioned(response, "/tasks/0").await, ["worker"]);
    let response = explain_for(&board, &admin, email).await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = explain_for(&board, &admin, "nobody").await;
    error_of(response, StatusCode::NOT_FOUND, codes::NOT_FOUND).await;
    assert_eq!(logged(), 1);
}

#[tokio::test]
async fn a_batch_with_many_mentioned_addresses_still_resolves_its_assignees() {
    let board = few_names(3).await;
    let admin = board.enrol("admin").await;
    board.enrol("worker").await;
    board.grant("*", "admin", "all");
    let brief: String = (0..31).map(|n| format!("@no{n}@example.com ")).collect();
    let batch = json!({
        "channel": "notes",
        "tasks": [{ "text": brief }, { "text": "a task", "for": "@worker" }],
    });
    let response = board
        .post_json(&admin, "/v1/boards/general/tasks/batch", batch)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    for _ in 0..3 {
        let response = board.add_grant(&admin, "a", "nobody", "read").await;
        error_of(response, StatusCode::NOT_FOUND, codes::NOT_FOUND).await;
    }
}

fn timed(board: &Board, pattern: &str, who: &str, verbs: &str) -> operator::GrantInfo {
    let hour = Some(Duration::from_secs(3600));
    operator::grant(&board.data_dir(), "general", pattern, who, verbs, hour).unwrap()
}

#[tokio::test]
async fn revoking_treats_each_grant_at_a_pattern_by_its_own_end() {
    let board = Board::closed().await;
    board.grant("*", "agents", "read,post");
    board.enrol("agent-a").await;
    let kept = vec![
        board.grant("a", "agent-a", "none"),
        timed(&board, "a", "agent-a", "read,post").id,
        board.grant("b", "agent-a", "none"),
        timed(&board, "b", "agent-a", "read").id,
        timed(&board, "c", "agent-a", "read").id,
        board.grant("c", "agent-a", "post"),
    ];
    let revoked = operator::revoke_principal(&board.data_dir(), "agent-a").unwrap();
    assert!(revoked.grants.is_empty(), "{revoked:?}");
    assert_eq!(sorted(revoked.kept), sorted(kept));

    let long = board.grant("d", "agent-a", "read,export");
    let short = timed(&board, "d", "agent-a", "post,delete");
    let revoked = operator::revoke_principal(&board.data_dir(), "agent-a").unwrap();
    assert_eq!(sorted(revoked.grants), sorted(vec![long, short.id]));
    let ends: Vec<(String, Option<String>)> =
        operator::list_grants(&board.data_dir(), Some("general"))
            .unwrap()
            .into_iter()
            .filter(|grant| grant.pattern == "d")
            .map(|grant| (grant.verbs, grant.expires_at))
            .collect();
    assert_eq!(ends.len(), 2, "{ends:?}");
    assert!(ends.contains(&("read".to_owned(), None)), "{ends:?}");
    assert!(
        ends.contains(&("post".to_owned(), short.expires_at)),
        "{ends:?}"
    );
}

#[tokio::test]
async fn revoking_judges_nested_patterns_one_by_one_and_keeps_none() {
    let board = Board::closed().await;
    board.enrol("agent-a").await;
    let closed = board.grant("build/", "agent-a", "none");
    let revoked = operator::revoke_principal(&board.data_dir(), "agent-a").unwrap();
    assert_eq!((revoked.grants.len(), revoked.kept), (0, vec![closed]));

    board.grant("*", "agents", "read,post");
    let inner = board.grant("build/api", "agent-a", "read,post");
    let revoked = operator::revoke_principal(&board.data_dir(), "agent-a").unwrap();
    assert_eq!(revoked.grants, [inner]);
    assert_eq!(
        held(&board, "general"),
        ["* agents read,post", "build/ agent-a none"]
    );
    let back = board.enrol("agent-a").await;
    error_of(
        board.post(&back, "build/api", "hello").await,
        StatusCode::FORBIDDEN,
        codes::FORBIDDEN,
    )
    .await;
}

async fn history_of(board: &Board, token: &str, query: &str) -> HistoryList {
    let path = format!("/v1/boards/general/grants/history{query}");
    let response = board.get(token, &path).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

fn told(history: &HistoryList) -> Vec<String> {
    let line = |e: &openboard_api::grants::HistoryEntry| {
        let was = e.before.as_ref().map(|b| format!(" from {}", b.verbs));
        format!(
            "{} {:?} {} {} {}{}",
            e.by,
            e.action,
            e.grant.grantee,
            e.grant.pattern,
            e.grant.verbs,
            was.unwrap_or_default()
        )
    };
    history.entries.iter().map(line).collect()
}

/// Every entry, read `size` at a time.
async fn pages(board: &Board, token: &str, size: usize) -> Vec<String> {
    let mut all = Vec::new();
    let mut query = format!("?limit={size}");
    loop {
        let page = history_of(board, token, &query).await;
        all.extend(told(&page));
        let Some(cursor) = page.next_cursor else {
            return all;
        };
        assert_eq!(page.entries.len(), size, "only the last page is short");
        query = format!("?limit={size}&cursor={cursor}");
    }
}

#[tokio::test]
async fn the_history_tells_each_change_once_newest_first() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("worker").await;
    board.grant("*", "admin", "all");
    let added = board.add_grant(&admin, "build/", "worker", "read").await;
    let added: GrantChanged = added.json().await.unwrap();
    let body = json!({ "verbs": "read,post", "expires_in_secs": 3600 });
    let changed = put_grant(&board, &admin, &added.grant.id, body).await;
    let changed: GrantChanged = changed.json().await.unwrap();
    let removed = remove_if_managed(&board, &admin, &changed.grant.id, "").await;
    assert_eq!(removed.status(), StatusCode::OK);

    let history = history_of(&board, &admin, "").await;
    assert_eq!(
        told(&history),
        [
            "admin Removed worker build/ read,post",
            "admin Changed worker build/ read,post from read",
            "admin Added worker build/ read",
            "operator Added admin * all",
        ]
    );
    assert_eq!(history.next_cursor, None);
    let change = &history.entries[1];
    assert_eq!(change.grant.expires_at, changed.grant.expires_at);
    assert_eq!(change.before.as_ref().unwrap().expires_at, None);
    assert_eq!(pages(&board, &admin, 1).await, told(&history));

    // What is added while someone pages neither shifts nor repeats the rest.
    let first = history_of(&board, &admin, "?limit=2").await;
    board.grant("ops/", "worker", "read");
    let cursor = first.next_cursor.unwrap();
    let rest = history_of(&board, &admin, &format!("?cursor={cursor}")).await;
    assert_eq!(told(&rest), told(&history)[2..]);

    let path = "/v1/boards/general/grants/history";
    for query in ["?cursor=gh_", "?cursor=nonsense"] {
        let response = board.get(&admin, &format!("{path}{query}")).send().await;
        error_of(
            response.unwrap(),
            StatusCode::BAD_REQUEST,
            codes::INVALID_CURSOR,
        )
        .await;
    }
    let unknown = format!("{cursor}0");
    let response = board
        .get(&admin, &format!("{path}?cursor={unknown}"))
        .send()
        .await;
    error_of(
        response.unwrap(),
        StatusCode::BAD_REQUEST,
        codes::INVALID_CURSOR,
    )
    .await;
    let none = board.get(&admin, &format!("{path}?limit=0")).send().await;
    assert_eq!(none.unwrap().status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_history_shows_only_what_the_caller_manages_now() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let lead = board.enrol("lead").await;
    let worker = board.enrol("worker").await;
    board.grant("*", "admin", "all");
    let own = board.grant("build/", "lead", "read,post,grant.manage");
    board.grant("*", "worker", "read");
    for round in 0..3 {
        let kept = board.grant("build/api", "worker", "read");
        operator::ungrant(&board.data_dir(), &kept).unwrap();
        board.grant(&format!("docs/{round}"), "worker", "read");
    }

    let mine = told(&history_of(&board, &lead, "").await);
    assert_eq!(mine.len(), 7, "{mine:?}");
    assert!(mine.iter().all(|line| line.contains(" build/")), "{mine:?}");
    for size in [1, 3, 7] {
        assert_eq!(pages(&board, &lead, size).await, mine);
    }
    let all = history_of(&board, &lead, "?limit=7").await;
    assert_eq!(all.next_cursor, None, "nothing hidden is left to ask for");

    // Who manages nothing is answered as for the grants themselves.
    assert_eq!(history_of(&board, &worker, "").await.entries, []);
    let derived = board.minted(&admin, &["*=read"]).await.token;
    assert_eq!(history_of(&board, &derived, "").await.entries, []);
    let outsider = board.enrol("outsider").await;
    for path in [
        "/v1/boards/general/grants/history",
        "/v1/boards/nowhere/grants/history",
    ] {
        let response = board.get(&outsider, path).send().await.unwrap();
        error_of(response, StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
    }

    operator::ungrant(&board.data_dir(), &own).unwrap();
    let response = board.get(&lead, "/v1/boards/general/grants/history");
    let response = response.send().await.unwrap();
    error_of(response, StatusCode::FORBIDDEN, codes::FORBIDDEN).await;
}

#[tokio::test]
async fn entries_of_one_millisecond_keep_one_order() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("worker").await;
    board.grant("*", "admin", "all");
    for channel in ["a", "b", "c"] {
        let id = board.grant(channel, "worker", "read");
        operator::ungrant(&board.data_dir(), &id).unwrap();
    }
    let db = board.data_dir().join(openboard_server::DB_FILE_NAME);
    rusqlite::Connection::open(db)
        .unwrap()
        .execute_batch(
            "UPDATE grants SET created_ms = 1000;
             UPDATE grants SET removed_ms = 1000 WHERE removed_ms IS NOT NULL;",
        )
        .unwrap();
    let whole = told(&history_of(&board, &admin, "").await);
    assert_eq!(whole[0], "operator Removed worker c read");
    assert_eq!(whole[1], "operator Added worker c read");
    assert_eq!(whole.len(), 7);
    assert_eq!(pages(&board, &admin, 1).await, whole);
}

#[tokio::test]
async fn a_change_from_before_the_link_was_recorded_is_a_removal_and_an_addition() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("worker").await;
    board.grant("*", "admin", "all");
    let id = board.grant("build/", "worker", "read");
    let changed = put_grant(&board, &admin, &id, json!({ "verbs": "read,post" })).await;
    assert_eq!(changed.status(), StatusCode::OK);
    let db = board.data_dir().join(openboard_server::DB_FILE_NAME);
    rusqlite::Connection::open(db)
        .unwrap()
        .execute("UPDATE grants SET replaces = NULL", [])
        .unwrap();
    assert_eq!(
        told(&history_of(&board, &admin, "?limit=3").await),
        [
            "admin Added worker build/ read,post",
            "admin Removed worker build/ read",
            "operator Added worker build/ read",
        ]
    );
}

#[tokio::test]
async fn a_cursor_serves_only_who_may_see_its_entry() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    let lead = board.enrol("lead").await;
    let worker = board.enrol("worker").await;
    board.grant("*", "admin", "all");
    board.grant("build/", "lead", "read,grant.manage");
    board.grant("docs", "worker", "read");

    let elsewhere = history_of(&board, &admin, "?limit=1").await;
    let cursor = elsewhere.next_cursor.unwrap();
    let id = elsewhere.entries[0].id.clone();
    let unknown = cursor.replace(&id, "grt_0000000000000000");
    let path = "/v1/boards/general/grants/history";
    for token in [&lead, &worker] {
        let mut answers = Vec::new();
        for cursor in [&cursor, &unknown] {
            let response = board.get(token, &format!("{path}?cursor={cursor}")).send();
            let response = response.await.unwrap();
            let error = error_of(response, StatusCode::BAD_REQUEST, codes::INVALID_CURSOR).await;
            assert_eq!(
                error.error.next.as_deref(),
                Some("read the history again without a cursor")
            );
            answers.push(error.error.message);
        }
        assert_eq!(answers[0], answers[1]);
    }
}

#[tokio::test]
async fn the_history_tells_what_a_revocation_did_to_the_grants() {
    let board = Board::closed().await;
    let admin = board.enrol("admin").await;
    board.enrol("agent-a").await;
    board.grant("*", "admin", "all");
    board.grant("*", "agents", "read,post");
    board.grant("*", "agent-a", "all");
    board.grant("build/", "agent-a", "read,react");
    operator::revoke_principal(&board.data_dir(), "agent-a").unwrap();
    let history = told(&history_of(&board, &admin, "?limit=2").await);
    let mut history: Vec<&str> = history.iter().map(String::as_str).collect();
    history.sort_unstable();
    assert_eq!(
        history,
        [
            "operator Changed agent-a build/ read from read,react",
            "operator Removed agent-a * all",
        ]
    );
}
