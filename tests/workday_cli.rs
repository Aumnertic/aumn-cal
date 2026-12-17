use aumn_cal::{
    auth::Tokens,
    config::Config,
    db::Db,
    server::{self, App},
    workdays::{self, Day},
};
use serde_json::{Value, json};
use std::process::{Command, Output};
use tokio::net::TcpListener;

fn run(url: &str, args: &[&str]) -> Output {
    let config = tempfile::NamedTempFile::new().unwrap();
    Command::new(env!("CARGO_BIN_EXE_aumn-cal"))
        .env_clear()
        .env("AUMN_CAL_TOKEN", "agent-test")
        .arg("--config")
        .arg(config.path())
        .args(["--url", url, "workdays", "--json"])
        .args(args)
        .output()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_counts_notice_exceptions_and_labels_weekday_fallbacks() {
    let db = Db::open(":memory:".as_ref()).unwrap();
    let notices = [
        Day {
            date: "2027-01-31".into(),
            off_day: false,
            name: "调休上班".into(),
        },
        Day {
            date: "2027-02-02".into(),
            off_day: true,
            name: "放假".into(),
        },
    ];
    workdays::replace(&db, 2027, &notices).unwrap();
    let config = Config {
        tokens: Tokens {
            agent: Some("agent-test".into()),
            ..Tokens::default()
        },
        ..Config::default()
    };
    let (app, _) = App::new(db, config).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server =
        tokio::spawn(async move { axum::serve(listener, server::router(app)).await.unwrap() });
    let query = |args: &[&str]| {
        let output = run(&url, args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };

    let report = query(&["--from", "2027-01-30", "--to", "2027-02-03"]);
    assert_eq!(
        report,
        json!({
            "from":"2027-01-30", "to":"2027-02-03",
            "working_days":2, "days_off":2, "fallback_days":2,
            "days":[
                {"date":"2027-01-30", "off_day":true, "name":null, "source":"weekday_fallback"},
                {"date":"2027-01-31", "off_day":false, "name":"调休上班", "source":"notice"},
                {"date":"2027-02-01", "off_day":false, "name":null, "source":"weekday_fallback"},
                {"date":"2027-02-02", "off_day":true, "name":"放假", "source":"notice"}
            ]
        })
    );
    let sunday = query(&["--date", "2027-01-31"]);
    assert_eq!(sunday["days"], json!([report["days"][1]]));
    assert_eq!(sunday["to"], "2027-02-01");
    assert_eq!(sunday["working_days"], 1);
    let leap_year = query(&["--from", "2028-01-01", "--to", "2029-01-01"]);
    assert_eq!(leap_year["fallback_days"], 366);
    assert_eq!(leap_year["days"][59]["date"], "2028-02-29");
    assert_eq!(leap_year["days"].as_array().unwrap().len(), 366);
    server.abort();
}

#[test]
fn cli_rejects_invalid_dates_and_ranges_before_calling_the_service() {
    for args in [
        vec![],
        vec!["--date", "2027-02-29"],
        vec!["--from", "2027-01-01"],
        vec!["--to", "2027-01-02"],
        vec![
            "--date",
            "2027-01-01",
            "--from",
            "2027-01-01",
            "--to",
            "2027-01-02",
        ],
        vec!["--from", "2027-01-01", "--to", "2027-01-01"],
        vec!["--from", "2027-01-02", "--to", "2027-01-01"],
        vec!["--from", "2028-01-01", "--to", "2029-01-02"],
    ] {
        let output = run("http://127.0.0.1:0", &args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(!error.contains("call aumn-cal"), "{args:?}: {error}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conflicting_notices_are_not_silently_counted() {
    let api = axum::Router::new().route(
        "/v1/workdays",
        axum::routing::get(|| async {
            axum::Json(json!({"days":[
                {"date":"2027-01-31", "off_day":true, "name":"Holiday"},
                {"date":"2027-01-31", "off_day":false, "name":"Make-up"}
            ]}))
        }),
    );
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, api).await.unwrap() });
    let output = run(&url, &["--date", "2027-01-31"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("duplicate workday date"));
    server.abort();
}
