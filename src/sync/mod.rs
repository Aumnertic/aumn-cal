mod client;
mod google_cal;
mod google_tasks;
pub mod oauth;
mod store;

use crate::{
    config::Config,
    db::{self, Db},
    error::{Error, Result},
    events, time,
    todos::Todo,
};
use anyhow::Context;
use axum::http::HeaderMap;
use client::Client;
use google_cal::Calendar;
use google_tasks::Tasks;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
    time::Duration,
};
use store::{Binding, Create, Item, Lane, Work};
use tokio::{
    sync::{Mutex as AsyncMutex, Notify},
    task::JoinHandle,
};

const DEBOUNCE_MS: i64 = 2000;

#[derive(Clone, Default)]
pub struct Handle(Option<Arc<Signals>>);

#[derive(Default)]
struct Signals {
    wake: Notify,
    manual: AtomicU64,
    webhook_at: AtomicI64,
    reports: Mutex<BTreeMap<String, Report>>,
}

#[derive(Clone, Serialize)]
struct Report {
    checked_at_ms: i64,
    last_ok_ms: Option<i64>,
    error: Option<String>,
}

pub struct Worker {
    signals: Arc<Signals>,
    db: Db,
    config: Arc<Config>,
    calendar: Calendar,
    tasks: Tasks,
    // Keep each provider's pulls ordered with its push acknowledgements and cursor commits.
    calendar_io: AsyncMutex<()>,
    tasks_io: AsyncMutex<()>,
    claimed: Mutex<[Option<String>; 3]>,
}

#[derive(Serialize)]
pub struct Health {
    pub enabled: bool,
    pub pending_count: i64,
    pub retrying_count: i64,
    pub channels: Vec<store::Channel>,
    checks: BTreeMap<String, Report>,
}

impl Handle {
    pub fn new(db: Db, config: Arc<Config>) -> anyhow::Result<(Self, Option<Worker>)> {
        if !config.google.enabled {
            return Ok((Self::default(), None));
        }
        let client = Client::new(&config.google)?;
        let signals = Arc::new(Signals::default());
        let worker = Worker {
            signals: signals.clone(),
            calendar: Calendar::new(
                client.clone(),
                config.google.clone(),
                config.timezone.clone(),
            ),
            tasks: Tasks::new(client, config.google.clone()),
            calendar_io: AsyncMutex::default(),
            tasks_io: AsyncMutex::default(),
            claimed: Mutex::default(),
            db,
            config,
        };
        Ok((Self(Some(signals)), Some(worker)))
    }

    pub fn changed(&self) {
        if let Some(signals) = &self.0 {
            signals.wake.notify_waiters();
        }
    }

    pub async fn now(&self, db: &Db) -> Result<()> {
        let signals = self
            .0
            .as_ref()
            .ok_or_else(|| Error::Unavailable("Google sync is disabled".into()))?;
        db.run(store::retry_all).await?;
        signals.manual.fetch_add(1, Ordering::Release);
        signals.wake.notify_waiters();
        Ok(())
    }

    pub async fn webhook(&self, db: &Db, headers: &HeaderMap) -> Result<()> {
        let signals = self.0.as_ref().ok_or(Error::NotFound("Google webhook"))?;
        let header = |name| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or(Error::Unauthorized)
        };
        let id = header("x-goog-channel-id")?;
        let token = header("x-goog-channel-token")?;
        let resource = header("x-goog-resource-id")?;
        db.run(move |db| store::validate_watch(db, &id, &token, &resource))
            .await?;
        signals
            .webhook_at
            .fetch_max(db::now_ms() + DEBOUNCE_MS, Ordering::AcqRel);
        signals.wake.notify_waiters();
        Ok(())
    }

    pub async fn health(&self, db: &Db) -> Result<Health> {
        let (pending_count, retrying_count, channels) = db.run(store::health).await?;
        let checks = self
            .0
            .as_ref()
            .map(|signals| signals.reports.lock().unwrap().clone())
            .unwrap_or_default();
        Ok(Health {
            enabled: self.0.is_some(),
            pending_count,
            retrying_count,
            channels,
            checks,
        })
    }
}

impl Worker {
    pub fn spawn(self) -> JoinHandle<()> {
        tokio::spawn(async move { self.run().await })
    }

    async fn run(self) {
        tokio::join!(
            self.run_push(Lane::Calendar),
            self.run_push(Lane::Tasks),
            self.run_push(Lane::Transfer),
            self.run_calendar(),
            self.run_tasks(),
            self.run_watch(),
            self.run_readonly(),
        );
    }

    async fn wait(&self) {
        tokio::select! {
            _ = self.signals.wake.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }

    fn manual_requested(&self, seen: &mut u64) -> bool {
        let current = self.signals.manual.load(Ordering::Acquire);
        current != std::mem::replace(seen, current)
    }

    async fn run_calendar(&self) {
        let mut manual = 0;
        let mut due = 0;
        loop {
            let now = db::now_ms();
            let webhook = self.signals.webhook_at.load(Ordering::Acquire);
            let notified = webhook != 0
                && webhook <= now
                && self
                    .signals
                    .webhook_at
                    .compare_exchange(webhook, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok();
            if self.manual_requested(&mut manual) || notified || now >= due {
                let _gate = self.calendar_io.lock().await;
                let result = async {
                    let channel = self.calendar.channel(&self.db)?;
                    self.calendar.pull(&self.db, &channel).await
                }
                .await;
                due = db::now_ms() + if result.is_ok() { 60_000 } else { 30_000 };
                self.report("calendar", result);
            }
            self.wait().await;
        }
    }

    async fn run_watch(&self) {
        if self.config.google.webhook_url.is_none() {
            return;
        }
        let mut manual = 0;
        let mut due = 0;
        loop {
            if self.manual_requested(&mut manual) || db::now_ms() >= due {
                let result = async {
                    let channel = self.calendar.channel(&self.db)?;
                    self.calendar.renew(&self.db, &channel).await
                }
                .await;
                due = db::now_ms()
                    + if result.is_ok() {
                        30 * time::MINUTE_MS
                    } else {
                        time::MINUTE_MS
                    };
                self.report("calendar_watch", result);
            }
            self.wait().await;
        }
    }

    async fn run_readonly(&self) {
        let calendars = &self.config.google.readonly_calendars;
        if calendars.is_empty() {
            return;
        }
        let mut manual = 0;
        let mut due = 0;
        loop {
            if self.manual_requested(&mut manual) || db::now_ms() >= due {
                let mut failed = false;
                for container in calendars {
                    let _gate = self.calendar_io.lock().await;
                    let result = async {
                        let channel =
                            store::Channel::get(&self.db, google_cal::PROVIDER, container)?;
                        self.calendar.pull(&self.db, &channel).await
                    }
                    .await;
                    failed |= result.is_err();
                    self.report(&format!("readonly:{container}"), result);
                }
                // Read-only calendars (holidays) change a few times a year and have no watch.
                due = db::now_ms()
                    + if failed {
                        5 * time::MINUTE_MS
                    } else {
                        6 * 60 * time::MINUTE_MS
                    };
            }
            self.wait().await;
        }
    }

    async fn run_tasks(&self) {
        let mut manual = 0;
        let mut due = 0;
        loop {
            if self.manual_requested(&mut manual) || db::now_ms() >= due {
                let mut activity = false;
                for (slug, container) in &self.config.google.task_lists {
                    let _gate = self.tasks_io.lock().await;
                    let result = self.tasks.pull(&self.db, slug, container).await;
                    activity |= result.is_err();
                    self.report(&format!("tasks:{slug}"), result);
                }
                due = db::now_ms() + self.task_interval(activity);
            }
            self.wait().await;
        }
    }

    fn report(&self, name: &str, result: anyhow::Result<()>) {
        let mut reports = self.signals.reports.lock().unwrap();
        let previous = reports.get(name).and_then(|report| report.last_ok_ms);
        let now = db::now_ms();
        let report = match result {
            Ok(()) => Report {
                checked_at_ms: now,
                last_ok_ms: Some(now),
                error: None,
            },
            Err(error) => {
                tracing::warn!(operation=name, %error, "Google sync attempt failed");
                Report {
                    checked_at_ms: now,
                    last_ok_ms: previous,
                    error: Some(error.to_string()),
                }
            }
        };
        reports.insert(name.into(), report);
    }

    fn task_interval(&self, had_error: bool) -> i64 {
        let now = jiff::Timestamp::now();
        let local = now.to_zoned(time::zone(&self.config.timezone).expect("validated timezone"));
        let active = had_error || self.db.read(|conn| Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM todos WHERE updated_at_ms>=?1 AND status IN ('todo','done'))",
            [now.as_millisecond() - 30 * time::MINUTE_MS], |row| row.get::<_,bool>(0),
        )?)).unwrap_or(false);
        if active {
            2 * time::MINUTE_MS
        } else if local.hour() < 7 || local.hour() >= 23 {
            15 * time::MINUTE_MS
        } else {
            5 * time::MINUTE_MS
        }
    }

    fn claim(&self, lane: Lane) -> Result<Option<Work>> {
        let mut claimed = self.claimed.lock().unwrap();
        let ids = claimed
            .iter()
            .filter_map(Option::as_deref)
            .collect::<Vec<_>>();
        let work = store::due(&self.db, lane, &ids)?;
        if let Some(work) = &work {
            claimed[lane as usize] = Some(work.item.id().to_owned());
        }
        Ok(work)
    }

    async fn run_push(&self, lane: Lane) {
        let check = match lane {
            Lane::Calendar => "push:calendar",
            Lane::Tasks => "push:tasks",
            Lane::Transfer => "push:transfer",
        };
        loop {
            match self.claim(lane) {
                Ok(Some(job)) => {
                    let result = self.push(job).await;
                    self.claimed.lock().unwrap()[lane as usize] = None;
                    self.report(check, result);
                    tokio::task::yield_now().await;
                }
                Ok(None) => self.wait().await,
                Err(error) => {
                    self.report(check, Err(error.into()));
                    self.wait().await;
                }
            }
        }
    }

    async fn push(&self, job: Work) -> anyhow::Result<()> {
        match self.push_item(&job).await {
            Ok(()) => Ok(store::done(&self.db, job.id)?),
            Err(error) => {
                let retry = error
                    .downcast_ref::<client::HttpError>()
                    .and_then(|error| error.retry_ms);
                store::failed(&self.db, job.id, job.attempts, &error.to_string(), retry)?;
                Err(error)
            }
        }
    }

    fn provider_gate(&self, provider: &str) -> &AsyncMutex<()> {
        if provider == google_cal::PROVIDER {
            &self.calendar_io
        } else {
            &self.tasks_io
        }
    }

    fn target(&self, item: &Item) -> anyhow::Result<Option<(&'static str, &str)>> {
        match item {
            Item::Event(event)
                if event.active()
                    && self.db.read(|conn| {
                        Ok(events::parent_series(conn, &event.id)?
                            .is_none_or(|series| series.active()))
                    })? =>
            {
                Ok(Some((google_cal::PROVIDER, &self.config.google.calendar)))
            }
            Item::Todo(todo) if todo.active() && todo.fields.due_at_ms.is_some() => {
                Ok(Some((google_cal::PROVIDER, &self.config.google.calendar)))
            }
            Item::Todo(todo) if todo.active() => {
                let list = self
                    .config
                    .google
                    .task_lists
                    .get(&todo.fields.list_slug)
                    .with_context(|| {
                        format!("no Google task-list mapping for {}", todo.fields.list_slug)
                    })?;
                Ok(Some((google_tasks::PROVIDER, list)))
            }
            _ => Ok(None),
        }
    }

    fn task_parent(&self, item: &Item, container: &str) -> anyhow::Result<Option<String>> {
        let Item::Todo(todo) = item else {
            anyhow::bail!("expected a todo");
        };
        let Some(id) = &todo.fields.parent_id else {
            return Ok(None);
        };
        self.db
            .read(|conn| {
                let parent = Todo::get(conn, id)?;
                if !parent.active() || parent.fields.due_at_ms.is_some() {
                    return Ok(None);
                }
                let parent =
                    Binding::for_local(conn, "todo", id, google_tasks::PROVIDER, container)?
                        .ok_or_else(|| {
                            Error::Unavailable("waiting for the parent Google Task".into())
                        })?;
                Ok(Some(parent.remote))
            })
            .map_err(Into::into)
    }

    async fn push_item(&self, job: &Work) -> anyhow::Result<()> {
        let item = &job.item;
        if let Item::Event(event) = item
            && event.source == events::READONLY_SOURCE
        {
            // Mirrored from a read-only calendar: never written back to Google.
            return Ok(());
        }
        let target = self.target(item)?;
        let creates = self.db.read(|conn| Create::for_item(conn, item))?;
        for create in &creates {
            let _gate = self.provider_gate(&create.provider).lock().await;
            if !store::current(&self.db, job.id)? {
                return Ok(());
            }
            if let Some(binding) = self.recover(create, item).await? {
                // Keep even an abandoned create as a binding until the current
                // destination is confirmed and cleanup can safely retire it.
                create.record(&self.db, &binding)?;
            } else if target != Some((create.provider.as_str(), create.container.as_str())) {
                self.db.write(|tx| create.finish(tx))?;
            }
        }
        if let Some((provider, container)) = target {
            let _gate = self.provider_gate(provider).lock().await;
            if !store::current(&self.db, job.id)? {
                return Ok(());
            }
            self.push_target(job, provider, container).await?;
        }
        let retired = self.db.read(|conn| store::bindings(conn, item))?;
        for binding in retired {
            if target == Some((binding.provider.as_str(), binding.container.as_str())) {
                continue;
            }
            let _gate = self.provider_gate(&binding.provider).lock().await;
            if !store::current(&self.db, job.id)? {
                return Ok(());
            }
            self.delete(&binding).await?;
            self.db.write(|tx| binding.delete(tx))?;
        }
        Ok(())
    }

    async fn push_target(&self, job: &Work, provider: &str, container: &str) -> anyhow::Result<()> {
        let item = &job.item;
        let existing = self
            .db
            .read(|conn| Binding::for_local(conn, item.kind(), item.id(), provider, container))?;
        if let Some(binding) = &existing
            && binding.last_push_id == Some(job.id)
        {
            return self.clear_task_marker(binding).await;
        }

        if let Item::Event(event) = item {
            self.db.read(|conn| {
                if let Some(series) = events::parent_series(conn, &event.id)?
                    && Binding::for_local(conn, "event", &series.id, provider, container)?.is_none()
                {
                    return Err(Error::Unavailable(
                        "waiting for the parent Google Calendar series".into(),
                    ));
                }
                Ok(())
            })?;
        }
        let parent = if provider == google_tasks::PROVIDER {
            self.task_parent(item, container)?
        } else {
            None
        };
        if let Some(binding) = existing {
            if let Some(mut updated) = self
                .update_target(&binding, item, parent.as_deref())
                .await?
            {
                updated.last_push_id = Some(job.id);
                self.db.write(|tx| updated.save(tx, updated.version))?;
                return Ok(());
            }
            self.db.write(|tx| binding.delete(tx))?;
        }
        self.insert(job, provider, container, parent.as_deref())
            .await
    }

    async fn update_target(
        &self,
        binding: &Binding,
        item: &Item,
        parent: Option<&str>,
    ) -> anyhow::Result<Option<Binding>> {
        if binding.provider == google_cal::PROVIDER {
            self.calendar.update(&self.db, binding, item).await
        } else {
            self.tasks.update(binding, item, parent).await
        }
    }

    async fn insert(
        &self,
        job: &Work,
        provider: &str,
        container: &str,
        parent: Option<&str>,
    ) -> anyhow::Result<()> {
        let item = &job.item;
        let mut create = Create::prepare(&self.db, item, provider, container)?;
        create.mark_sent(&self.db, item.version())?;
        let mut binding = if provider == google_cal::PROVIDER {
            self.calendar.create(&self.db, &create, item).await?
        } else {
            match self.tasks.create(&create, item, parent).await {
                Ok(binding) => binding,
                Err(error) => {
                    if client::status(&error) == Some(reqwest::StatusCode::FORBIDDEN) {
                        // A rejected insert does not need the ambiguous-response delay.
                        self.db.write(|tx| create.finish(tx))?;
                    }
                    return Err(error);
                }
            }
        };
        if binding.version == item.version() {
            binding.last_push_id = Some(job.id);
        }
        create.record(&self.db, &binding)?;
        anyhow::ensure!(
            binding.last_push_id.is_some(),
            "previous create recovered with an older version; retry pending update"
        );
        self.clear_task_marker(&binding).await
    }

    async fn clear_task_marker(&self, binding: &Binding) -> anyhow::Result<()> {
        if let Some(key) = binding.task_marker.as_deref() {
            let cleaned = self.tasks.strip_marker(binding, key).await?;
            self.db.write(|tx| cleaned.save(tx, cleaned.version))?;
        }
        Ok(())
    }

    async fn recover(&self, create: &Create, item: &Item) -> anyhow::Result<Option<Binding>> {
        if create.provider == google_cal::PROVIDER {
            self.calendar.recover(create, item).await
        } else {
            self.tasks.recover(create, item).await
        }
    }

    async fn delete(&self, binding: &Binding) -> anyhow::Result<()> {
        if binding.provider == google_cal::PROVIDER {
            self.calendar.delete(binding).await
        } else {
            anyhow::ensure!(
                !self.db.read(|db| binding.has_children(db))?,
                "waiting for child Google Tasks to move before deleting their parent"
            );
            self.tasks.delete(binding).await
        }
    }
}

impl Health {
    pub fn state(&self) -> &'static str {
        if !self.enabled {
            "disabled"
        } else if self.retrying_count != 0
            || self.checks.values().any(|check| check.error.is_some())
        {
            "degraded"
        } else if !self.checks.contains_key("calendar") {
            "starting"
        } else {
            "ok"
        }
    }
}
