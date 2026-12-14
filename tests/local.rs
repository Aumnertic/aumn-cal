use aumn_cal::{
    auth::Tokens,
    config::Config,
    db::{self, Db},
    server::{self, App},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::{
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tower::ServiceExt;

fn options() -> Config {
    Config {
        tokens: Tokens {
            human: Some("human-test".into()),
            agent: Some("agent-test".into()),
            ics: Some("feed-test".into()),
        },
        mcp_origins: vec!["https://cal.example.test".into()],
        ..Config::default()
    }
}

fn server() -> (Db, Router) {
    let db = Db::open(":memory:".as_ref()).unwrap();
    let (app, worker) = App::new(db.clone(), options()).unwrap();
    assert!(worker.is_none());
    (db, server::router(app))
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    input: Value,
) -> (StatusCode, Vec<u8>) {
    send_keyed(app, method, path, token, input, None).await
}

async fn send_keyed(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    input: Value,
    key: Option<&str>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    if let Some(key) = key {
        builder = builder.header("idempotency-key", key);
    }
    let request = builder.body(Body::from(input.to_string())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    (
        response.status(),
        to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
}

async fn json_at(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    data: Value,
    status: u16,
) -> Value {
    let (got, reply) = send(app, method, path, token, data).await;
    assert_eq!(
        got,
        status,
        "{method} {path}: {}",
        String::from_utf8_lossy(&reply)
    );
    serde_json::from_slice(&reply).unwrap()
}

fn outbox(db: &Db) -> i64 {
    db.read(|conn| Ok(conn.query_row("SELECT count(*) FROM sync_outbox", [], |row| row.get(0))?))
        .unwrap()
}

async fn event_stream(
    app: &Router,
    path: &str,
    token: Option<&str>,
    last: Option<i64>,
) -> axum::response::Response {
    let mut request = Request::builder().uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if let Some(last) = last {
        request = request.header("last-event-id", last.to_string());
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn next_cursor(stream: &mut Body) -> i64 {
    let frame = tokio::time::timeout(Duration::from_secs(2), stream.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    let event = std::str::from_utf8(&frame).unwrap();
    assert!(event.contains("event: change\n"), "{event}");
    let id: i64 = event
        .lines()
        .find_map(|line| line.strip_prefix("id: "))
        .unwrap()
        .parse()
        .unwrap();
    let data: Value = serde_json::from_str(
        event
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(data["cursor_ms"], id);
    id
}

#[tokio::test]
async fn sse_reports_committed_changes_and_resumes_from_a_previous_cursor() {
    let (db, app) = server();
    let path = "/v1/sync/stream";
    assert_eq!(
        event_stream(&app, path, None, None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        event_stream(&app, path, Some("human-test"), Some(-1))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let first = event_stream(&app, path, Some("human-test"), None).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()["content-type"], "text/event-stream");
    let mut first = first.into_body();
    let initial = next_cursor(&mut first).await;
    assert_eq!(initial, 0);
    let mut second = event_stream(&app, path, Some("agent-test"), Some(initial))
        .await
        .into_body();

    let rolled_back: aumn_cal::error::Result<()> = db.write(|tx| {
        db::change_time(tx)?;
        Err(aumn_cal::error::Error::conflict("rollback"))
    });
    assert!(rolled_back.is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), second.frame())
            .await
            .is_err()
    );
    let item = json_at(
        &app,
        "POST",
        "/v1/todos",
        "agent-test",
        json!({"title":"first change"}),
        201,
    )
    .await;
    let visible = next_cursor(&mut first).await;
    assert_eq!(visible, item["updated_at_ms"]);
    assert_eq!(next_cursor(&mut second).await, visible);
    drop(first);
    drop(second);

    let newer = json_at(
        &app,
        "PATCH",
        &format!("/v1/todos/{}", item["id"].as_str().unwrap()),
        "human-test",
        json!({"version":1,"title":"while disconnected"}),
        200,
    )
    .await;
    let mut resumed = event_stream(&app, path, Some("human-test"), Some(visible))
        .await
        .into_body();
    let resumed_cursor = next_cursor(&mut resumed).await;
    assert_eq!(resumed_cursor, newer["updated_at_ms"]);
    let delta = json_at(
        &app,
        "GET",
        &format!("/v1/sync?updated_since_ms={visible}"),
        "human-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(delta["cursor_ms"], resumed_cursor);
    assert_eq!(delta["todos"][0], newer);
    let mut from_query = event_stream(
        &app,
        &format!("{path}?updated_since_ms={visible}"),
        Some("human-test"),
        None,
    )
    .await
    .into_body();
    assert_eq!(next_cursor(&mut from_query).await, resumed_cursor);
}

#[tokio::test]
async fn event_proposal_uses_reviewed_patch_and_restore_rejects_stale_versions() {
    let (db, app) = server();
    let start = db::now_ms() + 60_000;
    let input = json!({"title":"proposal","start_at_ms": start,"end_at_ms":start + 3_600_000,
        "description":"before","source_ref":"aumn-hub:7","external_id":"hub:7","reminders":[5]});
    let first = json_at(
        &app,
        "POST",
        "/v1/events/proposals",
        "agent-test",
        input.clone(),
        201,
    )
    .await;
    let id = first["id"].as_str().unwrap();
    assert_eq!(first["source"], "agent");
    assert_eq!(first["source_ref"], "aumn-hub:7");
    assert_eq!(first["status"], "tentative");
    assert_eq!(outbox(&db), 0);
    let repeat = json_at(
        &app,
        "POST",
        "/v1/events/proposals",
        "agent-test",
        input,
        201,
    )
    .await;
    assert_eq!(first, repeat);
    let agenda_path = format!(
        "/v1/agenda?from_ms={}&to_ms={}&include_todos=1",
        start - 1,
        start + 5_000_000
    );
    let agenda = json_at(&app, "GET", &agenda_path, "agent-test", Value::Null, 200).await;
    assert_eq!(agenda["events"], json!([]));
    let (_, feed) = send(&app, "GET", "/ics/feed-test/calendar.ics", "", Value::Null).await;
    assert!(!String::from_utf8(feed).unwrap().contains("proposal"));

    let confirmed = json_at(
        &app,
        "POST",
        &format!("/v1/events/{id}/confirm"),
        "agent-test",
        json!({"version":1,"patch":{"title":"exact preview","description":"after"}}),
        200,
    )
    .await;
    assert_eq!(confirmed["title"], "exact preview");
    assert_eq!(confirmed["version"], 2);
    assert_eq!(outbox(&db), 1);
    let stale = json_at(
        &app,
        "PATCH",
        &format!("/v1/events/{id}"),
        "agent-test",
        json!({"version":1,"title":"stale"}),
        409,
    )
    .await;
    assert_eq!(stale["error"]["current_version"], 2);
    json_at(
        &app,
        "POST",
        &format!("/v1/events/{id}/restore"),
        "agent-test",
        json!({"version":1}),
        409,
    )
    .await;
    let restored = json_at(
        &app,
        "POST",
        &format!("/v1/events/{id}/restore"),
        "agent-test",
        json!({"version":2}),
        200,
    )
    .await;
    assert_eq!(restored["status"], "tentative");
    assert_eq!(restored["title"], "proposal");
    assert_eq!(restored["description"], "before");
    assert_eq!(restored["version"], 3);
    assert_eq!(
        db.read(|conn| Ok(
            conn.query_row("SELECT op FROM sync_outbox", [], |r| r.get::<_, String>(0))?
        ))
        .unwrap(),
        "delete"
    );

    let cursor = json_at(
        &app,
        "GET",
        "/v1/sync?updated_since_ms=0",
        "agent-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(cursor["events"][0]["id"], id);
    let empty = json_at(
        &app,
        "GET",
        &format!("/v1/sync?updated_since_ms={}", cursor["cursor_ms"]),
        "agent-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(empty["events"], json!([]));
}

#[tokio::test]
async fn keyed_event_mutations_replay_once_across_concurrent_requests_and_a_restart() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("cal.db");
    let open = || {
        let db = Db::open(&database).unwrap();
        let (app, _) = App::new(db.clone(), options()).unwrap();
        (db, server::router(app))
    };
    let (db, app) = open();
    let start = db::now_ms() + 60_000;
    let event = json_at(
        &app,
        "POST",
        "/v1/events",
        "agent-test",
        json!({"title":"original","start_at_ms":start,"end_at_ms":start+60_000}),
        201,
    )
    .await;
    let path = format!("/v1/events/{}", event["id"].as_str().unwrap());
    let patch = json!({"version":1,"title":"preview"});
    let (first, second) = tokio::join!(
        send_keyed(
            &app,
            "PATCH",
            &path,
            "agent-test",
            patch.clone(),
            Some("edit-1")
        ),
        send_keyed(
            &app,
            "PATCH",
            &path,
            "agent-test",
            patch.clone(),
            Some("edit-1")
        )
    );
    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(first, second);
    let edited: Value = serde_json::from_slice(&first.1).unwrap();
    assert_eq!(edited["version"], 2);
    let restore = format!("{path}/restore");
    let restored = send_keyed(
        &app,
        "POST",
        &restore,
        "agent-test",
        json!({"version":2}),
        Some("undo-2"),
    )
    .await;
    assert_eq!(restored.0, StatusCode::OK);
    let later = json_at(
        &app,
        "PATCH",
        &path,
        "human-test",
        json!({"version":3,"title":"newer edit"}),
        200,
    )
    .await;
    assert_eq!(later["version"], 4);
    drop(app);
    drop(db);

    let (db, app) = open();
    assert_eq!(
        send_keyed(&app, "PATCH", &path, "agent-test", patch, Some("edit-1")).await,
        first
    );
    assert_eq!(
        send_keyed(
            &app,
            "POST",
            &restore,
            "agent-test",
            json!({"version":2}),
            Some("undo-2")
        )
        .await,
        restored
    );
    assert_eq!(
        send_keyed(
            &app,
            "PATCH",
            &path,
            "agent-test",
            json!({"version":4,"title":"different"}),
            Some("edit-1")
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let stale = json_at(
        &app,
        "POST",
        &restore,
        "agent-test",
        json!({"version":2}),
        409,
    )
    .await;
    assert_eq!(stale["error"]["current_version"], 4);
    assert_eq!(
        json_at(&app, "GET", &path, "agent-test", Value::Null, 200).await,
        later
    );
    let writes = db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT (SELECT count(*) FROM calendar_event_revisions),
                (SELECT max(id) FROM sync_outbox),
                (SELECT count(*) FROM calendar_mutation_receipts)",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )?)
        })
        .unwrap();
    assert_eq!(writes, (4, 4, 2));
}

#[tokio::test]
async fn upgrading_v1_preserves_detached_occurrences_and_publishes_them_to_existing_cursors() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("cal.db");
    let legacy = rusqlite::Connection::open(&database).unwrap();
    legacy
        .execute_batch(include_str!("../migrations/0001_init.sql"))
        .unwrap();
    legacy
        .execute_batch(
            "PRAGMA user_version=1;
         INSERT INTO calendar_events(id,ics_uid,source,external_id,title,start_at_ms,end_at_ms,
             rrule,status,created_by,created_at_ms,updated_at_ms) VALUES
             ('parent','p@test','google_cal','7:primaryseries','series',10,20,
              'FREQ=DAILY;COUNT=2','cancelled','sync:google_cal',1,80),
             ('child','c@test','google_cal','7:primaryinstance','moved instance',40,50,
              NULL,'confirmed','sync:google_cal',1,59);
         INSERT INTO sync_bindings(local_kind,local_id,provider,remote_container,remote_id,
             last_local_version,updated_at_ms)
             VALUES ('event','child','google_cal','primary','instance',1,59);
         INSERT INTO sync_occurrence_overrides VALUES ('primary','instance','series',29,'child');
         UPDATE change_clock SET at_ms=80;",
        )
        .unwrap();
    drop(legacy);

    let db = Db::open(&database).unwrap();
    let (app, _) = App::new(db.clone(), options()).unwrap();
    let app = server::router(app);
    let changes = json_at(
        &app,
        "GET",
        "/v1/sync?updated_since_ms=80",
        "agent-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(changes["cursor_ms"], 81);
    assert_eq!(changes["events"][0]["id"], "parent");
    assert_eq!(
        changes["recurrence_overrides"]["parent"],
        json!([{"original_at_ms":29,"event_id":"child"}])
    );
    assert_eq!(
        json_at(&app, "GET", "/v1/events", "agent-test", Value::Null, 200).await["events"],
        json!([])
    );
    assert_eq!(outbox(&db), 1);
}

#[tokio::test]
async fn todo_lifecycle_and_one_level() {
    let (db, app) = server();
    let root = json_at(
        &app,
        "POST",
        "/v1/todos/proposals",
        "agent-test",
        json!({"title":"parent"}),
        201,
    )
    .await;
    assert_eq!(outbox(&db), 0);
    let root_path = format!("/v1/todos/{}", root["id"].as_str().unwrap());
    json_at(
        &app,
        "POST",
        &format!("{root_path}/complete"),
        "human-test",
        json!({"version":1}),
        409,
    )
    .await;
    json_at(
        &app,
        "POST",
        &format!("{root_path}/confirm"),
        "human-test",
        json!({"version":1}),
        200,
    )
    .await;
    let child = json_at(
        &app,
        "POST",
        "/v1/todos",
        "human-test",
        json!({"title":"child","parent_id":root["id"],"due_date":"2027-06-11"}),
        201,
    )
    .await;
    let path = format!("/v1/todos/{}", child["id"].as_str().unwrap());
    json_at(
        &app,
        "POST",
        "/v1/todos",
        "human-test",
        json!({"title":"grandchild","parent_id":child["id"]}),
        400,
    )
    .await;
    let done = json_at(
        &app,
        "POST",
        &format!("{path}/complete"),
        "human-test",
        json!({"version":1}),
        200,
    )
    .await;
    assert_eq!(done["status"], "done");
    assert!(done["completed_at_ms"].is_i64());
    let reopened = json_at(
        &app,
        "POST",
        &format!("{path}/reopen"),
        "human-test",
        json!({"version":2}),
        200,
    )
    .await;
    assert_eq!(reopened["status"], "todo");
    assert_eq!(reopened["completed_at_ms"], Value::Null);
    json_at(
        &app,
        "POST",
        &format!("{root_path}/cancel"),
        "human-test",
        json!({"version":2}),
        200,
    )
    .await;
    let child = json_at(&app, "GET", &path, "human-test", Value::Null, 200).await;
    assert_eq!(child["parent_id"], Value::Null);
    assert_eq!(child["version"], 4);
    let todos = json_at(
        &app,
        "GET",
        "/v1/todos?status=todo",
        "human-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(todos["todos"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn free_slots_merge_busy_intervals_and_match_mcp_without_writes() {
    let (db, app) = server();
    let at = |n: i64| n * aumn_cal::time::MINUTE_MS;
    // Clipped ends, containment, adjacency, and overlap. Zero-duration
    // reminders and tentative proposals must not split the 30..90 gap.
    for (start, end) in [
        (-30, 30),
        (90, 120),
        (95, 100),
        (120, 140),
        (130, 150),
        (180, 360),
        (60, 60),
    ] {
        json_at(
            &app,
            "POST",
            "/v1/events",
            "human-test",
            json!({"title":"Busy", "start_at_ms":at(start), "end_at_ms":at(end),
                   "event_kind":if start == end { "reminder" } else { "span" }}),
            201,
        )
        .await;
    }
    json_at(
        &app,
        "POST",
        "/v1/events/proposals",
        "agent-test",
        json!({"title":"Tentative", "start_at_ms":at(35), "end_at_ms":at(80)}),
        201,
    )
    .await;
    json_at(
        &app,
        "POST",
        "/v1/todos",
        "human-test",
        json!({"title":"Todo", "due_at_ms":at(65)}),
        201,
    )
    .await;

    let cursor = || db.read(|conn| Ok(db::cursor(conn)?)).unwrap();
    let before = (cursor(), outbox(&db));
    let path = format!("/v1/free-slots?from_ms=0&to_ms={}", at(300));
    let response = json_at(&app, "GET", &path, "human-test", Value::Null, 200).await;
    assert_eq!(
        response,
        json!({
            "basis":"confirmed_calendar_events", "timezone":"Asia/Shanghai",
            "from_ms":0, "to_ms":at(300), "min_mins":30,
            "slots":[
                {"start_at_ms":at(30), "end_at_ms":at(90)},
                {"start_at_ms":at(150), "end_at_ms":at(180)}
            ]
        })
    );
    let longer = json_at(
        &app,
        "GET",
        &format!("{path}&min_mins=31"),
        "agent-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(longer["slots"], json!([response["slots"][0]]));
    let covered = format!("/v1/free-slots?from_ms={}&to_ms={}", at(90), at(150));
    let busy = json_at(&app, "GET", &covered, "agent-test", Value::Null, 200).await;
    assert_eq!(busy["slots"], json!([]));
    let mcp = json_at(
        &app,
        "POST",
        "/mcp",
        "agent-test",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"free_slots","arguments":{"from_ms":0,"to_ms":at(300)}
        }}),
        200,
    )
    .await;
    assert_eq!(mcp["result"]["structuredContent"], response);
    assert_eq!((cursor(), outbox(&db)), before);
}

#[tokio::test]
async fn free_slots_use_the_actual_civil_boundaries_of_recurring_all_day_events() {
    use aumn_cal::time;
    let (_, app) = server();
    let zone = time::zone("America/New_York").unwrap();
    let at = |text| time::parse_in(text, &zone).unwrap();
    let from = at("2027-03-12 23:00");
    let to = at("2027-03-15 02:00");
    // March 14 is a 23-hour day. The third occurrence is explicitly excluded.
    json_at(
        &app,
        "POST",
        "/v1/events",
        "human-test",
        json!({
            "title":"Away", "all_day":true, "timezone":"America/New_York",
            "start_date":"2027-03-13", "end_date":"2027-03-14",
            "rrule":"RRULE:FREQ=DAILY;COUNT=3\nEXDATE;VALUE=DATE:20270315"
        }),
        201,
    )
    .await;
    let path = format!("/v1/free-slots?from_ms={from}&to_ms={to}");
    let response = json_at(&app, "GET", &path, "agent-test", Value::Null, 200).await;
    assert_eq!(
        response["slots"],
        json!([
            {"start_at_ms":from,"end_at_ms":at("2027-03-13 00:00")},
            {"start_at_ms":at("2027-03-15 00:00"),"end_at_ms":to}
        ])
    );
}

#[tokio::test]
async fn free_slots_require_a_valid_bounded_window_and_minimum() {
    let (_, app) = server();
    for query in [
        "from_ms=0",
        "from_ms=0&to_ms=0",
        "from_ms=0&to_ms=31708800000",
        "from_ms=0&to_ms=60000&min_mins=0",
        "from_ms=0&to_ms=60000&min_mins=1441",
    ] {
        let path = format!("/v1/free-slots?{query}");
        json_at(&app, "GET", &path, "human-test", Value::Null, 400).await;
    }
    let path = "/v1/free-slots?from_ms=0&to_ms=60000&min_mins=1";
    let empty = json_at(&app, "GET", path, "human-test", Value::Null, 200).await;
    assert_eq!(empty["slots"], json!([{"start_at_ms":0,"end_at_ms":60000}]));
    let too_short = "/v1/free-slots?from_ms=0&to_ms=59999&min_mins=1";
    let short = json_at(&app, "GET", too_short, "agent-test", Value::Null, 200).await;
    assert_eq!(short["slots"], json!([]));
    assert_eq!(
        send(&app, "GET", path, "feed-test", Value::Null).await.0,
        403
    );
}

#[tokio::test]
async fn recurring_window_and_reminder_use_civil_time_and_exclude_start_boundary() {
    use aumn_cal::{time, views};
    let (db, app) = server();
    let zone = time::zone("America/New_York").unwrap();
    let instant = |text| time::parse_in(text, &zone).unwrap();
    let start = instant("2027-03-07 09:00");
    let next = instant("2027-03-14 09:00");
    assert_eq!(next - start, 7 * time::DAY_MS - 60 * time::MINUTE_MS);
    json_at(
        &app,
        "POST",
        "/v1/events",
        "human-test",
        json!({
            "title":"Weekly","start_at_ms":start,"end_at_ms":start + 60 * time::MINUTE_MS,
            "timezone":"America/New_York","rrule":"FREQ=WEEKLY;COUNT=3","reminders":[15,0]
        }),
        201,
    )
    .await;
    let reminders = views::reminders(
        &db,
        views::ReminderQuery {
            within_mins: Some(20),
        },
        "America/New_York",
        next - 16 * time::MINUTE_MS,
    )
    .unwrap();
    assert_eq!(reminders.len(), 2);
    assert_eq!(reminders[0].start_at_ms, next);
    assert_eq!(reminders[0].trigger_at_ms, next - 15 * time::MINUTE_MS);
    let until = instant("2027-03-21 09:00");
    let data = json_at(
        &app,
        "GET",
        &format!("/v1/agenda?from_ms={next}&to_ms={until}&include_todos=0"),
        "human-test",
        Value::Null,
        200,
    )
    .await;
    let occurrences = data["events"].as_array().unwrap();
    assert_eq!(occurrences.len(), 1);
    assert_eq!(occurrences[0]["start_at_ms"], next);
}

#[tokio::test]
async fn ics_roundtrip_scopes_and_idempotency() {
    let (_, app) = server();
    let ics = concat!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:renewal@example\r\n",
        "DTSTAMP:20261105T000000Z\r\nDTSTART;VALUE=DATE:20270613\r\nDTEND;VALUE=DATE:20270614\r\n",
        "SUMMARY:域名续费\\,\r\n  测试\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\n",
        "TRIGGER:-P13DT15H\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let data = json!({"ics":ics,"source":"infra_renewal"});
    json_at(
        &app,
        "POST",
        "/v1/import/ics",
        "agent-test",
        data.clone(),
        403,
    )
    .await;
    let first = json_at(
        &app,
        "POST",
        "/v1/import/ics",
        "human-test",
        data.clone(),
        200,
    )
    .await;
    assert_eq!(first["created"], 1);
    let next = json_at(&app, "POST", "/v1/import/ics", "human-test", data, 200).await;
    assert_eq!(next["unchanged"], 1);
    let (status, bytes) = send(&app, "GET", "/ics/feed-test/calendar.ics", "", Value::Null).await;
    assert_eq!(status, 200);
    let feed = String::from_utf8(bytes).unwrap();
    assert!(feed.contains("DTEND;VALUE=DATE:20270614\r\n"));
    assert!(feed.contains("TRIGGER:-PT19620M"));
    assert!(feed.contains("SUMMARY:域名续费\\, 测试"));
    let wrong = send(&app, "GET", "/ics/human-test/calendar.ics", "", Value::Null).await;
    assert_eq!(wrong.0, 404);
    json_at(&app, "GET", "/v1/todos", "feed-test", Value::Null, 403).await;
    json_at(&app, "GET", "/v1/todos", "", Value::Null, 401).await;
    json_at(&app, "POST", "/v1/sync", "agent-test", Value::Null, 403).await;
}

#[tokio::test]
async fn mcp_initializes_and_runs_tools_over_streamable_http() {
    let (_, app) = server();
    let init = json_at(
        &app,
        "POST",
        "/mcp",
        "human-test",
        json!({
            "jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}
        }),
        200,
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let (status, body) = send(
        &app,
        "POST",
        "/mcp",
        "human-test",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    assert_eq!(status, 202);
    assert!(body.is_empty());
    let listing = json_at(
        &app,
        "POST",
        "/mcp",
        "human-test",
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        200,
    )
    .await;
    let free_slots = listing["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "free_slots")
        .unwrap();
    assert_eq!(
        free_slots["inputSchema"]["required"],
        json!(["from_ms", "to_ms"])
    );
    assert!(
        listing["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "todo_action")
    );
    let todo = json_at(
        &app,
        "POST",
        "/mcp",
        "human-test",
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
        "params":{"name":"propose_todo","arguments":{"title":"MCP proposal"}}}),
        200,
    )
    .await;
    let todo = &todo["result"]["structuredContent"];
    assert_eq!(todo["status"], "tentative");
    let confirm = json_at(&app,"POST","/mcp","human-test",json!({"jsonrpc":"2.0","id":4,"method":"tools/call",
        "params":{"name":"todo_action","arguments":{"id":todo["id"],"version":1,"action":"confirm"}}}),200).await;
    assert_eq!(confirm["result"]["structuredContent"]["status"], "todo");
    let denied = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("authorization", "Bearer human-test")
                .header("origin", "https://attacker.invalid")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
}

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn real_cli_uses_unix_socket_and_online_backup() {
    let temp = tempfile::tempdir().unwrap();
    let socket = temp.path().join("cal.sock");
    let database = temp.path().join("cal.db");
    let config = temp.path().join("cal.toml");
    std::fs::write(
        &config,
        format!(
            "listen = \"127.0.0.1:0\"\nsocket = {:?}\ndatabase = {:?}\n",
            socket.to_str().unwrap(),
            database.to_str().unwrap()
        ),
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_aumn-cal");
    let command = || {
        let mut process = Command::new(bin);
        process
            .arg("--config")
            .arg(&config)
            .env_remove("AUMN_CAL_URL")
            .env_remove("AUMN_CAL_SOCKET")
            .env("AUMN_CAL_HUMAN_TOKEN", "human-test")
            .env("AUMN_CAL_TOKEN", "human-test");
        process
    };
    let _server = Guard(
        command()
            .arg("serve")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(Instant::now() <= deadline, "UDS did not appear");
        std::thread::sleep(Duration::from_millis(10));
    }
    let read = |args: &[&str]| {
        let output = command().args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let proposal = read(&[
        "propose",
        "--kind",
        "todo",
        "--title",
        "CLI activity",
        "--due",
        "2027-04-12",
        "--json",
    ]);
    let id = proposal["id"].as_str().unwrap();
    let confirmed = read(&["confirm", id, "--json"]);
    assert_eq!(confirmed["status"], "todo");
    let today = read(&["agenda", "--today", "--json"]);
    assert_eq!(today["todos"][0]["title"], "CLI activity");
    let backup = temp.path().join("snapshot.db");
    let output = command().arg("backup").arg(&backup).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let conn = rusqlite::Connection::open(backup).unwrap();
    assert_eq!(
        conn.query_row("SELECT title FROM todos WHERE id=?1", [id], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "CLI activity"
    );
}

#[tokio::test]
async fn timed_ics_import_and_floating_recurrence_export() {
    use aumn_cal::{time, views};
    let (db, app) = server();
    let input = concat!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:utc@example\r\n",
        "DTSTART:20270307T140000Z\r\nDTEND:20270307T150000Z\r\nSUMMARY:UTC class\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:tz@example\r\n",
        "DTSTART;TZID=America/New_York:20270307T090000\r\nDURATION:PT1H\r\n",
        "RRULE:FREQ=WEEKLY;COUNT=3\r\nEXDATE;TZID=America/New_York:20270321T090000\r\n",
        "SUMMARY:Civil class\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let imported = json_at(
        &app,
        "POST",
        "/v1/import/ics",
        "human-test",
        json!({"ics":input}),
        200,
    )
    .await;
    assert_eq!(imported["created"], 2);
    let timezone = time::zone("America/New_York").unwrap();
    let start = time::parse_in("2027-03-07 09:00", &timezone).unwrap();
    let until = time::parse_in("2027-03-28 09:00", &timezone).unwrap();
    let agenda = views::agenda(
        &db,
        views::AgendaQuery {
            from_ms: Some(start),
            to_ms: Some(until),
            include_todos: false,
        },
        "America/New_York",
    )
    .unwrap();
    assert_eq!(agenda.events.len(), 3);
    assert_eq!(agenda.events[0].event.fields.start(), start);
    let export = aumn_cal::ics::export(&db).unwrap();
    assert!(export.contains("BEGIN:VTIMEZONE\r\nTZID:America/New_York"));
    assert!(export.contains("DTSTART;TZID=America/New_York:20270307T090000"));
    assert!(export.contains("DTSTART:20270307T140000Z"));
    assert!(export.lines().all(|line| line.len() <= 75));
}

#[tokio::test]
async fn todos_must_use_a_configured_list() {
    let (db, app) = server();
    let (status, body) = send(
        &app,
        "POST",
        "/v1/todos",
        "agent-test",
        json!({"title":"stray","list_slug":"todo"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("unknown list_slug") && body.contains("inbox"),
        "{body}"
    );
    assert_eq!(outbox(&db), 0);

    let todo = json_at(
        &app,
        "POST",
        "/v1/todos",
        "agent-test",
        json!({"title":"kept"}),
        201,
    )
    .await;
    let path = format!("/v1/todos/{}", todo["id"].as_str().unwrap());
    json_at(
        &app,
        "PATCH",
        &path,
        "agent-test",
        json!({"version":1,"list_slug":"todo"}),
        400,
    )
    .await;

    // Rows written before the check stay editable as long as they do not move.
    db.write(|tx| {
        tx.execute(
            "INSERT INTO todos(id,list_slug,source,title,notes,status,priority,version,created_at_ms,updated_at_ms)
             VALUES ('legacy','todo','agent','legacy','','todo',2,1,1,1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let renamed = json_at(
        &app,
        "PATCH",
        "/v1/todos/legacy",
        "human-test",
        json!({"version":1,"title":"legacy renamed"}),
        200,
    )
    .await;
    assert_eq!(renamed["list_slug"], "todo");
}
