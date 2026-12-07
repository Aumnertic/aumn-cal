use crate::auth::Tokens;
use anyhow::{Context, Result, ensure};
use jiff::tz::TimeZone;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

pub const CONFIG_PATH: &str = "/etc/aumn-cal/cal.toml";

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub socket: PathBuf,
    pub database: PathBuf,
    pub timezone: String,
    pub mcp_origins: Vec<String>,
    pub google: Google,
    #[serde(skip)]
    pub tokens: Tokens,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:18082".parse().unwrap(),
            socket: "/run/aumn-cal/cald.sock".into(),
            database: "/var/lib/aumn-cal/cal.db".into(),
            timezone: "Asia/Shanghai".into(),
            mcp_origins: Vec::new(),
            google: Google::default(),
            tokens: Tokens::default(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let mut config: Self = match std::fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && path == Path::new(CONFIG_PATH) =>
            {
                Self::default()
            }
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        config.tokens = Tokens::from_env();
        config.google.client_id = env("AUMN_CAL_GOOGLE_CLIENT_ID");
        config.google.client_secret = env("AUMN_CAL_GOOGLE_CLIENT_SECRET");
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        TimeZone::get(&self.timezone).context("invalid IANA timezone")?;
        self.tokens.validate()?;
        for origin in &self.mcp_origins {
            let url = Url::parse(origin).context("invalid MCP Origin")?;
            ensure!(
                url.origin().ascii_serialization() == *origin,
                "MCP allowlist entries must be serialized origins"
            );
        }
        self.google.validate()
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Google {
    pub enabled: bool,
    pub calendar: String,
    pub task_lists: BTreeMap<String, String>,
    pub webhook_url: Option<Url>,
    pub oauth_file: PathBuf,
    pub calendar_api: Url,
    pub tasks_api: Url,
    pub authorization_url: Url,
    pub token_url: Url,
    #[serde(skip)]
    pub client_id: Option<String>,
    #[serde(skip)]
    pub client_secret: Option<String>,
}

impl Default for Google {
    fn default() -> Self {
        Self {
            enabled: false,
            calendar: "primary".into(),
            task_lists: [("inbox".into(), "@default".into())].into(),
            webhook_url: None,
            oauth_file: "/var/lib/aumn-cal/google_oauth.json".into(),
            calendar_api: "https://www.googleapis.com/calendar/v3/".parse().unwrap(),
            tasks_api: "https://tasks.googleapis.com/tasks/v1/".parse().unwrap(),
            authorization_url: "https://accounts.google.com/o/oauth2/v2/auth"
                .parse()
                .unwrap(),
            token_url: "https://oauth2.googleapis.com/token".parse().unwrap(),
            client_id: None,
            client_secret: None,
        }
    }
}

impl Google {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.calendar.trim().is_empty(),
            "Google calendar ID is empty"
        );
        let mut ids = BTreeSet::new();
        for (slug, remote) in &self.task_lists {
            ensure!(
                !slug.trim().is_empty() && !remote.trim().is_empty(),
                "empty Google task list mapping"
            );
            ensure!(
                ids.insert(remote),
                "each Google task list must map to a unique local list"
            );
        }
        if let Some(url) = &self.webhook_url {
            ensure!(
                url.scheme() == "https"
                    && url.path() == "/webhooks/google-cal"
                    && url.query().is_none(),
                "Google webhook URL must use HTTPS and /webhooks/google-cal"
            );
        }
        for url in [
            &self.calendar_api,
            &self.tasks_api,
            &self.token_url,
            &self.authorization_url,
        ] {
            ensure!(
                url.scheme() == "https"
                    || (url.scheme() == "http"
                        && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))),
                "Google endpoints must use HTTPS or loopback HTTP"
            );
            ensure!(
                url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
                "Google endpoint must not include userinfo or fragment"
            );
        }
        Ok(())
    }
}

pub fn http_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
}
