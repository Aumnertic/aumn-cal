use crate::{auth, config::Google, db};
use anyhow::{Context, Result, anyhow, ensure};
use axum::{
    Router,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::oneshot};
use uuid::Uuid;

const SCOPES: &str =
    "https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/tasks";

#[derive(Clone, Serialize, Deserialize)]
struct Credentials {
    access_token: String,
    refresh_token: String,
    expires_at_ms: i64,
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: i64,
}

#[derive(Clone)]
pub struct OAuth {
    google: Google,
    client: reqwest::Client,
}

impl OAuth {
    pub fn new(google: Google, client: reqwest::Client) -> Self {
        Self { google, client }
    }

    fn client_secrets(&self) -> Result<(&str, &str)> {
        Ok((
            self.google
                .client_id
                .as_deref()
                .context("AUMN_CAL_GOOGLE_CLIENT_ID is required")?,
            self.google
                .client_secret
                .as_deref()
                .context("AUMN_CAL_GOOGLE_CLIENT_SECRET is required")?,
        ))
    }

    pub async fn access_token(&self, rejected: Option<&str>) -> Result<String> {
        let path = &self.google.oauth_file;
        let current = load(path)?;
        if usable(current.as_ref(), rejected) {
            return Ok(current.unwrap().access_token);
        }
        let (id, secret) = self.client_secrets()?;
        let _lock = lock(path).await?;
        let current =
            load(path)?.context("Google authorization missing; run aumn-cal auth login")?;
        if usable(Some(&current), rejected) {
            return Ok(current.access_token);
        }
        let reply = self
            .exchange(&[
                ("grant_type", "refresh_token"),
                ("client_id", id),
                ("client_secret", secret),
                ("refresh_token", &current.refresh_token),
            ])
            .await?;
        let credentials = reply.credentials(Some(current.refresh_token))?;
        save(path, &credentials)?;
        Ok(credentials.access_token)
    }

    async fn exchange(&self, form: &[(&str, &str)]) -> Result<TokenReply> {
        let reply = self
            .client
            .post(self.google.token_url.clone())
            .form(form)
            .send()
            .await
            .map_err(|error| error.without_url())
            .context("request Google OAuth token")?;
        if !reply.status().is_success() {
            let status = reply.status();
            let body: serde_json::Value = reply.json().await.unwrap_or_default();
            let reason = match body["error"].as_str() {
                Some("invalid_grant") => "invalid_grant; reauthorize with aumn-cal auth login",
                Some("invalid_client") => "invalid_client; check the Google OAuth client settings",
                _ => "token exchange rejected",
            };
            return Err(anyhow!("Google OAuth {status}: {reason}"));
        }
        reply
            .json()
            .await
            .map_err(|error| error.without_url())
            .context("decode Google OAuth token")
    }

    pub async fn login(&self, port: u16) -> Result<()> {
        let (id, secret) = self.client_secrets()?;
        if let Some(parent) = self
            .google
            .oauth_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .context("bind OAuth loopback callback")?;
        let redirect = format!(
            "http://127.0.0.1:{}/oauth2/callback",
            listener.local_addr()?.port()
        );
        let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = Uuid::new_v4().to_string();
        let mut authorize = self.google.authorization_url.clone();
        authorize.query_pairs_mut().extend_pairs([
            ("client_id", id),
            ("redirect_uri", redirect.as_str()),
            ("response_type", "code"),
            ("scope", SCOPES),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        let (send, receive) = oneshot::channel::<Result<String>>();
        let router = Router::new()
            .route("/oauth2/callback", get(callback))
            .with_state(Callback {
                state_hash: auth::hash(&state),
                send: Arc::new(Mutex::new(Some(send))),
            });
        let (shutdown, stop) = oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stop.await;
                })
                .await
        });
        eprintln!("Open this URL to authorize Google Calendar and Tasks:\n{authorize}");
        let result = tokio::time::timeout(Duration::from_secs(300), receive).await;
        let _ = shutdown.send(());
        let code = result.context("Google authorization timed out")??;
        let code = code?;
        let _lock = lock(&self.google.oauth_file).await?;
        let reply = self
            .exchange(&[
                ("grant_type", "authorization_code"),
                ("client_id", id),
                ("client_secret", secret),
                ("code", &code),
                ("code_verifier", &verifier),
                ("redirect_uri", &redirect),
            ])
            .await?;
        save(&self.google.oauth_file, &reply.credentials(None)?)?;
        server.await??;
        Ok(())
    }
}

#[derive(Clone)]
struct Callback {
    state_hash: String,
    send: Arc<Mutex<Option<oneshot::Sender<Result<String>>>>>,
}

#[derive(Deserialize)]
struct Authorization {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(callback): State<Callback>,
    Query(input): Query<Authorization>,
) -> (StatusCode, &'static str) {
    if !input
        .state
        .as_deref()
        .is_some_and(|state| auth::matches_hash(&callback.state_hash, state))
    {
        return (StatusCode::BAD_REQUEST, "Invalid OAuth state.");
    }
    let Some(send) = callback.send.lock().unwrap().take() else {
        return (StatusCode::CONFLICT, "Authorization already handled.");
    };
    if input.error.is_none()
        && let Some(code) = input.code
    {
        let _ = send.send(Ok(code));
        (
            StatusCode::OK,
            "Authorization code received. You may close this window.",
        )
    } else {
        let _ = send.send(Err(anyhow!("Google authorization was denied")));
        (StatusCode::BAD_REQUEST, "Authorization was denied.")
    }
}

impl TokenReply {
    fn credentials(self, previous: Option<String>) -> Result<Credentials> {
        let refresh_token = self
            .refresh_token
            .filter(|token| !token.is_empty())
            .or(previous)
            .context("Google did not issue an offline refresh token")?;
        ensure!(
            !self.access_token.is_empty() && self.expires_in > 0,
            "invalid OAuth token response"
        );
        Ok(Credentials {
            access_token: self.access_token,
            refresh_token,
            expires_at_ms: db::now_ms().saturating_add(self.expires_in.saturating_mul(1000)),
        })
    }
}

fn usable(current: Option<&Credentials>, rejected: Option<&str>) -> bool {
    current.is_some_and(|value| {
        !value.access_token.is_empty()
            && value.expires_at_ms > db::now_ms() + 60_000
            && rejected != Some(value.access_token.as_str())
    })
}

fn load(path: &Path) -> Result<Option<Credentials>> {
    use std::io::Read;
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open Google OAuth credentials"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
        "Google OAuth credentials must be a private file (0600)"
    );
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(Some(
        serde_json::from_slice(&data).context("decode Google OAuth credentials")?,
    ))
}

fn save(path: &Path, credentials: &Credentials) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temp, credentials)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .context("persist Google OAuth credentials")?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

async fn lock(path: &Path) -> Result<File> {
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock_path = PathBuf::from(lock_path);
    tokio::task::spawn_blocking(move || {
        let file = db::lock_file(&lock_path).context("open Google OAuth lock")?;
        file.lock().context("lock Google OAuth credentials")?;
        Ok(file)
    })
    .await?
}
