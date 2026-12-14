use crate::{
    config::{self, CONFIG_PATH, Config},
    db,
    sync::oauth::OAuth,
    time, views,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, header};
use hyper_util::rt::TokioIo;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use url::{Position, Url};

#[derive(Parser)]
#[command(version, about = "Local calendar and personal todos")]
pub struct Cli {
    #[arg(long, global = true, env = "AUMN_CAL_CONFIG", default_value = CONFIG_PATH)]
    config: PathBuf,
    #[arg(long, global = true, env = "AUMN_CAL_SOCKET", conflicts_with = "url")]
    socket: Option<PathBuf>,
    #[arg(long, global = true, env = "AUMN_CAL_URL", conflicts_with = "socket")]
    url: Option<Url>,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Serve,
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    Agenda {
        #[arg(long, conflicts_with_all = ["tomorrow", "from", "to"])]
        today: bool,
        #[arg(long, conflicts_with_all = ["from", "to"])]
        tomorrow: bool,
        #[arg(long, requires = "to")]
        from: Option<String>,
        #[arg(long, requires = "from")]
        to: Option<String>,
        #[arg(long)]
        no_todos: bool,
    },
    /// Check a civil date or count working days in a range (up to 366 days).
    Workdays {
        /// Single date (YYYY-MM-DD); use instead of --from and --to.
        #[arg(long, required_unless_present = "from", conflicts_with_all = ["from", "to"])]
        date: Option<String>,
        /// First date to include (YYYY-MM-DD).
        #[arg(long, requires = "to")]
        from: Option<String>,
        /// Exclusive end date (YYYY-MM-DD).
        #[arg(long, requires = "from")]
        to: Option<String>,
    },
    Reminders {
        #[arg(long, default_value_t = 20)]
        within_mins: u32,
    },
    Todos {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        list: Option<String>,
        #[arg(long)]
        goal_id: Option<String>,
        #[arg(long)]
        tracked_item_id: Option<String>,
    },
    Goals {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        horizon: Option<String>,
        #[arg(long)]
        category: Option<String>,
    },
    Goal {
        id: String,
    },
    AddGoal(GoalArgs),
    Tracking {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        goal_id: Option<String>,
        #[arg(long = "query", short = 'q')]
        q: Option<String>,
    },
    GetTracking {
        id: String,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        cursor: Option<String>,
    },
    AddTracking(TrackingArgs),
    TrackUpdate(TrackUpdateArgs),
    AddEvent(EventArgs),
    AddTodo(TodoArgs),
    Propose {
        #[arg(long, value_enum)]
        kind: Kind,
        #[command(flatten)]
        common: CommonArgs,
        #[command(flatten)]
        event: EventOptions,
        #[command(flatten)]
        todo: TodoOptions,
    },
    Confirm(ActionArgs),
    Dismiss(ActionArgs),
    Cancel(ActionArgs),
    Complete(ActionArgs),
    Pause(ActionArgs),
    Archive(ActionArgs),
    Reopen(ActionArgs),
    Restore(ActionArgs),
    ImportIcs {
        path: PathBuf,
        #[arg(long, default_value = "school_ics")]
        source: String,
    },
    Sync {
        #[command(subcommand)]
        command: SyncCommand,
    },
    Backup {
        /// Path of a new SQLite snapshot file.
        destination: PathBuf,
    },
}

#[derive(Subcommand)]
enum AuthCommand {
    Login {
        /// Loopback port for the OAuth callback. 0 selects an available port.
        #[arg(long, default_value_t = 0)]
        callback_port: u16,
    },
}

#[derive(Subcommand)]
enum SyncCommand {
    Now,
    Status,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Event,
    Todo,
    Goal,
    Tracking,
}

#[derive(Args)]
struct ActionArgs {
    id: String,
    #[arg(long, value_enum)]
    kind: Option<Kind>,
    #[arg(long)]
    version: Option<i64>,
    #[arg(long)]
    reason: Option<String>,
}

#[derive(Args)]
struct CommonArgs {
    #[arg(long)]
    title: String,
    #[arg(long)]
    source_ref: Option<String>,
    #[arg(long)]
    external_id: Option<String>,
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(0..=3))]
    priority: u8,
}

#[derive(Args, Default)]
struct EventOptions {
    #[arg(long)]
    start: Option<String>,
    #[arg(long)]
    end: Option<String>,
    #[arg(long)]
    all_day: bool,
    #[arg(long)]
    timezone: Option<String>,
    #[arg(long)]
    description: Option<String>,
    #[arg(long)]
    location: Option<String>,
    #[arg(long)]
    category: Option<String>,
    #[arg(long)]
    event_kind: Option<String>,
    #[arg(long)]
    rrule: Option<String>,
    #[arg(long = "remind-mins")]
    reminders: Vec<u32>,
}

#[derive(Args)]
struct EventArgs {
    #[command(flatten)]
    common: CommonArgs,
    #[command(flatten)]
    event: EventOptions,
}

#[derive(Args, Default)]
struct TodoOptions {
    #[arg(long)]
    due: Option<String>,
    #[arg(long)]
    notes: Option<String>,
    #[arg(long)]
    list: Option<String>,
    #[arg(long)]
    parent_id: Option<String>,
    #[arg(long)]
    scheduled_event_id: Option<String>,
    #[arg(long)]
    goal_id: Option<String>,
    #[arg(long)]
    tracked_item_id: Option<String>,
}

#[derive(Args)]
struct TodoArgs {
    #[command(flatten)]
    common: CommonArgs,
    #[command(flatten)]
    todo: TodoOptions,
}

#[derive(Args)]
struct GoalArgs {
    #[command(flatten)]
    common: CommonArgs,
    #[arg(long)]
    summary: Option<String>,
    #[arg(long)]
    category: Option<String>,
    #[arg(long)]
    horizon: Option<String>,
    #[arg(long)]
    target_date: Option<String>,
}

#[derive(Args)]
struct TrackingArgs {
    #[command(flatten)]
    common: CommonArgs,
    #[arg(long)]
    background: Option<String>,
    #[arg(long)]
    state: Option<String>,
    #[arg(long)]
    goal_id: Option<String>,
    #[arg(long)]
    event_id: Option<String>,
    #[arg(long)]
    todo_id: Option<String>,
    #[arg(long = "ref")]
    refs: Vec<String>,
}

#[derive(Args)]
struct TrackUpdateArgs {
    id: String,
    #[arg(long)]
    state: String,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    description: Option<String>,
    #[arg(long)]
    effective_at: Option<String>,
    #[arg(long)]
    source_ref: Option<String>,
}

impl Cli {
    pub fn serve(&self) -> bool {
        matches!(self.command, Command::Serve)
    }

    pub async fn run(self) -> Result<()> {
        let config = Config::load(&self.config)?;
        match self.command {
            Command::Serve => return crate::server::serve(config).await,
            Command::Auth {
                command: AuthCommand::Login { callback_port },
            } => {
                let oauth = OAuth::new(config.google.clone(), config::http_client().build()?);
                oauth.login(callback_port).await?;
                println!("Google authorization saved.");
                return Ok(());
            }
            Command::Backup { ref destination } => return backup(&config.database, destination),
            _ => {}
        }
        let client = Client::new(&config, self.socket, self.url)?;
        let data = match self.command {
            Command::Agenda {
                tomorrow,
                from,
                to,
                no_todos,
                ..
            } => {
                let query = if tomorrow {
                    let zone = time::zone(&config.timezone)?;
                    Some(views::day_window(&zone, db::now_ms(), 1)?)
                } else if let (Some(from), Some(to)) = (from, to) {
                    let zone = time::zone(&config.timezone)?;
                    Some((time::parse_in(&from, &zone)?, time::parse_in(&to, &zone)?))
                } else {
                    None
                };
                let mut request = client
                    .request(Method::GET, &["v1", "agenda"])
                    .query(&[("include_todos", !no_todos)]);
                if let Some((from, to)) = query {
                    request = request.query(&[("from_ms", from), ("to_ms", to)]);
                }
                Client::send(request).await?
            }
            Command::Workdays { date, from, to } => {
                let (from, to) = match (date, from, to) {
                    (Some(date), None, None) => {
                        let day = time::date(&date)?;
                        (day, day.tomorrow()?)
                    }
                    (None, Some(from), Some(to)) => (time::date(&from)?, time::date(&to)?),
                    _ => bail!("provide either --date or both --from and --to"),
                };
                client.workdays(from, to).await?
            }
            Command::Reminders { within_mins } => {
                Client::send(
                    client
                        .request(Method::GET, &["v1", "reminders", "due"])
                        .query(&[("within_mins", within_mins)]),
                )
                .await?
            }
            Command::Todos {
                status,
                list,
                goal_id,
                tracked_item_id,
            } => {
                let mut request = client.request(Method::GET, &["v1", "todos"]);
                if let Some(status) = status {
                    request = request.query(&[("status", status)]);
                }
                if let Some(list) = list {
                    request = request.query(&[("list_slug", list)]);
                }
                if let Some(gid) = goal_id {
                    request = request.query(&[("goal_id", gid)]);
                }
                if let Some(tid) = tracked_item_id {
                    request = request.query(&[("tracked_item_id", tid)]);
                }
                Client::send(request).await?
            }
            Command::Goals {
                status,
                horizon,
                category,
            } => {
                let mut request = client.request(Method::GET, &["v1", "goals"]);
                if let Some(status) = status {
                    request = request.query(&[("status", status)]);
                }
                if let Some(horizon) = horizon {
                    request = request.query(&[("horizon", horizon)]);
                }
                if let Some(category) = category {
                    request = request.query(&[("category", category)]);
                }
                Client::send(request).await?
            }
            Command::Goal { id } => {
                Client::send(client.request(Method::GET, &["v1", "goals", &id])).await?
            }
            Command::AddGoal(args) => {
                let mut body = args.common.body();
                body["summary"] = json!(args.summary.unwrap_or_default());
                body["category"] = json!(args.category.unwrap_or_else(|| "general".into()));
                body["horizon"] = json!(args.horizon.unwrap_or_else(|| "quarter".into()));
                body["target_date"] = json!(args.target_date);
                client.add(Kind::Goal, false, body).await?
            }
            Command::Tracking {
                status,
                goal_id,
                q,
            } => {
                let mut request = client.request(Method::GET, &["v1", "tracking"]);
                if let Some(status) = status {
                    request = request.query(&[("status", status)]);
                }
                if let Some(gid) = goal_id {
                    request = request.query(&[("goal_id", gid)]);
                }
                if let Some(q) = q {
                    request = request.query(&[("q", q)]);
                }
                Client::send(request).await?
            }
            Command::GetTracking { id, limit, cursor } => {
                let mut request = client.request(Method::GET, &["v1", "tracking", &id]);
                if let Some(limit) = limit {
                    request = request.query(&[("limit", limit)]);
                }
                if let Some(cursor) = cursor {
                    request = request.query(&[("cursor", cursor)]);
                }
                Client::send(request).await?
            }
            Command::AddTracking(args) => {
                let mut body = args.common.body();
                body["background"] = json!(args.background.unwrap_or_default());
                if let Some(st) = args.state {
                    body["current_state"] = json!(st);
                }
                body["goal_id"] = json!(args.goal_id);
                body["event_id"] = json!(args.event_id);
                body["todo_id"] = json!(args.todo_id);
                body["refs"] = json!(args.refs);
                client.add(Kind::Tracking, false, body).await?
            }
            Command::TrackUpdate(args) => {
                let mut body = json!({
                    "current_state": args.state,
                    "title": args.title,
                    "description": args.description.unwrap_or_default(),
                    "source_ref": args.source_ref,
                });
                if let Some(eff) = args.effective_at {
                    let zone = time::zone(&config.timezone)?;
                    body["effective_at_ms"] = json!(time::parse_in(&eff, &zone)?);
                }
                Client::send(
                    client
                        .request(Method::POST, &["v1", "tracking", &args.id, "updates"])
                        .json(&body),
                )
                .await?
            }
            Command::AddEvent(args) => {
                client
                    .add(
                        Kind::Event,
                        false,
                        args.event.body(args.common, &config.timezone)?,
                    )
                    .await?
            }
            Command::AddTodo(args) => {
                client
                    .add(
                        Kind::Todo,
                        false,
                        args.todo.body(args.common, &config.timezone)?,
                    )
                    .await?
            }
            Command::Propose {
                kind,
                common,
                event,
                todo,
            } => {
                let input = match kind {
                    Kind::Event => {
                        ensure!(!todo.has_options(), "todo options require --kind todo");
                        event.body(common, &config.timezone)?
                    }
                    Kind::Todo => {
                        ensure!(!event.has_options(), "event options require --kind event");
                        todo.body(common, &config.timezone)?
                    }
                    Kind::Goal | Kind::Tracking => {
                        bail!("proposals are only supported for --kind event or --kind todo")
                    }
                };
                client.add(kind, true, input).await?
            }
            Command::Confirm(args) => {
                client
                    .action(args, "confirm", &[Kind::Event, Kind::Todo])
                    .await?
            }
            Command::Dismiss(args) => {
                client
                    .action(args, "dismiss", &[Kind::Event, Kind::Todo])
                    .await?
            }
            Command::Cancel(args) => {
                client
                    .action(args, "cancel", &[Kind::Event, Kind::Todo, Kind::Tracking])
                    .await?
            }
            Command::Complete(args) => {
                client
                    .action(args, "complete", &[Kind::Todo, Kind::Goal, Kind::Tracking])
                    .await?
            }
            Command::Pause(args) => {
                client
                    .action(args, "pause", &[Kind::Goal, Kind::Tracking])
                    .await?
            }
            Command::Archive(args) => client.action(args, "archive", &[Kind::Goal]).await?,
            Command::Reopen(args) => {
                client
                    .action(args, "reopen", &[Kind::Todo, Kind::Goal, Kind::Tracking])
                    .await?
            }
            Command::Restore(args) => client.action(args, "restore", &[Kind::Event]).await?,
            Command::ImportIcs { path, source } => {
                let input = std::fs::read(path)?;
                Client::send(
                    client
                        .request(Method::POST, &["v1", "import", "ics"])
                        .query(&[("source", source)])
                        .body("text/calendar", input),
                )
                .await?
            }
            Command::Sync {
                command: SyncCommand::Now,
            } => Client::send(client.request(Method::POST, &["v1", "sync"])).await?,
            Command::Sync {
                command: SyncCommand::Status,
            } => Client::send(client.request(Method::GET, &["healthz"])).await?,
            _ => unreachable!(),
        };
        let mut stdout = std::io::stdout().lock();
        if self.json {
            serde_json::to_writer(&mut stdout, &data)?;
        } else {
            serde_json::to_writer_pretty(&mut stdout, &data)?;
        }
        writeln!(stdout)?;
        Ok(())
    }
}

impl CommonArgs {
    fn body(self) -> Value {
        json!({"title":self.title, "priority":self.priority, "source_ref":self.source_ref, "external_id":self.external_id})
    }
}

impl EventOptions {
    fn has_options(&self) -> bool {
        self.start.is_some()
            || self.end.is_some()
            || self.all_day
            || self.timezone.is_some()
            || self.description.is_some()
            || self.location.is_some()
            || self.category.is_some()
            || self.event_kind.is_some()
            || self.rrule.is_some()
            || !self.reminders.is_empty()
    }

    fn body(self, common: CommonArgs, default_zone: &str) -> Result<Value> {
        let timezone = self.timezone.as_deref().unwrap_or(default_zone);
        let start = self
            .start
            .as_deref()
            .context("--start is required for events")?;
        let kind = self.event_kind.unwrap_or_else(|| {
            if self.all_day || self.end.is_some() {
                "span"
            } else {
                "reminder"
            }
            .into()
        });
        let mut value = common.body();
        value["timezone"] = json!(timezone);
        value["all_day"] = json!(self.all_day);
        value["description"] = json!(self.description.unwrap_or_default());
        value["location"] = json!(self.location);
        value["category"] = json!(self.category.unwrap_or_else(|| "general".into()));
        value["event_kind"] = json!(kind);
        value["rrule"] = json!(self.rrule);
        value["reminders"] = json!(self.reminders);
        if self.all_day {
            value["start_date"] = json!(time::date(start)?.to_string());
            value["end_date"] = json!(
                self.end
                    .as_deref()
                    .map(time::date)
                    .transpose()?
                    .map(|date| date.to_string())
            );
        } else {
            let zone = time::zone(timezone)?;
            value["start_at_ms"] = json!(time::parse_in(start, &zone)?);
            value["end_at_ms"] = json!(
                self.end
                    .as_deref()
                    .map(|text| time::parse_in(text, &zone))
                    .transpose()?
            );
        }
        Ok(value)
    }
}

impl TodoOptions {
    fn has_options(&self) -> bool {
        self.due.is_some()
            || self.notes.is_some()
            || self.list.is_some()
            || self.parent_id.is_some()
            || self.scheduled_event_id.is_some()
            || self.goal_id.is_some()
            || self.tracked_item_id.is_some()
    }

    fn body(self, common: CommonArgs, timezone: &str) -> Result<Value> {
        let mut value = common.body();
        value["notes"] = json!(self.notes.unwrap_or_default());
        value["list_slug"] = json!(self.list.unwrap_or_else(|| "inbox".into()));
        value["parent_id"] = json!(self.parent_id);
        value["scheduled_event_id"] = json!(self.scheduled_event_id);
        value["goal_id"] = json!(self.goal_id);
        value["tracked_item_id"] = json!(self.tracked_item_id);
        if let Some(due) = self.due {
            match time::date(&due) {
                Ok(date) => value["due_date"] = json!(date.to_string()),
                Err(_) => value["due_at_ms"] = json!(time::parse_in(&due, &time::zone(timezone)?)?),
            }
        }
        Ok(value)
    }
}

enum Transport {
    Unix(PathBuf),
    Http(reqwest::Client),
}

struct Client {
    transport: Transport,
    base: Url,
    token: Option<String>,
}

struct Request<'a> {
    client: &'a Client,
    method: Method,
    url: Url,
    content: Option<(&'static str, Bytes)>,
}

struct Reply {
    status: StatusCode,
    body: Bytes,
}

impl Request<'_> {
    fn query(mut self, parameters: &[(&str, impl ToString)]) -> Self {
        self.url.query_pairs_mut().extend_pairs(
            parameters
                .iter()
                .map(|(name, value)| (*name, value.to_string())),
        );
        self
    }

    fn body(mut self, content_type: &'static str, input: impl Into<Bytes>) -> Self {
        self.content = Some((content_type, input.into()));
        self
    }

    fn json(self, input: &Value) -> Self {
        self.body("application/json", input.to_string())
    }

    async fn send(self) -> Result<Reply> {
        match &self.client.transport {
            Transport::Http(http) => {
                let mut request = http.request(self.method, self.url);
                if let Some(token) = &self.client.token {
                    request = request.bearer_auth(token);
                }
                if let Some((content_type, body)) = self.content {
                    request = request
                        .header(header::CONTENT_TYPE, content_type)
                        .body(body);
                }
                let response = request.send().await.map_err(|error| error.without_url())?;
                Ok(Reply {
                    status: response.status(),
                    body: response.bytes().await?,
                })
            }
            Transport::Unix(path) => {
                tokio::time::timeout(Duration::from_secs(15), self.send_unix(path))
                    .await
                    .context("aumn-cal Unix socket request timed out")?
            }
        }
    }

    async fn send_unix(self, path: &Path) -> Result<Reply> {
        let stream = tokio::net::UnixStream::connect(path)
            .await
            .with_context(|| format!("connect {}", path.display()))?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        let target = &self.url[Position::BeforePath..Position::AfterQuery];
        let mut request = hyper::Request::builder()
            .uri(target)
            .method(self.method)
            .header(header::HOST, "localhost");
        if let Some(token) = &self.client.token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = if let Some((content_type, body)) = self.content {
            request = request.header(header::CONTENT_TYPE, content_type);
            body
        } else {
            Bytes::new()
        };
        let request = request.body(Full::new(body))?;
        // Drive the connection for the lifetime of the response and close it on timeout.
        let read = async {
            let response = sender.send_request(request).await?;
            let status = response.status();
            let body = response.into_body().collect().await?.to_bytes();
            Ok(Reply { status, body })
        };
        tokio::pin!(read);
        tokio::select! {
            biased;
            response = &mut read => response,
            closed = connection => { closed?; read.await }
        }
    }
}

impl Client {
    fn new(config: &Config, socket: Option<PathBuf>, url: Option<Url>) -> Result<Self> {
        let (transport, base) = if let Some(url) = url {
            ensure!(
                url.scheme() == "https"
                    || (url.scheme() == "http"
                        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
                "CLI URL must use HTTPS or loopback HTTP"
            );
            ensure!(
                url.query().is_none()
                    && url.fragment().is_none()
                    && url.username().is_empty()
                    && url.password().is_none(),
                "CLI URL must not contain a query, fragment, or credentials"
            );
            (Transport::Http(config::http_client().build()?), url)
        } else {
            (
                Transport::Unix(socket.unwrap_or_else(|| config.socket.clone())),
                "http://localhost".parse()?,
            )
        };
        let token = std::env::var("AUMN_CAL_TOKEN")
            .ok()
            .filter(|token| !token.is_empty())
            .or_else(|| config.tokens.human.clone())
            .or_else(|| config.tokens.agent.clone());
        Ok(Self {
            transport,
            base,
            token,
        })
    }

    fn request(&self, method: Method, segments: &[&str]) -> Request<'_> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("validated base URL")
            .pop_if_empty()
            .extend(segments.iter().copied());
        Request {
            client: self,
            method,
            url,
            content: None,
        }
    }

    async fn send(request: Request<'_>) -> Result<Value> {
        Self::decode(request.send().await.context("call aumn-cal")?)
    }

    fn decode(reply: Reply) -> Result<Value> {
        let status = reply.status;
        let body: Value = serde_json::from_slice(&reply.body)
            .with_context(|| format!("read aumn-cal response (HTTP {status})"))?;
        if !status.is_success() {
            bail!(
                "HTTP {}: {}",
                status.as_u16(),
                body["error"]["message"]
                    .as_str()
                    .unwrap_or("aumn-cal request failed")
            );
        }
        Ok(body)
    }

    async fn workdays(&self, from: jiff::civil::Date, to: jiff::civil::Date) -> Result<Value> {
        use jiff::civil::Weekday;

        #[derive(serde::Deserialize)]
        struct Response {
            days: Vec<crate::workdays::Day>,
        }

        let count = from.until((jiff::Unit::Day, to))?.get_days();
        ensure!(
            (1..=366).contains(&count),
            "expected a range of 1 to 366 days"
        );
        let reply = Self::send(
            self.request(Method::GET, &["v1", "workdays"])
                .query(&[("from", from), ("to", to)]),
        )
        .await?;
        let response: Response =
            serde_json::from_value(reply).context("read workday exceptions")?;
        let mut notices = std::collections::BTreeMap::new();
        for day in response.days {
            let date = time::date(&day.date)?;
            ensure!(
                (from..to).contains(&date),
                "unexpected workday date: {date}"
            );
            ensure!(
                notices.insert(date, day).is_none(),
                "duplicate workday date: {date}"
            );
        }

        // Missing exceptions do not prove that a year's notice is available.
        let mut days = Vec::new();
        let mut working_days = 0;
        let mut date = from;
        while date < to {
            let (off_day, name, source) = match notices.get(&date) {
                Some(day) => (day.off_day, Some(&day.name), "notice"),
                None => (
                    matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday),
                    None,
                    "weekday_fallback",
                ),
            };
            if !off_day {
                working_days += 1;
            }
            days.push(json!({
                "date": date.to_string(), "off_day": off_day, "name": name, "source": source,
            }));
            date = date.tomorrow()?;
        }
        Ok(json!({
            "from": from.to_string(), "to": to.to_string(),
            "working_days": working_days, "days_off": count - working_days,
            "fallback_days": days.len() - notices.len(), "days": days,
        }))
    }

    async fn add(&self, kind: Kind, proposal: bool, input: Value) -> Result<Value> {
        let resource = kind.resource();
        let path = if proposal {
            vec!["v1", resource, "proposals"]
        } else {
            vec!["v1", resource]
        };
        Self::send(self.request(Method::POST, &path).json(&input)).await
    }

    async fn action(&self, input: ActionArgs, action: &str, allowed: &[Kind]) -> Result<Value> {
        if let Some(kind) = input.kind {
            ensure!(allowed.contains(&kind), "invalid --kind for {action}");
        }
        let (kind, version) = if let (Some(kind), Some(version)) = (input.kind, input.version) {
            (kind, version)
        } else {
            let candidates: &[Kind] = match input.kind {
                Some(ref k) => std::slice::from_ref(k),
                None => allowed,
            };
            let mut found = None;
            let mut last_reply = None;
            for &candidate in candidates {
                let reply = self
                    .request(Method::GET, &["v1", candidate.resource(), &input.id])
                    .send()
                    .await?;
                if reply.status == StatusCode::NOT_FOUND {
                    last_reply = Some(reply);
                    continue;
                }
                found = Some((candidate, Self::decode(reply)?));
                break;
            }
            let (kind, record) = match found {
                Some(pair) => pair,
                None => {
                    let reply = last_reply.context("no candidate resource for action")?;
                    return Self::decode(reply);
                }
            };
            (
                kind,
                input
                    .version
                    .or_else(|| record["version"].as_i64())
                    .context("missing record version")?,
            )
        };
        let mut body = json!({"version": version});
        if let Some(reason) = input.reason {
            body["note"] = json!(reason);
        }
        Self::send(
            self.request(Method::POST, &["v1", kind.resource(), &input.id, action])
                .json(&body),
        )
        .await
    }
}

impl Kind {
    fn resource(self) -> &'static str {
        match self {
            Self::Event => "events",
            Self::Todo => "todos",
            Self::Goal => "goals",
            Self::Tracking => "tracking",
        }
    }
}

fn backup(database: &Path, destination: &Path) -> Result<()> {
    let conn =
        rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("open {} for backup", database.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    let filename = tmp
        .path()
        .to_str()
        .context("snapshot filename must be UTF-8")?;
    conn.execute("VACUUM main INTO ?1", [filename])?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(destination)
        .with_context(|| format!("save {}", destination.display()))?;
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}
