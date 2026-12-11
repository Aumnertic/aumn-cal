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
    pub access: Access,
    pub google: Google,
    pub workdays: Workdays,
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
            access: Access::default(),
            google: Google::default(),
            workdays: Workdays::default(),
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
        config.access.client_id = env("AUMN_CAL_ACCESS_CLIENT_ID");
        config.access.client_secret = env("AUMN_CAL_ACCESS_CLIENT_SECRET");
        if env("AUMN_CAL_LOCAL_DEV").is_some_and(|v| matches!(v.as_str(), "1" | "true")) {
            config.access.local_dev = true;
        }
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
        self.access.validate(self.listen)?;
        self.workdays.validate()?;
        self.google.validate()
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Access {
    pub enabled: bool,
    pub local_dev: bool,
    pub team_domain: String,
    pub redirect_uri: Option<Url>,
    pub allowed_emails: Vec<String>,
    pub session_ttl_hours: u64,
    pub issuer: Option<String>,
    pub authorization_url: Option<Url>,
    pub token_url: Option<Url>,
    pub jwks_url: Option<Url>,
    pub logout_url: Option<Url>,
    #[serde(skip)]
    pub client_id: Option<String>,
    #[serde(skip)]
    pub client_secret: Option<String>,
}

impl Default for Access {
    fn default() -> Self {
        Self {
            enabled: false,
            local_dev: false,
            team_domain: String::new(),
            redirect_uri: None,
            allowed_emails: Vec::new(),
            session_ttl_hours: 720,
            issuer: None,
            authorization_url: None,
            token_url: None,
            jwks_url: None,
            logout_url: None,
            client_id: None,
            client_secret: None,
        }
    }
}

pub struct AccessEndpoints {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: Url,
    pub origin: String,
    pub issuer: String,
    pub authorization_url: Url,
    pub token_url: Url,
    pub jwks_url: Url,
    pub logout_url: Option<Url>,
    pub secure_cookie: bool,
    pub session_ttl_secs: u64,
}

impl Access {
    pub fn allows_email(&self, email: &str) -> bool {
        let candidate = email.trim();
        !candidate.is_empty()
            && self
                .allowed_emails
                .iter()
                .any(|allowed| allowed.trim().eq_ignore_ascii_case(candidate))
    }

    pub fn endpoints(&self) -> Result<AccessEndpoints> {
        let client_id = self
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .context("AUMN_CAL_ACCESS_CLIENT_ID is required when access.enabled is true")?
            .to_owned();
        let client_secret = self
            .client_secret
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .context("AUMN_CAL_ACCESS_CLIENT_SECRET is required when access.enabled is true")?
            .to_owned();
        let redirect_uri = self
            .redirect_uri
            .clone()
            .context("access.redirect_uri is required when access.enabled is true")?;
        validate_endpoint_url(&redirect_uri, "Access redirect_uri")?;
        ensure!(
            redirect_uri.path() == "/auth/callback" && redirect_uri.query().is_none(),
            "access.redirect_uri must point to /auth/callback without query parameters"
        );
        let team = self.team_domain.trim().trim_end_matches('/');
        let issuer = match self.issuer.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            Some(issuer) => issuer.trim_end_matches('/').to_owned(),
            None => {
                ensure!(
                    !team.is_empty()
                        && !team.contains('/')
                        && team
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
                    "access.team_domain must be a valid Cloudflare Access hostname"
                );
                format!("https://{team}/cdn-cgi/access/sso/oidc/{client_id}")
            }
        };
        let parse_or = |override_url: &Option<Url>, suffix: &str, label: &str| -> Result<Url> {
            let url = match override_url {
                Some(url) => url.clone(),
                None => Url::parse(&format!("{issuer}/{suffix}"))
                    .with_context(|| format!("build Access {label} URL"))?,
            };
            validate_endpoint_url(&url, label)?;
            Ok(url)
        };
        let authorization_url = parse_or(&self.authorization_url, "authorization", "Access authorization_url")?;
        let token_url = parse_or(&self.token_url, "token", "Access token_url")?;
        let jwks_url = parse_or(&self.jwks_url, "jwks", "Access jwks_url")?;
        let logout_url = match &self.logout_url {
            Some(url) => {
                validate_endpoint_url(url, "Access logout_url")?;
                Some(url.clone())
            }
            None if !team.is_empty() => {
                let url = Url::parse(&format!("https://{team}/cdn-cgi/access/logout"))
                    .context("build Access logout URL")?;
                validate_endpoint_url(&url, "Access logout_url")?;
                Some(url)
            }
            None => None,
        };
        ensure!(
            (1..=8760).contains(&self.session_ttl_hours),
            "access.session_ttl_hours must be between 1 and 8760"
        );
        let secure_cookie = redirect_uri.scheme() == "https";
        let origin = redirect_uri.origin().ascii_serialization();
        Ok(AccessEndpoints {
            client_id,
            client_secret,
            redirect_uri,
            origin,
            issuer,
            authorization_url,
            token_url,
            jwks_url,
            logout_url,
            secure_cookie,
            session_ttl_secs: self.session_ttl_hours * 3600,
        })
    }

    fn validate(&self, listen: SocketAddr) -> Result<()> {
        if self.local_dev {
            ensure!(
                !self.enabled,
                "access.local_dev cannot be combined with access.enabled"
            );
            ensure!(
                listen.ip().is_loopback(),
                "access.local_dev requires a loopback listen address"
            );
        }
        if !self.enabled {
            return Ok(());
        }
        ensure!(
            !self.allowed_emails.is_empty(),
            "access.allowed_emails must list at least one authorized email"
        );
        for email in &self.allowed_emails {
            let trimmed = email.trim();
            let valid = trimmed
                .split_once('@')
                .is_some_and(|(local, domain)| !local.is_empty() && domain.contains('.'));
            ensure!(valid, "invalid email in access.allowed_emails");
        }
        self.endpoints()?;
        Ok(())
    }
}

fn validate_endpoint_url(url: &Url, label: &str) -> Result<()> {
    ensure!(
        url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))),
        "{label} must use HTTPS or loopback HTTP"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "{label} must not include userinfo or fragment"
    );
    Ok(())
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Google {
    pub enabled: bool,
    pub calendar: String,
    /// Calendars mirrored down only, such as public holidays. Their events are never pushed.
    pub readonly_calendars: Vec<String>,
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
            readonly_calendars: Vec::new(),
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
    pub fn is_readonly(&self, calendar: &str) -> bool {
        self.readonly_calendars.iter().any(|id| id == calendar)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.calendar.trim().is_empty(),
            "Google calendar ID is empty"
        );
        let mut calendars = BTreeSet::from([self.calendar.as_str()]);
        for id in &self.readonly_calendars {
            ensure!(!id.trim().is_empty(), "empty Google read-only calendar ID");
            ensure!(
                calendars.insert(id.as_str()),
                "each Google read-only calendar must be listed once and differ from google.calendar"
            );
        }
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

/// Official holidays and make-up workdays, fetched per year from a JSON file
/// in the NateScarlet/holiday-cn format. `{year}` in `url` is replaced by the year.
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Workdays {
    pub enabled: bool,
    pub url: String,
}

impl Default for Workdays {
    fn default() -> Self {
        Self {
            enabled: false,
            url: "https://raw.githubusercontent.com/NateScarlet/holiday-cn/master/{year}.json"
                .into(),
        }
    }
}

impl Workdays {
    pub fn url_for(&self, year: i16) -> Result<Url> {
        Url::parse(&self.url.replace("{year}", &year.to_string())).context("invalid workdays URL")
    }

    fn validate(&self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        ensure!(
            self.url.contains("{year}"),
            "workdays.url must contain {{year}}"
        );
        validate_endpoint_url(&self.url_for(2027)?, "workdays.url")
    }
}

pub fn http_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
}
