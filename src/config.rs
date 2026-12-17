use crate::auth::Tokens;
use anyhow::{Context, Result, bail, ensure};
use jiff::tz::TimeZone;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

pub const DEFAULT_PROFILES_REL: &str = ".aumn/cal/profiles";
pub const CONFIG_FILE_NAME: &str = "cal.toml";
pub const SECRETS_FILE_NAME: &str = "secrets.env";

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub listen: Option<SocketAddr>,
    pub socket: PathBuf,
    pub database: PathBuf,
    pub timezone: String,
    pub mcp_origins: Vec<String>,
    pub access: Access,
    pub google: Google,
    pub workdays: Workdays,
    #[serde(skip)]
    pub tokens: Tokens,
    #[serde(skip)]
    pub cli_token: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: None,
            socket: "cald.sock".into(),
            database: "cal.db".into(),
            timezone: "Asia/Shanghai".into(),
            mcp_origins: Vec::new(),
            access: Access::default(),
            google: Google::default(),
            workdays: Workdays::default(),
            tokens: Tokens::default(),
            cli_token: None,
        }
    }
}

pub fn validate_profile_name(raw: &str) -> Result<&str> {
    ensure!(
        !raw.is_empty() && raw.len() <= 64,
        "profile name must be 1..=64 characters"
    );
    let mut bytes = raw.bytes();
    let first = bytes.next().unwrap();
    ensure!(
        first.is_ascii_alphanumeric()
            && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
        "invalid profile name {raw:?}: must start with an ASCII letter or digit and contain only [a-zA-Z0-9_-]"
    );
    Ok(raw)
}

pub fn expand_tilde(path: &Path) -> Result<PathBuf> {
    if path == Path::new("~") {
        return home_dir();
    }
    if let Ok(rest) = path.strip_prefix("~") {
        return Ok(home_dir()?.join(rest));
    }
    Ok(path.to_path_buf())
}

fn home_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .context("HOME is not set; specify --profiles-dir (AUMN_CAL_PROFILES_DIR) or --config")?;
    ensure!(home.is_absolute(), "HOME must be an absolute path");
    Ok(home)
}

pub fn resolve_profiles_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    let raw = if let Some(dir) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        expand_tilde(dir)?
    } else if let Some(dir) = env("AUMN_CAL_PROFILES_DIR") {
        expand_tilde(Path::new(&dir))?
    } else {
        home_dir()?.join(DEFAULT_PROFILES_REL)
    };
    std::path::absolute(&raw).with_context(|| format!("resolve profiles dir {}", raw.display()))
}

pub fn profile_dir(profiles_dir: Option<&Path>, profile: &str) -> Result<PathBuf> {
    let name = validate_profile_name(profile)?;
    Ok(resolve_profiles_dir(profiles_dir)?.join(name))
}

pub fn profile_config_path(profiles_dir: Option<&Path>, profile: &str) -> Result<PathBuf> {
    Ok(profile_dir(profiles_dir, profile)?.join(CONFIG_FILE_NAME))
}

pub struct InitializedProfile {
    pub profile_dir: PathBuf,
    pub config_path: PathBuf,
    pub secrets_path: PathBuf,
    pub listen: SocketAddr,
    pub timezone: String,
}

pub fn initialize_profile(
    config_path: &Path,
    listen: SocketAddr,
    timezone: &str,
) -> Result<InitializedProfile> {
    use ring::rand::{SecureRandom, SystemRandom};
    use std::os::unix::fs::DirBuilderExt;

    TimeZone::get(timezone).context("invalid IANA timezone")?;
    let expanded = expand_tilde(config_path)?;
    let abs_config = std::path::absolute(&expanded)
        .with_context(|| format!("resolve {}", config_path.display()))?;
    let dir = abs_config
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("config path must have a parent directory")?;
    ensure!(
        !abs_config.exists(),
        "config already exists at {}",
        abs_config.display()
    );
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o710)
        .create(dir)
        .with_context(|| format!("create {}", dir.display()))?;

    let secrets_path = dir.join(SECRETS_FILE_NAME);
    if !secrets_path.exists() {
        let rng = SystemRandom::new();
        let gen_hex = || -> Result<String> {
            let mut bytes = [0u8; 32];
            rng.fill(&mut bytes)
                .map_err(|_| anyhow::anyhow!("CSPRNG failed"))?;
            let mut hex = String::with_capacity(64);
            for b in bytes {
                use std::fmt::Write as _;
                let _ = write!(hex, "{b:02x}");
            }
            Ok(hex)
        };
        let secrets_text = format!(
            "# Self-contained profile secrets (mode 0600).\n\
             AUMN_CAL_HUMAN_TOKEN={}\n\
             AUMN_CAL_AGENT_TOKEN={}\n\
             AUMN_CAL_ICS_TOKEN={}\n\n\
             # Cloudflare Access SaaS OIDC client credentials for browser login.\n\
             AUMN_CAL_ACCESS_CLIENT_ID=\n\
             AUMN_CAL_ACCESS_CLIENT_SECRET=\n\n\
             # Desktop OAuth client credentials from Google Cloud.\n\
             AUMN_CAL_GOOGLE_CLIENT_ID=\n\
             AUMN_CAL_GOOGLE_CLIENT_SECRET=\n",
            gen_hex()?,
            gen_hex()?,
            gen_hex()?,
        );
        write_private_noclobber(&secrets_path, secrets_text.as_bytes())?;
    }

    let config_text = format!(
        "listen = \"{listen}\"\n\
         socket = \"cald.sock\"\n\
         database = \"cal.db\"\n\
         timezone = {timezone:?}\n\
         mcp_origins = []\n\n\
         [access]\n\
         enabled = false\n\
         # team_domain = \"your-team.cloudflareaccess.com\"\n\
         # redirect_uri = \"https://cal.example.com/auth/callback\"\n\
         # allowed_emails = [\"you@example.com\"]\n\
         session_ttl_hours = 720\n\n\
         [google]\n\
         enabled = false\n\
         calendar = \"primary\"\n\
         oauth_file = \"google_oauth.json\"\n\
         # webhook_url = \"https://cal.example.com/webhooks/google-cal\"\n\n\
         [google.task_lists]\n\
         inbox = \"@default\"\n\n\
         [workdays]\n\
         enabled = false\n"
    );
    write_private_noclobber(&abs_config, config_text.as_bytes())?;
    let _ = std::fs::File::open(dir).and_then(|f| f.sync_all());

    Ok(InitializedProfile {
        profile_dir: dir.to_path_buf(),
        config_path: abs_config,
        secrets_path,
        listen,
        timezone: timezone.to_owned(),
    })
}

fn write_private_noclobber(target: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let parent = target
        .parent()
        .context("target file must have a parent directory")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(target)
        .map(|_| ())
        .map_err(|err| anyhow::Error::new(err.error).context(format!("write {}", target.display())))
}

fn resolve_in(base_dir: &Path, path: &Path) -> Result<PathBuf> {
    let expanded = expand_tilde(path)?;
    Ok(if expanded.is_absolute() {
        expanded
    } else {
        base_dir.join(expanded)
    })
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let expanded = expand_tilde(path)?;
        let abs_path = std::path::absolute(&expanded)
            .with_context(|| format!("resolve {}", path.display()))?;
        let base_dir = abs_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .context("config file path must have a parent directory")?;
        let text = std::fs::read_to_string(&abs_path)
            .with_context(|| format!("read {}", abs_path.display()))?;
        let mut config: Self =
            toml::from_str(&text).with_context(|| format!("parse {}", abs_path.display()))?;
        config.socket = resolve_in(base_dir, &config.socket)?;
        config.database = resolve_in(base_dir, &config.database)?;
        config.google.oauth_file = resolve_in(base_dir, &config.google.oauth_file)?;

        let file_secrets = read_secrets_env(&base_dir.join(SECRETS_FILE_NAME))?;
        let lookup = |name: &str| {
            env(name).or_else(|| {
                file_secrets
                    .get(name)
                    .filter(|v| !v.is_empty())
                    .cloned()
            })
        };

        config.tokens = Tokens {
            human: lookup("AUMN_CAL_HUMAN_TOKEN"),
            agent: lookup("AUMN_CAL_AGENT_TOKEN"),
            ics: lookup("AUMN_CAL_ICS_TOKEN"),
        };
        config.cli_token = lookup("AUMN_CAL_TOKEN");
        config.access.client_id = lookup("AUMN_CAL_ACCESS_CLIENT_ID");
        config.access.client_secret = lookup("AUMN_CAL_ACCESS_CLIENT_SECRET");
        if lookup("AUMN_CAL_LOCAL_DEV").is_some_and(|v| matches!(v.as_str(), "1" | "true")) {
            config.access.local_dev = true;
        }
        config.google.client_id = lookup("AUMN_CAL_GOOGLE_CLIENT_ID");
        config.google.client_secret = lookup("AUMN_CAL_GOOGLE_CLIENT_SECRET");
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

pub fn read_secrets_env(path: &Path) -> Result<BTreeMap<String, String>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    ensure!(!raw.contains('\0'), "invalid NUL byte in {}", path.display());
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let mut vars = BTreeMap::new();
    for (idx, raw_line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = match line.strip_prefix("export") {
            Some(rest) if rest.starts_with(|c: char| c.is_ascii_whitespace()) => rest.trim_start(),
            _ => line,
        };
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            bail!("invalid syntax in {} at line {line_no}", path.display());
        };
        let key = raw_key.trim();
        let valid_key = !key.is_empty()
            && key
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid_key {
            bail!("invalid variable name in {} at line {line_no}", path.display());
        }
        let value = parse_env_value(raw_val, path, line_no)?;
        vars.insert(key.to_owned(), value);
    }
    Ok(vars)
}

fn parse_env_value(raw: &str, path: &Path, line_no: usize) -> Result<String> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if let Some(rest) = trimmed.strip_prefix('\'') {
        let Some((val, tail)) = rest.split_once('\'') else {
            bail!("unterminated quote in {} at line {line_no}", path.display());
        };
        let tail = tail.trim_start();
        if !tail.is_empty() && !tail.starts_with('#') {
            bail!("unexpected trailing characters in {} at line {line_no}", path.display());
        }
        return Ok(val.to_owned());
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            match ch {
                '"' => {
                    closed = true;
                    break;
                }
                '\\' => {
                    let Some(esc) = chars.next() else {
                        bail!("unterminated escape in {} at line {line_no}", path.display());
                    };
                    match esc {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '"' | '\\' | '$' | '`' => out.push(esc),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                }
                other => out.push(other),
            }
        }
        if !closed {
            bail!("unterminated quote in {} at line {line_no}", path.display());
        }
        let tail = chars.as_str().trim_start();
        if !tail.is_empty() && !tail.starts_with('#') {
            bail!("unexpected trailing characters in {} at line {line_no}", path.display());
        }
        return Ok(out);
    }
    let mut end = trimmed.len();
    for (i, ch) in trimmed.char_indices() {
        if ch == '#' && i > 0 && trimmed.as_bytes()[i - 1].is_ascii_whitespace() {
            end = i;
            break;
        }
    }
    if trimmed.starts_with('#') {
        return Ok(String::new());
    }
    Ok(trimmed[..end].trim_end().to_owned())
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

    fn validate(&self, listen: Option<SocketAddr>) -> Result<()> {
        if self.local_dev {
            ensure!(
                !self.enabled,
                "access.local_dev cannot be combined with access.enabled"
            );
            if let Some(listen) = listen {
                ensure!(
                    listen.ip().is_loopback(),
                    "access.local_dev requires a loopback listen address"
                );
            }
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
            oauth_file: "google_oauth.json".into(),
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
