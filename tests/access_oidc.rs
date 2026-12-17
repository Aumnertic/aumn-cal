use aumn_cal::{
    auth::Tokens,
    config::{Access, Config},
    db::{self, Db},
    server::{self, App},
};
use axum::{
     Form, Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{Request, StatusCode, header},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}};
use ring::{
    rand::SystemRandom,
    rsa::KeyPair,
    signature::RSA_PKCS1_SHA256,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;
use tower::ServiceExt;
use url::Url;

const TEST_RSA_PKCS8_B64: &str = "MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQD9R6DycoLG5AiFnBF1gyiDEZ4rZpiCk0P87j1ITc7LUxY4JOu2l5melnYJ1j147HvMfuOWebWo0ZF5kzkbtT/mZvxuEvpdfPGfXC4EqxNU5LFtqqeV2h5m6YiTZVohDkD8OWDpPuyCSBoUsRvj6TabexGwrdFAN7l90DtnHDgwuRB2QAVAnO9yDE5kV7VPd75SMmvu8N6B8NMxy0aASXzFDU4QT4Euhl+qeogtk3xOxpL0ErExej/UPPQ1i2bP/MDgEa0e+8F59XCOdaTiJ2b3Ert5SziH8VN/g6p85XN5tJHde/zKPq0/pNp7i/fH3UNz7SbTNDT+zcuij2hu4dDLAgMBAAECggEAa54wUmP6klTZFCBcwMAyigKF4O4OdkjplgKKknrRF86dfcyeRS7ELMDEtehMpWFiNuFhhZIAcJNfSzeVh+LrHFR9BK5WqDuLFQnfWcdxBtzHURA2dfNAgLzQ9cQWWD5MuX8N4P2GE9NcFZetgJkaxVS1DwvEAhPLYpyEaQryCyz236SD9iLJDEba+bW8pB2V+TnB2sBj447H4HkcKIyuEmTB0zLrhA6j4goMGCskWBrQisJrJTrKxR1IhCTfqMekJowXCL0EXuo3NcqjyTtFSd2oTjyXU1I1XTNXzRmN3R3bQ5v1DBX9LnnfTGukxi+nKDmMXirPNZFg0K7pzar5FQKBgQD/XQx7SO2AAcUM6C0/WK3OeFcujnHg3DnH3DGfQXKdQbxsDx1BUSOisah+py/U63IBg/RuZRamZ8lGtf5R2ppPnTxRI/Pjr3tAWLCQQwh7KcvjcTPTgunBOo103l/A5PbCy8AfeDbj2GKInCx/xnpqeyqxrwwv/qyHpyUie9KJ1wKBgQD96UAVCX/i10j6KvEFz++ftLfXI38eQ/YpQrxbTGtVeI+4qI17Ov6dbs6uMUyGBNFPX+IemT0FEquHuB9wuDgTcTFcLNuSf7B6WoREc16bcT5ZBMAmaOegsJld4t7v1YiSYoky9bYe3mhi9cqMzoVACda6VRFCF0ALr8aIQ6ZaLQKBgD2kbHrmI86enr563VFJSstoaUMnx32MK7Z/BMt4tP4Y/C7phxpZR8ziLdZE7VrsatzKyZpMdKc+rmuPSxDfQBivz/uWPi1cEth5kEWCqO1yLXF9xhDsrRij1bm8ZEjf/GERZhMypa1icoafjG5brvk9OhUiOELtqyAjzOcCFNSJAoGBANvKPth3Aqa/qMI0zbI0Tr62VrT6Wx09wyXwSM/XFMpFtFMqRF45sRFiS7Jppk4UeYL2AuxtxW5QvP6cmUqfjJr3zrx1cBQeSAuBsyD1pR11J30zKYmWIXrto7SroEOHWdMtTIo6O834w+91yEGeu6W1XpSo8ml9asky/O4TcTp5AoGBAN9NDutUwGhTPsts3/CXc/F0PNyMII8Z63Zvdp3WpAYMBcxBX0r3HB7LLX4juNd9RXswd3/B04a/i+npkKKEny9a2LcfJjHUd541ogeCtYhD6DS4URNKTmUeUvsyo2KEfnK/tzsSyqzhiMjge3j1aE6XW/o0YXDrk+Q2dr0cOWWP";

struct MockIdp {
    key: KeyPair,
    issuer: String,
    codes: Mutex<HashMap<String, IssuedCode>>,
}

struct IssuedCode {
    email: String,
    nonce: String,
    challenge: String,
    redirect_uri: String,
}

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    client_id: String,
    client_secret: String,
    code: String,
    code_verifier: String,
    redirect_uri: String,
}

async fn start_mock_idp() -> (Arc<MockIdp>, Url) {
    let der = STANDARD.decode(TEST_RSA_PKCS8_B64).unwrap();
    let key = KeyPair::from_pkcs8(&der).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = Url::parse(&format!("http://127.0.0.1:{}/oidc", addr.port())).unwrap();
    let idp = Arc::new(MockIdp {
        key,
        issuer: base.as_str().to_owned(),
        codes: Mutex::new(HashMap::new()),
    });
    let router = Router::new()
        .route("/oidc/jwks", get(mock_jwks))
        .route("/oidc/token", post(mock_token))
        .with_state(idp.clone());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (idp, base)
}

async fn mock_jwks() -> Json<Value> {
    Json(json!({
        "keys": [{
            "kid": "test-kid-1",
            "kty": "RSA",
            "alg": "RS256",
            "use": "sig",
            "n": "_Ueg8nKCxuQIhZwRdYMogxGeK2aYgpND_O49SE3Oy1MWOCTrtpeZnpZ2CdY9eOx7zH7jlnm1qNGReZM5G7U_5mb8bhL6XXzxn1wuBKsTVOSxbaqnldoeZumIk2VaIQ5A_Dlg6T7sgkgaFLEb4-k2m3sRsK3RQDe5fdA7Zxw4MLkQdkAFQJzvcgxOZFe1T3e-UjJr7vDegfDTMctGgEl8xQ1OEE-BLoZfqnqILZN8TsaS9BKxMXo_1Dz0NYtmz_zA4BGtHvvBefVwjnWk4idm9xK7eUs4h_FTf4OqfOVzebSR3Xv8yj6tP6Tae4v3x91Dc-0m0zQ0_s3Loo9obuHQyw",
            "e": "AQAB",
        }]
    }))
}

async fn mock_token(
    State(idp): State<Arc<MockIdp>>,
    Form(form): Form<TokenForm>,
) -> (StatusCode, Json<Value>) {
    assert_eq!(form.grant_type, "authorization_code");
    assert_eq!(form.client_id, "cal-client-id");
    assert_eq!(form.client_secret, "cal-client-secret");
    let Some(issued) = idp.codes.lock().unwrap().remove(&form.code) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
    };
    assert_eq!(form.redirect_uri, issued.redirect_uri);
    let computed_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(form.code_verifier.as_bytes()));
    if computed_challenge != issued.challenge {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "pkce_mismatch"})));
    }
    let now_sec = db::now_ms() / 1000;
    let header_b64 = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({"alg": "RS256", "typ": "JWT", "kid": "test-kid-1"})).unwrap(),
    );
    let payload_b64 = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "iss": idp.issuer,
            "aud": ["cal-client-id"],
            "sub": format!("sub:{}", issued.email),
            "email": issued.email,
            "nonce": issued.nonce,
            "iat": now_sec,
            "exp": now_sec + 300,
        }))
        .unwrap(),
    );
    let signing_input = format!("{header_b64}.{payload_b64}");
    let mut sig = vec![0u8; idp.key.public().modulus_len()];
    idp.key
        .sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), signing_input.as_bytes(), &mut sig)
        .unwrap();
    let id_token = format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(sig));
    (
        StatusCode::OK,
        Json(json!({
            "access_token": "cf-access-opaque",
            "token_type": "Bearer",
            "expires_in": 300,
            "id_token": id_token,
        })),
    )
}

fn build_config(base: &Url) -> Config {
    Config {
        tokens: Tokens {
            human: Some("human-test".into()),
            agent: Some("agent-test".into()),
            ics: Some("feed-test".into()),
        },
        mcp_origins: vec!["http://localhost:18082".into()],
        access: Access {
            enabled: true,
            local_dev: false,
            team_domain: String::new(),
            redirect_uri: Some(Url::parse("http://localhost:18082/auth/callback").unwrap()),
            allowed_emails: vec!["hznuzc@gmail.com".into()],
            session_ttl_hours: 720,
            issuer: Some(base.as_str().to_owned()),
            authorization_url: Some(Url::parse(&format!("{base}/authorization")).unwrap()),
            token_url: Some(Url::parse(&format!("{base}/token")).unwrap()),
            jwks_url: Some(Url::parse(&format!("{base}/jwks")).unwrap()),
            logout_url: Some(Url::parse("http://localhost:18082/cf-logout").unwrap()),
            client_id: Some("cal-client-id".into()),
            client_secret: Some("cal-client-secret".into()),
        },
        ..Config::default()
    }
}

fn extract_cookie(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(header::SET_COOKIE) {
        let s = val.to_str().unwrap();
        let first = s.split(';').next().unwrap();
        if let Some((k, v)) = first.split_once('=')
            && k == name
        {
            return Some(v.to_owned());
        }
    }
    None
}

async fn login_as(app: &Router, idp: &MockIdp, email: &str) -> axum::http::Response<Body> {
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/auth/login").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FOUND);
    let oidc_cookie = extract_cookie(resp.headers(), "aumn_cal_oidc").unwrap();
    let location = Url::parse(resp.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let query: HashMap<String, String> = location.query_pairs().into_owned().collect();
    assert_eq!(query["code_challenge_method"], "S256");
    let code = format!("code-{}", uuid::Uuid::new_v4());
    idp.codes.lock().unwrap().insert(
        code.clone(),
        IssuedCode {
            email: email.into(),
            nonce: query["nonce"].clone(),
            challenge: query["code_challenge"].clone(),
            redirect_uri: query["redirect_uri"].clone(),
        },
    );
    let callback_uri = format!(
        "/auth/callback?code={}&state={}",
        urlencoding_encode(&code),
        urlencoding_encode(&query["state"])
    );
    app.clone()
        .oneshot(
            Request::builder()
                .uri(callback_uri)
                .header(header::COOKIE, format!("aumn_cal_oidc={oidc_cookie}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

fn urlencoding_encode(input: &str) -> String {
    url::form_urlencoded::byte_serialize(input.as_bytes()).collect()
}

#[tokio::test]
async fn access_oidc_persists_30d_cookie_survives_restart_enforces_csrf_and_keeps_cli_mcp_ics() {
    let (idp, base) = start_mock_idp().await;
    let config = build_config(&base);
    let db = Db::open(":memory:".as_ref()).unwrap();
    let (app_state, _) = App::new(db.clone(), config.clone()).unwrap();
    let app = server::router(app_state);

    // 1. Unauthenticated `/` redirects to `/auth/login`; `/v1/*` and `/v1/sync/stream` return 401.
    let home = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(home.status(), StatusCode::FOUND);
    assert_eq!(home.headers()[header::LOCATION], "/auth/login");

    let unauth_api = app
        .clone()
        .oneshot(Request::builder().uri("/v1/agenda").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth_api.status(), StatusCode::UNAUTHORIZED);

    let unauth_sse = app
        .clone()
        .oneshot(Request::builder().uri("/v1/sync/stream").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth_sse.status(), StatusCode::UNAUTHORIZED);

    // 2. Unauthorized email is rejected with 403 and creates zero session rows.
    let denied = login_as(&app, &idp, "intruder@gmail.com").await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let count: i64 = db
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM web_sessions", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(count, 0);

    // 3. Authorized email completes PKCE + RS256 JWKS validation and receives 30-day HttpOnly cookie.
    let ok_login = login_as(&app, &idp, "Hznuzc@gmail.com").await;
    assert_eq!(ok_login.status(), StatusCode::FOUND);
    assert_eq!(ok_login.headers()[header::LOCATION], "/");
    let raw_set_cookie = ok_login
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|s| s.starts_with("aumn_cal_session="))
        .unwrap()
        .to_owned();
    assert!(raw_set_cookie.contains("Max-Age=2592000"));
    assert!(raw_set_cookie.contains("HttpOnly"));
    assert!(raw_set_cookie.contains("SameSite=Lax"));
    let session_cookie = extract_cookie(ok_login.headers(), "aumn_cal_session").unwrap();
    let cookie_header = format!("aumn_cal_session={session_cookie}");

    // Ensure raw token is never stored in SQLite (only SHA-256 hash).
    let stored_hash: String = db
        .read(|conn| Ok(conn.query_row("SELECT token_hash FROM web_sessions", [], |r| r.get(0))?))
        .unwrap();
    assert_ne!(stored_hash, session_cookie);

    // 4. Restarting the app (new App::new over same SQLite DB) preserves the persistent session!
    let (restarted_state, _) = App::new(db.clone(), config.clone()).unwrap();
    let app = server::router(restarted_state);

    let authed_home = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, &cookie_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authed_home.status(), StatusCode::OK);

    let session_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/auth/session")
                .header(header::COOKIE, &cookie_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(session_resp.status(), StatusCode::OK);
    let session_body: Value = serde_json::from_slice(
        &to_bytes(session_resp.into_body(), 65536).await.unwrap(),
    )
    .unwrap();
    assert_eq!(session_body["email"], "hznuzc@gmail.com");

    // SSE `/v1/sync/stream` works with session cookie and no Bearer token.
    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/sync/stream")
                .header(header::COOKIE, &cookie_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert!(
        sse_resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );

    // 5. CSRF protection on cookie-authenticated mutations.
    let csrf_missing = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/todos")
                .header(header::COOKIE, &cookie_header)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"title":"csrf"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(csrf_missing.status(), StatusCode::FORBIDDEN);

    let csrf_bad_origin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/todos")
                .header(header::COOKIE, &cookie_header)
                .header("x-cal-request", "1")
                .header(header::ORIGIN, "https://evil.example")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"title":"csrf"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(csrf_bad_origin.status(), StatusCode::FORBIDDEN);

    let valid_create = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/todos")
                .header(header::COOKIE, &cookie_header)
                .header("x-cal-request", "1")
                .header(header::ORIGIN, "http://localhost:18082")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"title":"持久会话新建待办"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(valid_create.status(), StatusCode::CREATED);

    // 6. Non-web endpoints: MCP rejects cookies (401) and works with Bearer; Bearer API & ICS feed work.
    let mcp_cookie = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header(header::COOKIE, &cookie_header)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mcp_cookie.status(), StatusCode::UNAUTHORIZED);

    let mcp_bearer = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header(header::AUTHORIZATION, "Bearer agent-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mcp_bearer.status(), StatusCode::OK);

    let cli_bearer = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/agenda")
                .header(header::AUTHORIZATION, "Bearer human-test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cli_bearer.status(), StatusCode::OK);

    let ics_feed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ics/feed-test/calendar.ics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ics_feed.status(), StatusCode::OK);

    // 7. Active logout revokes session immediately and forces `prompt=login` on next `/` visit.
    let logout_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/logout")
                .header(header::COOKIE, &cookie_header)
                .header("x-cal-request", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout_resp.status(), StatusCode::OK);
    let reauth_cookie = extract_cookie(logout_resp.headers(), "aumn_cal_reauth").unwrap();
    assert_eq!(reauth_cookie, "1");

    let revoked_api = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/agenda")
                .header(header::COOKIE, &cookie_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked_api.status(), StatusCode::UNAUTHORIZED);

    let post_logout_home = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::COOKIE, "aumn_cal_reauth=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post_logout_home.status(), StatusCode::FOUND);
    assert_eq!(
        post_logout_home.headers()[header::LOCATION],
        "/auth/login?prompt=login"
    );

    // 8. Expired session requires re-login.
    let second_login = login_as(&app, &idp, "hznuzc@gmail.com").await;
    let second_cookie = extract_cookie(second_login.headers(), "aumn_cal_session").unwrap();
    db.write(|tx| {
        tx.execute("UPDATE web_sessions SET expires_at_ms = 0", [])?;
        Ok(())
    })
    .unwrap();
    let expired_api = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/agenda")
                .header(header::COOKIE, format!("aumn_cal_session={second_cookie}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(expired_api.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn two_profiles_bound_to_distinct_https_domains_isolate_sessions_origins_and_data() {
    let (idp, base) = start_mock_idp().await;

    let build_domain_profile = |domain: &str, email: &str, human_tok: &str| {
        let mut cfg = build_config(&base);
        cfg.tokens = Tokens {
            human: Some(human_tok.into()),
            agent: Some(format!("{human_tok}-agent")),
            ics: Some(format!("{human_tok}-ics")),
        };
        cfg.mcp_origins = vec![format!("https://{domain}")];
        cfg.access.redirect_uri = Some(Url::parse(&format!("https://{domain}/auth/callback")).unwrap());
        cfg.access.logout_url = Some(Url::parse(&format!("https://{domain}/cf-logout")).unwrap());
        cfg.access.allowed_emails = vec![email.into()];
        let db = Db::open(":memory:".as_ref()).unwrap();
        let (state, _) = App::new(db, cfg).unwrap();
        server::router(state)
    };

    let app_personal = build_domain_profile(
        "cal.aumnertic.test",
        "personal@aumnertic.test",
        "personal-tok",
    );
    let app_work = build_domain_profile(
        "cal-work.aumnertic.test",
        "work@aumnertic.test",
        "work-tok",
    );

    let login_https = |app: Router, email: &'static str| {
        let idp = idp.clone();
        async move {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri("/auth/login").body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::FOUND);
            let oidc_cookie = extract_cookie(resp.headers(), "__Host-aumn_cal_oidc").unwrap();
            let location = Url::parse(resp.headers()[header::LOCATION].to_str().unwrap()).unwrap();
            let query: HashMap<String, String> = location.query_pairs().into_owned().collect();
            let code = format!("code-{}", uuid::Uuid::new_v4());
            idp.codes.lock().unwrap().insert(
                code.clone(),
                IssuedCode {
                    email: email.into(),
                    nonce: query["nonce"].clone(),
                    challenge: query["code_challenge"].clone(),
                    redirect_uri: query["redirect_uri"].clone(),
                },
            );
            let callback_uri = format!(
                "/auth/callback?code={}&state={}",
                urlencoding_encode(&code),
                urlencoding_encode(&query["state"])
            );
            let cb = app
                .oneshot(
                    Request::builder()
                        .uri(callback_uri)
                        .header(header::COOKIE, format!("__Host-aumn_cal_oidc={oidc_cookie}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(cb.status(), StatusCode::FOUND);
            let set_cookie = cb
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .map(|v| v.to_str().unwrap())
                .find(|s| s.starts_with("__Host-aumn_cal_session="))
                .unwrap();
            assert!(set_cookie.contains("Secure"));
            assert!(!set_cookie.to_ascii_lowercase().contains("domain="));
            extract_cookie(cb.headers(), "__Host-aumn_cal_session").unwrap()
        }
    };

    let cookie_personal = login_https(app_personal.clone(), "personal@aumnertic.test").await;
    let cookie_work = login_https(app_work.clone(), "work@aumnertic.test").await;

    // Session cookie from domain A is rejected on domain B.
    let cross_session = app_work
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/todos")
                .header(header::COOKIE, format!("__Host-aumn_cal_session={cookie_personal}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_session.status(), StatusCode::UNAUTHORIZED);

    // Cross-domain Origin on state-changing request is blocked by CSRF check.
    let cross_origin = app_work
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/todos")
                .header(header::COOKIE, format!("__Host-aumn_cal_session={cookie_work}"))
                .header("x-cal-request", "1")
                .header(header::ORIGIN, "https://cal.aumnertic.test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"title":"Wrong origin"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);

    // Valid same-origin writes stay strictly isolated per profile database.
    let ok_personal = app_personal
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/todos")
                .header(header::COOKIE, format!("__Host-aumn_cal_session={cookie_personal}"))
                .header("x-cal-request", "1")
                .header(header::ORIGIN, "https://cal.aumnertic.test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"title":"Personal item"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_personal.status(), StatusCode::CREATED);

    let work_todos_resp = app_work
        .oneshot(
            Request::builder()
                .uri("/v1/todos")
                .header(header::COOKIE, format!("__Host-aumn_cal_session={cookie_work}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(work_todos_resp.status(), StatusCode::OK);
    let work_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(work_todos_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(work_body["todos"].as_array().unwrap().is_empty());
}
