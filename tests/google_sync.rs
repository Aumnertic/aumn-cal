use aumn_cal::{
    auth::Tokens,
    config::{self, Config, Google},
    db::{self, Db},
    server::{self, App},
    sync::oauth::OAuth,
    time,
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    os::unix::fs::PermissionsExt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};
use url::Url;

#[derive(Default)]
struct GoogleState {
    calendar: BTreeMap<String, Value>,
    tasks: BTreeMap<String, Value>,
    task_containers: HashMap<String, String>,
    calendar_delta: Option<Value>,
    event_queries: Vec<HashMap<String, String>>,
    task_queries: Vec<HashMap<String, String>>,
    watch: Option<Value>,
    watch_count: usize,
    watch_stops: usize,
    event_writes: usize,
    task_writes: usize,
    task_inserts: usize,
    version: usize,
    stale_cursor: bool,
    lose_task_reply: bool,
    token_requests: usize,
    refreshed_with: Vec<String>,
    oauth_code: Option<(String, String)>,
    pause_task_poll: Option<Arc<HeldRequest>>,
    pause_task_insert: Option<Arc<HeldRequest>>,
    pause_task_delete: Option<Arc<HeldRequest>>,
    reject_task_insert: Option<String>,
    reject_task_delete: bool,
    holidays: BTreeMap<String, Value>,
    holiday_writes: usize,
}

type Fake = Arc<Mutex<GoogleState>>;

#[derive(Default)]
struct HeldRequest {
    entered: AtomicBool,
    release: Notify,
}

impl HeldRequest {
    async fn hold(&self) {
        self.entered.store(true, Ordering::Release);
        self.release.notified().await;
    }
}

async fn google(State(fake): State<Fake>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path();
    let query: HashMap<String, String> =
        serde_urlencoded::from_str(parts.uri.query().unwrap_or("")).unwrap();
    let body = to_bytes(body, 64 * 1024).await.unwrap();
    let data: Value = serde_json::from_slice(&body).unwrap_or_default();
    let task_container = path
        .strip_prefix("/tasks/lists/")
        .and_then(|rest| rest.split_once('/').map(|(container, _)| container));
    if task_container.is_some() {
        let held = {
            let mut state = fake.lock().unwrap();
            match parts.method {
                Method::GET if path.ends_with("/tasks") => state.pause_task_poll.take(),
                Method::POST if path.ends_with("/tasks") => state.pause_task_insert.take(),
                Method::DELETE => state.pause_task_delete.take(),
                _ => None,
            }
        };
        if let Some(held) = held {
            held.hold().await;
        }
    }
    let mut state = fake.lock().unwrap();
    if path == "/token" {
        let form: HashMap<String, String> = serde_urlencoded::from_bytes(&body).unwrap();
        state.token_requests += 1;
        match form["grant_type"].as_str() {
            "refresh_token" => state.refreshed_with.push(form["refresh_token"].clone()),
            "authorization_code" => {
                use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
                use sha2::{Digest, Sha256};
                let (redirect, challenge) = state.oauth_code.take().unwrap();
                assert_eq!(form["code"], "loopback-code");
                assert_eq!(form["redirect_uri"], redirect);
                assert_eq!(
                    URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),
                    challenge
                );
            }
            other => panic!("unexpected grant {other}"),
        }
        return Json(json!({"access_token":"access","refresh_token":"rotated", "expires_in":3600}))
            .into_response();
    }
    assert_eq!(parts.headers["authorization"], "Bearer access");
    let method = parts.method;
    if path.ends_with("/watch") {
        state.watch = Some(data.clone());
        state.watch_count += 1;
        return Json(json!({"id":data["id"],"resourceId":"resource","expiration":(db::now_ms() + 7*time::DAY_MS).to_string()})).into_response();
    }
    if path.ends_with("/channels/stop") {
        state.watch_stops += 1;
        return StatusCode::NO_CONTENT.into_response();
    }
    if path.contains("holiday") {
        // A public read-only calendar: listing works, every write is refused.
        if method == Method::GET && path.ends_with("/events") {
            assert_eq!(query["showDeleted"], "true");
            return Json(json!({
                "items":state.holidays.values().collect::<Vec<_>>(),
                "nextSyncToken":"holiday-next","timeZone":"America/New_York",
            }))
            .into_response();
        }
        state.holiday_writes += 1;
        return StatusCode::FORBIDDEN.into_response();
    }
    let is_cal = path.starts_with("/calendar/");
    if method == Method::GET && path.ends_with("/events") {
        state.event_queries.push(query.clone());
        if state.stale_cursor && query.contains_key("syncToken") {
            state.stale_cursor = false;
            return StatusCode::GONE.into_response();
        }
        assert_eq!(query["showDeleted"], "true");
        assert_eq!(query["singleEvents"], "false");
        // Exercise page tokens in both incremental and full sync.
        if !query.contains_key("pageToken") {
            return Json(json!({"items":[],"timeZone":"Asia/Shanghai","nextPageToken":"events-2"}))
                .into_response();
        }
        assert_eq!(query["pageToken"], "events-2");
        if let Some(delta) = &state.calendar_delta
            && let Some(cursor) = query.get("syncToken")
        {
            let items = if cursor == "next" {
                vec![delta]
            } else {
                vec![]
            };
            return Json(json!({"items":items,"nextSyncToken":"after-phone-edit","timeZone":"Asia/Shanghai"})).into_response();
        }
        return Json(json!({"items":state.calendar.values().collect::<Vec<_>>(),"nextSyncToken":"next","timeZone":"Asia/Shanghai"})).into_response();
    }
    if method == Method::GET && path.ends_with("/tasks") {
        state.task_queries.push(query.clone());
        for flag in ["showCompleted", "showHidden", "showDeleted"] {
            assert_eq!(query[flag], "true");
        }
        if !query.contains_key("pageToken") {
            return Json(json!({"items":[],"nextPageToken":"tasks-2"})).into_response();
        }
        assert_eq!(query["pageToken"], "tasks-2");
        let tasks: Vec<_> = state
            .tasks
            .iter()
            .filter(|(id, _)| {
                let container = state
                    .task_containers
                    .get(*id)
                    .map_or("@default", String::as_str);
                task_container == Some(container)
            })
            .map(|(_, task)| task)
            .collect();
        return Json(json!({"items":tasks})).into_response();
    }
    if task_container.is_some() {
        if method == Method::POST
            && path.ends_with("/tasks")
            && task_container == state.reject_task_insert.as_deref()
        {
            return StatusCode::FORBIDDEN.into_response();
        }
        if method == Method::DELETE && state.reject_task_delete {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    }
    let mut data = data;
    let id = if method == Method::POST && path.ends_with("/events") {
        data["id"].as_str().unwrap().to_owned()
    } else if method == Method::POST && path.ends_with("/tasks") {
        state.task_inserts += 1;
        format!("task-{}", state.task_inserts)
    } else if path.ends_with("/move") {
        path.rsplit('/').nth(1).unwrap().into()
    } else {
        path.rsplit('/').next().unwrap().into()
    };

    let old = if is_cal {
        state.calendar.get(&id)
    } else {
        state.tasks.get(&id).filter(|_| {
            task_container
                == Some(
                    state
                        .task_containers
                        .get(&id)
                        .map_or("@default", String::as_str),
                )
        })
    }
    .cloned();
    if method == Method::GET {
        return match old {
            Some(old) => Json(old).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    if method == Method::POST && !path.ends_with("/move") && old.is_some() {
        return StatusCode::CONFLICT.into_response();
    }
    if method != Method::POST || path.ends_with("/move") {
        let Some(old) = &old else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if old["deleted"] == true || old["status"] == "cancelled" {
            return StatusCode::GONE.into_response();
        }
        if let Some(etag) = parts.headers.get("if-match")
            && Some(etag.to_str().unwrap()) != old["etag"].as_str()
        {
            return StatusCode::PRECONDITION_FAILED.into_response();
        }
    }
    if is_cal {
        state.event_writes += 1;
    } else {
        state.task_writes += 1;
    }
    state.version += 1;
    let etag = format!("\"v{}\"", state.version);
    let mut record = if method == Method::DELETE {
        if is_cal {
            json!({"status":"cancelled"})
        } else {
            json!({"deleted":true})
        }
    } else if method == Method::PATCH {
        let mut old = old.unwrap();
        old.as_object_mut()
            .unwrap()
            .extend(std::mem::take(data.as_object_mut().unwrap()));
        old
    } else if path.ends_with("/move") {
        let mut old = old.unwrap();
        old["parent"] = json!(query.get("parent"));
        old
    } else {
        if let Some(parent) = query.get("parent") {
            data["parent"] = json!(parent);
        }
        data
    };
    record["id"] = json!(id);
    record["etag"] = json!(etag);
    if is_cal {
        state.calendar.insert(id, record.clone());
    } else {
        state
            .task_containers
            .insert(id.clone(), task_container.unwrap().to_owned());
        state.tasks.insert(id, record.clone());
    }
    if method == Method::DELETE {
        return StatusCode::NO_CONTENT.into_response();
    }
    if path.ends_with("/tasks") && std::mem::take(&mut state.lose_task_reply) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(record).into_response()
}

struct Running(JoinHandle<()>);
impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn listen(router: Router) -> (Url, Running) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (url, Running(task))
}

fn token(google: &Google, valid: bool) {
    std::fs::write(
        &google.oauth_file,
        json!({
            "access_token":"access","refresh_token":"original",
            "expires_at_ms": if valid { db::now_ms() + 3_600_000 } else { 0 },
        })
        .to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&google.oauth_file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

async fn fake_google(temp: &TempDir) -> (Google, Fake, Running) {
    let fake = Fake::default();
    let (url, server) = listen(Router::new().fallback(google).with_state(fake.clone())).await;
    let config = Google {
        enabled: true,
        oauth_file: temp.path().join("google.json"),
        calendar_api: url.join("calendar/").unwrap(),
        tasks_api: url.join("tasks/").unwrap(),
        token_url: url.join("token").unwrap(),
        client_id: Some("client".into()),
        client_secret: Some("secret".into()),
        webhook_url: Some(
            "https://cal.example.test/webhooks/google-cal"
                .parse()
                .unwrap(),
        ),
        ..Google::default()
    };
    (config, fake, server)
}

struct Service {
    pub db: Db,
    pub base: Url,
    http: reqwest::Client,
    _daemon: Running,
    _worker: Running,
}

async fn service(google: Google, db: Db) -> Service {
    let options = Config {
        google,
        tokens: Tokens {
            human: Some("human-test".into()),
            agent: Some("agent-test".into()),
            ics: Some("feed-test".into()),
        },
        ..Config::default()
    };
    let (app, worker) = App::new(db.clone(), options).unwrap();
    let (base, daemon) = listen(server::router(app)).await;
    Service {
        db,
        base,
        http: reqwest::Client::new(),
        _daemon: daemon,
        _worker: Running(worker.unwrap().spawn()),
    }
}

impl Service {
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let mut req = self
            .http
            .request(method, self.base.join(path).unwrap())
            .bearer_auth("human-test");
        if let Some(body) = body {
            req = req.json(&body);
        }
        let response = req.send().await.unwrap();
        let status = response.status();
        let data: Value = response.json().await.unwrap();
        assert!(status.is_success(), "{path}: {status}, {data}");
        data
    }

    async fn get(&self, path: &str) -> Value {
        self.call(Method::GET, path, None).await
    }

    async fn post(&self, path: &str, input: Value) -> Value {
        self.call(Method::POST, path, Some(input)).await
    }

    async fn webhook(&self, watch: &Value, valid: bool) -> StatusCode {
        self.http
            .post(self.base.join("webhooks/google-cal").unwrap())
            .header("X-Goog-Channel-ID", watch["id"].as_str().unwrap())
            .header(
                "X-Goog-Channel-Token",
                if valid {
                    watch["token"].as_str().unwrap()
                } else {
                    "invalid"
                },
            )
            .header("X-Goog-Resource-ID", "resource")
            .header("X-Goog-Resource-State", "exists")
            .send()
            .await
            .unwrap()
            .status()
    }

    fn pending(&self) -> i64 {
        self.db
            .read(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM sync_outbox", [], |row| row.get(0))?)
            })
            .unwrap()
    }

    fn retrying(&self) -> bool {
        self.db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sync_outbox WHERE attempts>0)",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap()
    }

    fn calendar_cursor(&self) -> Option<String> {
        self.db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT max(sync_cursor) FROM sync_channels WHERE provider='google_cal'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap()
    }
}

async fn wait_for(mut check: impl FnMut() -> bool, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !check() {
        assert!(
            Instant::now() < deadline,
            "synchronization did not reach the expected state in {timeout:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn event_options() -> Value {
    let start = db::now_ms() + 60_000;
    json!({"title":"Calendar proposal","start_at_ms":start,"end_at_ms":start + 3_600_000, "reminders":[5]})
}

#[tokio::test]
async fn echoes_remain_local_and_google_changes_flow_down_after_debounced_webhook() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;
    wait_for(
        || fake.lock().unwrap().task_queries.len() >= 2,
        Duration::from_secs(2),
    )
    .await;

    let plan = local.post("v1/events/proposals", event_options()).await;
    let plan_id = plan["id"].as_str().unwrap();
    let todo = local
        .post(
            "v1/todos/proposals",
            json!({"title":"date only","notes":"check me","due_date":"2027-02-07"}),
        )
        .await;
    let todo_id = todo["id"].as_str().unwrap();
    local.post("v1/sync", json!({})).await;
    assert_eq!(local.pending(), 0);
    {
        let state = fake.lock().unwrap();
        assert!(state.calendar.is_empty());
        assert!(state.tasks.is_empty());
    }

    let start_wait = Instant::now();
    local
        .post(
            &format!("v1/events/{plan_id}/confirm"),
            json!({"version":1}),
        )
        .await;
    local
        .post(&format!("v1/todos/{todo_id}/confirm"), json!({"version":1}))
        .await;
    let at = db::now_ms() + 120_000;
    let exact = local
        .post("v1/todos", json!({"title":"precise","due_at_ms":at}))
        .await;
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;
    assert!(start_wait.elapsed() < Duration::from_secs(3));

    let (watch, event_remote, task_remote, queries_before, writes) = {
        let state = fake.lock().unwrap();
        assert_eq!(state.calendar.len(), 2);
        assert_eq!(state.tasks.len(), 1);
        let precise = state
            .calendar
            .values()
            .find(|event| event["extendedProperties"]["private"]["aumn_kind"] == "todo")
            .unwrap();
        assert_eq!(precise["start"]["dateTime"], time::text(at).unwrap());
        assert_eq!(
            precise["extendedProperties"]["private"]["aumn_id"],
            exact["id"]
        );
        let (id, record) = state
            .calendar
            .iter()
            .find(|(_, event)| event["summary"] == "Calendar proposal")
            .unwrap();
        assert_eq!(record["extendedProperties"]["private"]["aumn_ver"], "2");
        let (task, task_record) = state.tasks.iter().next().unwrap();
        assert_eq!(task_record["due"], "2027-02-07T00:00:00.000Z");
        (
            state.watch.clone().unwrap(),
            id.clone(),
            task.clone(),
            state.event_queries.len(),
            (state.event_writes, state.task_writes),
        )
    };
    assert_eq!(local.webhook(&watch, false).await, StatusCode::UNAUTHORIZED);
    assert_eq!(local.webhook(&watch, true).await, StatusCode::NO_CONTENT);
    assert_eq!(local.webhook(&watch, true).await, StatusCode::NO_CONTENT);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(fake.lock().unwrap().event_queries.len(), queries_before);

    let new_start = at + 120_000;
    {
        let mut state = fake.lock().unwrap();
        let event = state.calendar.get_mut(&event_remote).unwrap();
        event["start"]["dateTime"] = json!(time::text(new_start).unwrap());
        event["end"]["dateTime"] = json!(time::text(new_start + 3_600_000).unwrap());
        event["etag"] = json!("\"phone-event\"");
        let task = state.tasks.get_mut(&task_remote).unwrap();
        task["status"] = json!("completed");
        task["completed"] = json!(time::text(db::now_ms()).unwrap());
        task["due"] = json!("2027-02-08T00:00:00.000Z");
        task["etag"] = json!("\"phone-task\"");
    }
    wait_for(
        || {
            local
                .db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT start_at_ms FROM calendar_events WHERE id=?1",
                        [plan_id],
                        |r| r.get::<_, i64>(0),
                    )?)
                })
                .unwrap()
                == new_start
        },
        Duration::from_secs(3),
    )
    .await;
    let edited = local.get(&format!("v1/events/{plan_id}")).await;
    assert_eq!(fake.lock().unwrap().event_queries.len(), queries_before + 2);
    assert_eq!(edited["start_at_ms"], new_start);
    assert_eq!(edited["version"], 3);

    local.post("v1/sync", json!({})).await;
    wait_for(
        || {
            local
                .db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT status FROM todos WHERE id=?1",
                        [todo_id],
                        |row| row.get::<_, String>(0),
                    )?)
                })
                .unwrap()
                == "done"
        },
        Duration::from_secs(2),
    )
    .await;
    let completed = local.get(&format!("v1/todos/{todo_id}")).await;
    assert_eq!(completed["due_date"], "2027-02-08");
    assert_eq!(completed["notes"], "check me");
    assert_eq!(completed["version"], 3);
    let state = fake.lock().unwrap();
    assert!(
        state
            .task_queries
            .iter()
            .any(|query| query.contains_key("updatedMin"))
    );
    assert_eq!((state.event_writes, state.task_writes), writes);
    assert_eq!(local.pending(), 0);
}

#[tokio::test]
async fn stale_cursor_watch_rotation_and_daily_reconciliation() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    {
        let mut state = fake.lock().unwrap();
        state.calendar.insert(
            "phone-event".into(),
            json!({"id":"phone-event", "etag":"e1", "summary":"All day event",
            "start":{"date":"2027-04-10"}, "end":{"date":"2027-04-12"}}),
        );
        state.tasks.insert(
            "phone-task".into(),
            json!({"id":"phone-task","etag":"t1","status":"needsAction","title":"phone task"}),
        );
    }
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;
    wait_for(
        || {
            local
                .db
                .read(|conn| {
                    Ok(
                        conn.query_row("SELECT count(*) FROM sync_bindings", [], |row| {
                            row.get::<_, i64>(0)
                        })?,
                    )
                })
                .unwrap()
                == 2
        },
        Duration::from_secs(2),
    )
    .await;
    let before = local.get("v1/events").await;
    assert_eq!(before["events"][0]["start_date"], "2027-04-10");
    let id = before["events"][0]["id"].as_str().unwrap();
    local
        .db
        .write(|tx| {
            tx.execute(
                "UPDATE sync_channels SET last_full_sync_ms=0,watch_expires_ms=0",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    {
        let mut state = fake.lock().unwrap();
        state.stale_cursor = true;
        state.calendar.clear();
        state.tasks.clear();
    }
    local.post("v1/sync", json!({})).await;
    wait_for(
        || {
            let state = fake.lock().unwrap();
            state.watch_count == 2 && state.watch_stops == 1 && state.task_queries.len() >= 4
        },
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(
        local.get(&format!("v1/events/{id}")).await["status"],
        "cancelled"
    );
    wait_for(
        || {
            local
                .db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT count(*) FROM todos WHERE status='cancelled'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )?)
                })
                .unwrap()
                == 1
        },
        Duration::from_secs(2),
    )
    .await;
    let tasks = local.get("v1/todos?status=cancelled").await;
    assert_eq!(tasks["todos"][0]["title"], "phone task");
    let state = fake.lock().unwrap();
    assert!(
        state
            .event_queries
            .iter()
            .any(|query| query.contains_key("syncToken"))
    );
    assert!(
        state
            .event_queries
            .iter()
            .skip(3)
            .any(|query| !query.contains_key("syncToken"))
    );
    assert!(
        state
            .task_queries
            .iter()
            .skip(2)
            .all(|query| !query.contains_key("updatedMin"))
    );
    assert_eq!(local.pending(), 0);
}

#[tokio::test]
async fn task_create_is_recovered_across_restart_after_lost_reply() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    let db_path = temp.path().join("cal.db");
    let local = service(google.clone(), Db::open(&db_path).unwrap()).await;
    fake.lock().unwrap().lose_task_reply = true;
    let todo = local.post("v1/todos", json!({"title":"create once"})).await;
    let id = todo["id"].as_str().unwrap();
    wait_for(
        || {
            local
                .db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT coalesce(max(attempts),0) FROM sync_outbox",
                        [],
                        |row| row.get::<_, u32>(0),
                    )?)
                })
                .unwrap()
                > 0
        },
        Duration::from_secs(2),
    )
    .await;
    drop(local);
    let local = service(google, Db::open(&db_path).unwrap()).await;
    local.post("v1/sync", json!({})).await;
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;
    assert_eq!(
        local.get(&format!("v1/todos/{id}")).await["title"],
        "create once"
    );
    let state = fake.lock().unwrap();
    assert_eq!(state.task_inserts, 1);
    assert_eq!(state.tasks.len(), 1);
    assert_eq!(state.tasks.values().next().unwrap()["notes"], "");
}

#[tokio::test]
async fn concurrent_oauth_refresh_uses_rotating_token_and_private_file() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, false);
    let oauth = OAuth::new(google.clone(), config::http_client().build().unwrap());
    let (first, second) = tokio::join!(oauth.access_token(None), oauth.access_token(None));
    assert_eq!(first.unwrap(), "access");
    assert_eq!(second.unwrap(), "access");
    let saved: Value = serde_json::from_slice(&std::fs::read(&google.oauth_file).unwrap()).unwrap();
    assert_eq!(saved["refresh_token"], "rotated");
    assert_eq!(
        std::fs::metadata(&google.oauth_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let state = fake.lock().unwrap();
    assert_eq!(state.token_requests, 1);
    assert_eq!(state.refreshed_with, ["original"]);
}

#[tokio::test]
async fn oauth_login_checks_state_and_exchanges_the_pkce_code() {
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
    };
    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    let path = temp.path().join("cal.toml");
    std::fs::write(
        &path,
        format!(
            "[google]\noauth_file = {:?}\ntoken_url = {:?}\n",
            google.oauth_file.to_str().unwrap(),
            google.token_url.as_str()
        ),
    )
    .unwrap();
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_aumn-cal"))
            .arg("--config")
            .arg(path)
            .args(["auth", "login"])
            .env_remove("AUMN_CAL_PROFILE")
            .env_remove("AUMN_CAL_PROFILES_DIR")
            .env_remove("AUMN_CAL_CONFIG")
            .env("AUMN_CAL_GOOGLE_CLIENT_ID", "client")
            .env("AUMN_CAL_GOOGLE_CLIENT_SECRET", "secret")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stderr = child.0.stderr.take().unwrap();
    let read = tokio::task::spawn_blocking(move || {
        let mut lines = BufReader::new(stderr).lines();
        assert!(lines.next().unwrap().unwrap().starts_with("Open this URL"));
        Url::parse(&lines.next().unwrap().unwrap()).unwrap()
    });
    let auth = tokio::time::timeout(Duration::from_secs(4), read)
        .await
        .unwrap()
        .unwrap();
    let query: HashMap<_, _> = auth.query_pairs().into_owned().collect();
    assert_eq!(query["access_type"], "offline");
    assert_eq!(query["code_challenge_method"], "S256");
    let mut callback = Url::parse(&query["redirect_uri"]).unwrap();
    fake.lock().unwrap().oauth_code = Some((callback.to_string(), query["code_challenge"].clone()));
    callback
        .query_pairs_mut()
        .append_pair("state", "incorrect")
        .append_pair("code", "loopback-code");
    let http = reqwest::Client::new();
    assert_eq!(
        http.get(callback.clone()).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    callback.set_query(None);
    callback
        .query_pairs_mut()
        .append_pair("state", &query["state"])
        .append_pair("code", "loopback-code");
    assert_eq!(
        http.get(callback).send().await.unwrap().status(),
        StatusCode::OK
    );
    wait_for(
        || {
            child
                .0
                .try_wait()
                .unwrap()
                .is_some_and(|status| status.success())
        },
        Duration::from_secs(4),
    )
    .await;
    let file: Value = serde_json::from_slice(&std::fs::read(google.oauth_file).unwrap()).unwrap();
    assert_eq!(file["refresh_token"], "rotated");
}

fn seed_series(fake: &Fake, start: i64) -> (i64, i64) {
    let cancelled = start + time::DAY_MS;
    let moved = start + 2 * time::DAY_MS + 60 * time::MINUTE_MS;
    let remote_time = |ms| json!({"dateTime":time::text(ms).unwrap(), "timeZone":"Asia/Shanghai"});
    {
        let mut state = fake.lock().unwrap();
        state.calendar.insert(
            "series".into(),
            json!({"id":"series","etag":"s1","summary":"original",
            "start":remote_time(start), "end":remote_time(start + time::MINUTE_MS),
            "recurrence":["RRULE:FREQ=DAILY;COUNT=3"]}),
        );
        state.calendar.insert(
            "cancelled".into(),
            json!({"id":"cancelled","status":"cancelled","recurringEventId":"series",
            "originalStartTime":remote_time(cancelled)}),
        );
        state.calendar.insert(
            "moved".into(),
            json!({"id":"moved","etag":"m1","recurringEventId":"series",
            "summary":"changed", "originalStartTime":remote_time(start + 2*time::DAY_MS),
            "start":remote_time(moved), "end":remote_time(moved + time::MINUTE_MS)}),
        );
    }
    (cancelled, moved)
}

#[tokio::test]
async fn google_calendar_reconciles_moved_and_cancelled_occurrences() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    let start = time::parse_in("2027-07-01 08:00", &time::zone("Asia/Shanghai").unwrap()).unwrap();
    let (cancelled, moved) = seed_series(&fake, start);
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;
    let channel_sync = || {
        local.db.read(|conn| Ok(conn.query_row(
        "SELECT coalesce(max(updated_at_ms),0) FROM sync_channels WHERE provider='google_cal'", [], |r| r.get::<_,i64>(0)
    )?)).unwrap()
    };
    wait_for(|| channel_sync() > 0, Duration::from_secs(2)).await;
    let path = format!(
        "v1/agenda?from_ms={start}&to_ms={}",
        start + 3 * time::DAY_MS
    );
    let agenda = local.get(&path).await;
    let events = agenda["events"].as_array().unwrap();
    let starts: Vec<_> = events
        .iter()
        .map(|item| item["start_at_ms"].as_i64().unwrap())
        .collect();
    assert_eq!(starts, [start, moved]);
    let series = events[0]["id"].as_str().unwrap();
    let delta = local.get("v1/sync?updated_since_ms=0").await;
    assert_eq!(
        delta["recurrence_overrides"][series],
        json!([
            {"original_at_ms":cancelled,"event_id":null},
            {"original_at_ms":start + 2 * time::DAY_MS,"event_id":events[1]["id"]},
        ])
    );
    let version = events[0]["version"].clone();
    let previous = channel_sync();
    local.post("v1/sync", json!({})).await;
    wait_for(|| channel_sync() > previous, Duration::from_secs(2)).await;
    assert_eq!(local.get(&path).await["events"][0]["version"], version);
    assert_eq!(local.pending(), 0);
    assert_eq!(fake.lock().unwrap().event_writes, 0);

    // A complete resync sees the original series after both exceptions disappear.
    {
        let mut state = fake.lock().unwrap();
        state.calendar.remove("cancelled");
        state.calendar.remove("moved");
        state.stale_cursor = true;
    }
    let previous = channel_sync();
    local.post("v1/sync", json!({})).await;
    wait_for(
        || {
            local
                .db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT last_full_sync_ms>?1 AND sync_cursor IS NOT NULL FROM sync_channels WHERE provider='google_cal'",
                        [previous],
                        |row| row.get::<_, bool>(0),
                    )?)
                })
                .unwrap()
        },
        Duration::from_secs(2),
    )
    .await;
    let agenda = local.get(&path).await;
    let events = agenda["events"].as_array().unwrap();
    let starts: Vec<_> = events
        .iter()
        .map(|item| item["start_at_ms"].as_i64().unwrap())
        .collect();
    assert_eq!(starts, [start, cancelled, start + 2 * time::DAY_MS]);
    assert_eq!(
        events[0]["version"].as_i64(),
        version.as_i64().map(|before| before + 1)
    );
    let updates = local
        .get(&format!("v1/sync?updated_since_ms={}", delta["cursor_ms"]))
        .await;
    assert_eq!(updates["recurrence_overrides"][series], json!([]));
    assert!(updates["events"].as_array().unwrap().iter().any(|event| {
        event["id"] == delta["recurrence_overrides"][series][1]["event_id"]
            && event["status"] == "cancelled"
    }));
    assert_eq!(local.pending(), 0);
    assert_eq!(fake.lock().unwrap().event_writes, 0);
}

#[tokio::test]
async fn cancelling_and_restoring_a_series_mirrors_detached_instances_and_exclusions() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    let start = time::parse_in("2027-07-01 08:00", &time::zone("Asia/Shanghai").unwrap()).unwrap();
    let (_, moved) = seed_series(&fake, start);
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;
    wait_for(|| local.calendar_cursor().is_some(), Duration::from_secs(2)).await;
    let agenda = format!(
        "v1/agenda?from_ms={start}&to_ms={}",
        start + 3 * time::DAY_MS
    );
    let rows = local.get(&agenda).await;
    let series = &rows["events"][0];
    let series_id = series["id"].as_str().unwrap();
    let moved_id = &rows["events"][1]["id"];
    let cancelled = local
        .post(
            &format!("v1/events/{series_id}/cancel"),
            json!({"version":series["version"]}),
        )
        .await;
    assert_eq!(local.get(&agenda).await["events"], json!([]));
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;
    let feed = local
        .http
        .get(local.base.join("ics/feed-test/calendar.ics").unwrap());
    let cancelled_feed = feed
        .try_clone()
        .unwrap()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!cancelled_feed.contains("BEGIN:VEVENT"));
    {
        let state = fake.lock().unwrap();
        assert_eq!(state.calendar["series"]["status"], "cancelled");
        assert_eq!(state.calendar["moved"]["status"], "cancelled");
    }

    let restored = local
        .post(
            &format!("v1/events/{series_id}/restore"),
            json!({"version":cancelled["version"]}),
        )
        .await;
    assert_eq!(restored["status"], "confirmed");
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;
    let rows = local.get(&agenda).await;
    assert_eq!(rows["events"].as_array().unwrap().len(), 2);
    assert_eq!(rows["events"][1]["start_at_ms"], moved);
    assert_eq!(&rows["events"][1]["id"], moved_id);
    let restored_feed = feed
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(restored_feed.matches("BEGIN:VEVENT").count(), 2);
    assert_eq!(restored_feed.matches("EXDATE:").count(), 2);
    let state = fake.lock().unwrap();
    let restored_master = state
        .calendar
        .values()
        .find(|event| event["extendedProperties"]["private"]["aumn_id"] == series_id)
        .unwrap();
    assert_eq!(restored_master["recurrence"].as_array().unwrap().len(), 3);
    let restored_child = state
        .calendar
        .values()
        .find(|event| &event["extendedProperties"]["private"]["aumn_id"] == moved_id)
        .unwrap();
    assert_eq!(
        restored_child["start"]["dateTime"],
        time::text(moved).unwrap()
    );
}

#[tokio::test]
async fn calendar_push_and_webhook_continue_while_tasks_poll_is_held() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    let held = Arc::new(HeldRequest::default());
    fake.lock().unwrap().pause_task_poll = Some(held.clone());
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;
    wait_for(
        || held.entered.load(Ordering::Acquire),
        Duration::from_secs(2),
    )
    .await;

    let event = local.post("v1/events/proposals", event_options()).await;
    let event_id = event["id"].as_str().unwrap();
    let confirmed = local
        .post(
            &format!("v1/events/{event_id}/confirm"),
            json!({"version":1}),
        )
        .await;
    assert_eq!(confirmed["status"], "confirmed");
    wait_for(
        || local.pending() == 0 && fake.lock().unwrap().watch.is_some(),
        Duration::from_secs(3),
    )
    .await;

    let watch = {
        let mut state = fake.lock().unwrap();
        let remote = state.calendar.values_mut().next().unwrap();
        remote["summary"] = json!("Phone edit while Tasks poll is pending");
        remote["etag"] = json!("phone-edit");
        state.watch.clone().unwrap()
    };
    assert_eq!(local.webhook(&watch, true).await, StatusCode::NO_CONTENT);
    wait_for(
        || {
            local
                .db
                .read(|conn| {
                    Ok(conn.query_row(
                        "SELECT version FROM calendar_events WHERE id=?1",
                        [event_id],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .unwrap()
                == 3
        },
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(
        local.get(&format!("v1/events/{event_id}")).await["title"],
        "Phone edit while Tasks poll is pending"
    );
    let state = fake.lock().unwrap();
    assert_eq!(state.event_writes, 1);
    assert!(state.task_queries.is_empty());
    held.release.notify_one();
}

#[tokio::test]
async fn todo_transfer_waits_for_its_own_insert_while_other_calendar_jobs_continue() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    let held = Arc::new(HeldRequest::default());
    fake.lock().unwrap().pause_task_insert = Some(held.clone());
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;
    let todo = local
        .post("v1/todos", json!({"title":"Date-only Todo"}))
        .await;
    let todo_id = todo["id"].as_str().unwrap();
    wait_for(
        || held.entered.load(Ordering::Acquire),
        Duration::from_secs(2),
    )
    .await;

    let due = db::now_ms() + 180_000;
    let moved = local
        .call(
            Method::PATCH,
            &format!("v1/todos/{todo_id}"),
            Some(json!({"version":1,"due_at_ms":due,"title":"Precise Todo"})),
        )
        .await;
    assert_eq!(moved["version"], 2);
    let event = local.post("v1/events", event_options()).await;
    wait_for(
        || fake.lock().unwrap().calendar.len() == 1 && local.pending() == 1,
        Duration::from_secs(3),
    )
    .await;
    {
        let state = fake.lock().unwrap();
        let standalone = state.calendar.values().next().unwrap();
        assert_eq!(
            standalone["extendedProperties"]["private"]["aumn_id"],
            event["id"]
        );
        assert_eq!(state.task_inserts, 0);
    }

    held.release.notify_one();
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;
    let state = fake.lock().unwrap();
    assert_eq!(state.task_inserts, 1);
    assert!(state.tasks.values().all(|task| task["deleted"] == true));
    let precise = state
        .calendar
        .values()
        .find(|event| event["extendedProperties"]["private"]["aumn_id"] == todo_id)
        .unwrap();
    assert_eq!(precise["summary"], "Precise Todo");
    assert_eq!(precise["start"]["dateTime"], time::text(due).unwrap());
}

#[tokio::test]
async fn task_list_transfer_keeps_the_source_until_the_destination_accepts_it() {
    let temp = tempfile::tempdir().unwrap();
    let (mut google, fake, _remote) = fake_google(&temp).await;
    google
        .task_lists
        .insert("work".into(), "target-list".into());
    token(&google, true);
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;
    let todo = local
        .post("v1/todos", json!({"title":"Keep my original"}))
        .await;
    let path = format!("v1/todos/{}", todo["id"].as_str().unwrap());
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;

    fake.lock().unwrap().reject_task_insert = Some("target-list".into());
    local
        .call(
            Method::PATCH,
            &path,
            Some(json!({"version":1,"list_slug":"work"})),
        )
        .await;
    wait_for(|| local.retrying(), Duration::from_secs(3)).await;
    {
        let mut state = fake.lock().unwrap();
        assert_eq!(state.tasks.len(), 1);
        assert_eq!(state.task_containers["task-1"], "@default");
        assert_eq!(state.tasks["task-1"]["title"], "Keep my original");
        assert_ne!(state.tasks["task-1"]["deleted"], true);
        state.reject_task_insert = None;
    }
    local.post("v1/sync", json!({})).await;
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;

    let state = fake.lock().unwrap();
    assert_eq!(state.task_inserts, 2);
    assert_eq!(state.tasks["task-1"]["deleted"], true);
    assert_eq!(state.task_containers["task-2"], "target-list");
    assert_eq!(state.tasks["task-2"]["title"], "Keep my original");
    assert_eq!(state.tasks["task-2"]["notes"], "");
}

#[tokio::test]
async fn calendar_target_pulls_a_phone_edit_during_task_cleanup_and_keeps_it_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    let database = temp.path().join("cal.db");
    let local = service(google.clone(), Db::open(&database).unwrap()).await;
    let todo = local
        .post("v1/todos", json!({"title":"Moving to Calendar"}))
        .await;
    let path = format!("v1/todos/{}", todo["id"].as_str().unwrap());
    wait_for(
        || local.pending() == 0 && local.calendar_cursor().as_deref() == Some("next"),
        Duration::from_secs(3),
    )
    .await;

    let cleanup = Arc::new(HeldRequest::default());
    {
        let mut state = fake.lock().unwrap();
        state.pause_task_delete = Some(cleanup.clone());
        state.reject_task_delete = true;
    }
    local
        .call(
            Method::PATCH,
            &path,
            Some(json!({"version":1,"due_at_ms":db::now_ms() + 180_000})),
        )
        .await;
    wait_for(
        || cleanup.entered.load(Ordering::Acquire),
        Duration::from_secs(3),
    )
    .await;
    {
        let mut state = fake.lock().unwrap();
        let target = state.calendar.values_mut().next().unwrap();
        target["summary"] = json!("Edited on the phone");
        target["etag"] = json!("phone");
        state.calendar_delta = Some(target.clone());
    }
    local.post("v1/sync", json!({})).await;
    wait_for(
        || local.calendar_cursor().as_deref() == Some("after-phone-edit"),
        Duration::from_secs(3),
    )
    .await;
    assert_eq!(local.pending(), 1);
    let edited = local.get(&path).await;
    assert_eq!(edited["title"], "Edited on the phone");
    assert_eq!(edited["version"], 3);

    cleanup.release.notify_one();
    wait_for(|| local.retrying(), Duration::from_secs(3)).await;
    drop(local);
    fake.lock().unwrap().reject_task_delete = false;
    let local = service(google, Db::open(&database).unwrap()).await;
    local.post("v1/sync", json!({})).await;
    wait_for(
        || {
            local.pending() == 0
                && fake.lock().unwrap().event_queries.iter().any(|q| {
                    q.get("syncToken")
                        .is_some_and(|token| token == "after-phone-edit")
                })
        },
        Duration::from_secs(3),
    )
    .await;

    assert_eq!(local.get(&path).await, edited);
    let state = fake.lock().unwrap();
    assert_eq!(state.tasks["task-1"]["deleted"], true);
    assert_eq!(state.event_writes, 1);
    assert_eq!(
        state.calendar.values().next().unwrap()["summary"],
        "Edited on the phone"
    );
}

#[tokio::test]
async fn calendar_title_edits_preserve_google_defaults_and_email_reminders() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    let defaults = json!({"useDefault":true});
    let email = json!({"useDefault":false,"overrides":[{"method":"email","minutes":30}]});
    {
        let mut state = fake.lock().unwrap();
        for (id, reminders) in [("default", &defaults), ("email", &email)] {
            state.calendar.insert(
                id.into(),
                json!({
                    "id":id,"summary":id,"etag":"original","reminders":reminders,
                    "start":{"dateTime":"2027-07-01T08:00:00+08:00","timeZone":"Asia/Shanghai"},
                    "end":{"dateTime":"2027-07-01T09:00:00+08:00","timeZone":"Asia/Shanghai"},
                }),
            );
        }
    }
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;
    wait_for(|| local.calendar_cursor().is_some(), Duration::from_secs(2)).await;
    let mut email_path = String::new();
    for event in local.get("v1/events").await["events"].as_array().unwrap() {
        let path = format!("v1/events/{}", event["id"].as_str().unwrap());
        let title = event["title"].as_str().unwrap();
        local
            .call(
                Method::PATCH,
                &path,
                Some(json!({"version":1,"title":format!("Renamed {title}")})),
            )
            .await;
        if title == "email" {
            email_path = path;
        }
    }
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;
    {
        let state = fake.lock().unwrap();
        for (id, reminders) in [("default", defaults), ("email", email)] {
            assert_eq!(state.calendar[id]["reminders"], reminders);
            assert_eq!(state.calendar[id]["summary"], format!("Renamed {id}"));
        }
    }

    local
        .call(
            Method::PATCH,
            &email_path,
            Some(json!({"version":2,"reminders":[15]})),
        )
        .await;
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;
    assert_eq!(
        fake.lock().unwrap().calendar["email"]["reminders"],
        json!({"useDefault":false,"overrides":[{"method":"popup","minutes":15}]})
    );
}

#[tokio::test]
async fn google_tasks_phone_completion_and_deletion_touch_linked_goal_sync_cursor() {
    let temp = tempfile::tempdir().unwrap();
    let (google, fake, _remote) = fake_google(&temp).await;
    token(&google, true);
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;

    let goal = local
        .post("v1/goals", json!({"title": "同步联动目标", "horizon": "quarter"}))
        .await;
    let gid = goal["id"].as_str().unwrap();

    let todo = local
        .post("v1/todos", json!({"title": "手机勾选待办", "goal_id": gid}))
        .await;
    let tid = todo["id"].as_str().unwrap();
    wait_for(|| local.pending() == 0, Duration::from_secs(3)).await;

    let cursor_before_complete = local.get("v1/sync?updated_since_ms=0").await["cursor_ms"]
        .as_i64()
        .unwrap();

    // 1. Complete the todo on Google Tasks (phone side) -> `/v1/sync` delta must include `gid` at 100%!
    {
        let mut state = fake.lock().unwrap();
        let remote_task = state.tasks.values_mut().next().unwrap();
        remote_task["status"] = json!("completed");
        remote_task["completed"] = json!(time::text(db::now_ms()).unwrap());
        remote_task["updated"] = json!(time::text(db::now_ms()).unwrap());
        remote_task["etag"] = json!("phone-done-etag");
    }
    local.post("v1/sync", json!({})).await;
    wait_for(
        || {
            local
                .db
                .read(|conn| Ok(aumn_cal::todos::Todo::get(conn, tid)?.status == "done"))
                .unwrap()
        },
        Duration::from_secs(3),
    )
    .await;

    let delta_complete = local
        .get(&format!("v1/sync?updated_since_ms={cursor_before_complete}"))
        .await;
    assert_eq!(delta_complete["goals"][0]["id"], gid);
    assert_eq!(delta_complete["goals"][0]["stats"]["todos_done"], 1);
    assert_eq!(delta_complete["goals"][0]["stats"]["computed_progress_pct"], 100);

    let cursor_before_delete = delta_complete["cursor_ms"].as_i64().unwrap();

    // 2. Delete the todo on Google Tasks -> `/v1/sync` delta must include `gid` back at 0/0 (0%)!
    {
        let mut state = fake.lock().unwrap();
        let remote_task = state.tasks.values_mut().next().unwrap();
        remote_task["deleted"] = json!(true);
        remote_task["updated"] = json!(time::text(db::now_ms()).unwrap());
        remote_task["etag"] = json!("phone-deleted-etag");
    }
    local.post("v1/sync", json!({})).await;
    wait_for(
        || {
            local
                .db
                .read(|conn| Ok(aumn_cal::todos::Todo::get(conn, tid)?.status == "cancelled"))
                .unwrap()
        },
        Duration::from_secs(3),
    )
    .await;

    let delta_delete = local
        .get(&format!("v1/sync?updated_since_ms={cursor_before_delete}"))
        .await;
    assert_eq!(delta_delete["goals"][0]["id"], gid);
    assert_eq!(delta_delete["goals"][0]["stats"]["todos_total"], 0);
    assert_eq!(delta_delete["goals"][0]["stats"]["computed_progress_pct"], 0);
}

fn holiday(id: &str, etag: &str, summary: &str, date: &str, next: &str) -> Value {
    json!({
        "id":id, "etag":etag, "status":"confirmed", "summary":summary, "description":"公众假期",
        "start":{"date":date}, "end":{"date":next}, "transparency":"transparent",
    })
}

/// (id, title, status, start_date, start_at_ms, timezone, version)
type MirroredEvent = (String, String, String, Option<String>, i64, String, i64);

fn readonly_events(db: &Db) -> Vec<MirroredEvent> {
    db.read(|conn| {
        let mut statement = conn.prepare(
            "SELECT id,title,status,start_date,start_at_ms,timezone,version FROM calendar_events
             WHERE source='google_readonly' ORDER BY start_at_ms",
        )?;
        Ok(statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

#[tokio::test]
async fn readonly_calendar_mirrors_holidays_down_and_never_writes_back() {
    let temp = tempfile::tempdir().unwrap();
    let (mut google, fake, _remote) = fake_google(&temp).await;
    google.readonly_calendars = vec!["zh.china#holiday@group.v.calendar.google.com".into()];
    token(&google, true);
    {
        let mut state = fake.lock().unwrap();
        state.holidays.insert(
            "h1".into(),
            holiday("h1", "\"h1\"", "元旦", "2027-01-01", "2027-01-02"),
        );
        state.holidays.insert(
            "h2".into(),
            holiday("h2", "\"h2\"", "春节", "2027-02-06", "2027-02-07"),
        );
    }
    let local = service(google, Db::open(":memory:".as_ref()).unwrap()).await;
    wait_for(
        || readonly_events(&local.db).len() == 2,
        Duration::from_secs(3),
    )
    .await;

    let events = readonly_events(&local.db);
    let shanghai = time::zone("Asia/Shanghai").unwrap();
    let (new_year, title, status, date, start, zone, version) = events[0].clone();
    assert_eq!((title.as_str(), status.as_str()), ("元旦", "confirmed"));
    // Google reports America/New_York for the holiday calendar; dates stay local.
    assert_eq!(date.as_deref(), Some("2027-01-01"));
    assert_eq!(zone, "Asia/Shanghai");
    assert_eq!(
        start,
        time::midnight(time::date("2027-01-01").unwrap(), &shanghai).unwrap()
    );

    // Local mutations are refused, so nothing is queued for Google.
    for (method, path, body) in [
        (
            Method::PATCH,
            format!("v1/events/{new_year}"),
            json!({"version":version,"title":"改名"}),
        ),
        (
            Method::POST,
            format!("v1/events/{new_year}/cancel"),
            json!({"version":version}),
        ),
    ] {
        let response = local
            .http
            .request(method, local.base.join(&path).unwrap())
            .bearer_auth("human-test")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT, "{path}");
    }
    assert_eq!(local.pending(), 0);

    // Remote changes keep flowing down on the next pull.
    {
        let mut state = fake.lock().unwrap();
        state.holidays.insert(
            "h1".into(),
            holiday("h1", "\"h1b\"", "元旦（调整）", "2027-01-01", "2027-01-02"),
        );
        let h2 = state.holidays.get_mut("h2").unwrap();
        h2["status"] = json!("cancelled");
        h2["etag"] = json!("\"h2b\"");
    }
    local.post("v1/sync", json!({})).await;
    wait_for(
        || {
            let events = readonly_events(&local.db);
            events[0].1 == "元旦（调整）" && events[1].2 == "cancelled"
        },
        Duration::from_secs(3),
    )
    .await;

    tokio::time::sleep(Duration::from_millis(300)).await;
    let state = fake.lock().unwrap();
    assert!(
        state.calendar.is_empty(),
        "holidays must not be copied into the primary calendar"
    );
    assert_eq!(state.holiday_writes, 0);
    assert_eq!(local.pending(), 0);
}
