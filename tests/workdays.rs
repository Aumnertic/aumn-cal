use aumn_cal::{
    auth::Tokens,
    config::{Config, Workdays},
    db::Db,
    server::{self, App},
    workdays,
};
use axum::{
    Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

type Notices = Arc<Mutex<Vec<(String, Value)>>>;

async fn notice(State(notices): State<Notices>, Path(file): Path<String>) -> Response {
    let notices = notices.lock().unwrap();
    match notices.iter().find(|(name, _)| *name == file) {
        Some((_, body)) => body.to_string().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn listen(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, task)
}

fn notice_2027(extra_workday: bool) -> Value {
    let mut days = vec![
        json!({"name":"元旦","date":"2027-01-01","isOffDay":true}),
        json!({"name":"春节","date":"2027-02-06","isOffDay":true}),
        json!({"name":"春节","date":"2027-02-07","isOffDay":true}),
    ];
    if extra_workday {
        days.push(json!({"name":"春节","date":"2027-02-20","isOffDay":false}));
    }
    days.push(json!({"name":"国庆节","date":"2027-09-26","isOffDay":false}));
    json!({"year":2027,"papers":[],"days":days})
}

fn change_clock(db: &Db) -> i64 {
    db.read(|conn| Ok(conn.query_row("SELECT at_ms FROM change_clock", [], |row| row.get(0))?))
        .unwrap()
}

fn all(db: &Db) -> Vec<(String, bool, String)> {
    db.read(|conn| workdays::range(conn, None, None))
        .unwrap()
        .into_iter()
        .map(|day| (day.date, day.off_day, day.name))
        .collect()
}

#[tokio::test]
async fn notices_replace_whole_years_and_serve_holidays_and_makeup_days() {
    let notices: Notices = Arc::new(Mutex::new(vec![("2027.json".into(), notice_2027(true))]));
    let (base, _remote) = listen(
        Router::new()
            .route("/{file}", axum::routing::get(notice))
            .with_state(notices.clone()),
    )
    .await;
    let settings = Workdays {
        enabled: true,
        url: format!("{base}/{{year}}.json"),
    };
    let client = reqwest::Client::new();
    let db = Db::open(":memory:".as_ref()).unwrap();

    // 2028 is not published yet (404): not an error, nothing stored.
    assert!(workdays::refresh(&db, &client, &settings, &[2027, 2028]).await);
    let stored = all(&db);
    assert_eq!(stored.len(), 5);
    assert_eq!(stored[0], ("2027-01-01".into(), true, "元旦".into()));
    assert_eq!(stored[3], ("2027-02-20".into(), false, "春节".into()));

    // Unchanged notices do not touch the change clock (no browser refresh storm).
    let clock = change_clock(&db);
    assert!(workdays::refresh(&db, &client, &settings, &[2027]).await);
    assert_eq!(change_clock(&db), clock);

    // A corrected notice drops dates it no longer lists.
    notices.lock().unwrap()[0].1 = notice_2027(false);
    assert!(workdays::refresh(&db, &client, &settings, &[2027]).await);
    assert!(change_clock(&db) > clock);
    assert!(all(&db).iter().all(|(date, _, _)| date != "2027-02-20"));

    // A notice for the wrong year is rejected and keeps the stored data.
    notices.lock().unwrap()[0].1 = json!({"year":2026,"days":[]});
    assert!(!workdays::refresh(&db, &client, &settings, &[2027]).await);
    assert_eq!(all(&db).len(), 4);

    // The API serves a half-open date window.
    let config = Config {
        tokens: Tokens {
            human: Some("human-test".into()),
            agent: Some("agent-test".into()),
            ics: Some("feed-test".into()),
        },
        ..Config::default()
    };
    let (app, _) = App::new(db.clone(), config).unwrap();
    let (api, _daemon) = listen(server::router(app)).await;
    let body: Value = client
        .get(format!("{api}/v1/workdays?from=2027-02-01&to=2027-09-26"))
        .bearer_auth("agent-test")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        body["days"],
        json!([
            {"date":"2027-02-06","off_day":true,"name":"春节"},
            {"date":"2027-02-07","off_day":true,"name":"春节"},
        ])
    );
    let bad = client
        .get(format!("{api}/v1/workdays?from=2027-02-30"))
        .bearer_auth("agent-test")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn overlapping_notices_keep_the_newest_date_without_republishing_it() {
    let older = json!({"year":2026, "days":[
        {"name":"旧通知", "date":"2026-12-30", "isOffDay":false},
        {"name":"旧通知", "date":"2026-12-31", "isOffDay":false}
    ]});
    let newer = json!({"year":2027, "days":[
        {"name":"新通知", "date":"2026-12-31", "isOffDay":true}
    ]});
    let notices: Notices = Arc::new(Mutex::new(vec![
        ("2026.json".into(), older),
        ("2027.json".into(), newer),
    ]));
    let (base, _remote) = listen(
        Router::new()
            .route("/{file}", axum::routing::get(notice))
            .with_state(notices.clone()),
    )
    .await;
    let settings = Workdays {
        enabled: true,
        url: format!("{base}/{{year}}.json"),
    };
    let client = reqwest::Client::new();
    let db = Db::open(":memory:".as_ref()).unwrap();

    assert!(workdays::refresh(&db, &client, &settings, &[2026, 2027]).await);
    let expected = vec![
        ("2026-12-30".into(), false, "旧通知".into()),
        ("2026-12-31".into(), true, "新通知".into()),
    ];
    assert_eq!(all(&db), expected);
    let before = change_clock(&db);
    // A change hidden by the newer notice also does not change what clients see.
    notices.lock().unwrap()[0].1["days"][1]["name"] = json!("旧通知修订");
    assert!(workdays::refresh(&db, &client, &settings, &[2026, 2027]).await);
    assert_eq!(all(&db), expected);
    assert_eq!(change_clock(&db), before);

    // A correction withdraws the override: restore the older day this cycle.
    notices.lock().unwrap()[1].1["days"] = json!([]);
    assert!(workdays::refresh(&db, &client, &settings, &[2026, 2027]).await);
    assert_eq!(
        all(&db)[1],
        ("2026-12-31".into(), false, "旧通知修订".into())
    );
    assert!(change_clock(&db) > before);
}
