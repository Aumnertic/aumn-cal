use super::{
    client::{self, Client, endpoint},
    store::{self, Binding, Channel, Create, Item},
};
use crate::{
    auth,
    config::Google,
    db::{self, Db},
    error,
    events::{self, Event, EventFields, NewEvent},
    time,
    todos::Todo,
};
use anyhow::{Context, Result, ensure};
use reqwest::{Method, StatusCode, header::IF_MATCH};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use url::Url;

pub const PROVIDER: &str = "google_cal";

#[derive(Clone)]
pub struct Calendar {
    client: Client,
    config: Google,
    timezone: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteTime {
    date: Option<String>,
    date_time: Option<String>,
    time_zone: Option<String>,
}

impl RemoteTime {
    fn at(&self, default: &str) -> error::Result<i64> {
        let zone = time::zone(self.time_zone.as_deref().unwrap_or(default))?;
        if let Some(date) = &self.date {
            time::midnight(time::date(date)?, &zone)
        } else {
            time::parse_in(
                self.date_time
                    .as_deref()
                    .ok_or_else(|| error::Error::invalid("missing Google event time"))?,
                &zone,
            )
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteEvent {
    id: String,
    etag: Option<String>,
    status: Option<String>,
    summary: Option<String>,
    description: Option<String>,
    location: Option<String>,
    start: Option<RemoteTime>,
    end: Option<RemoteTime>,
    #[serde(default)]
    recurrence: Vec<String>,
    recurring_event_id: Option<String>,
    original_start_time: Option<RemoteTime>,
    extended_properties: Option<Extended>,
    reminders: Option<RemoteReminders>,
}

#[derive(Debug, Deserialize)]
struct Extended {
    #[serde(default)]
    private: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct RemoteReminders {
    #[serde(default)]
    overrides: Vec<RemoteReminder>,
}

#[derive(Debug, Deserialize)]
struct RemoteReminder {
    minutes: u32,
}

impl RemoteEvent {
    fn cancelled(&self) -> bool {
        self.status.as_deref() == Some("cancelled")
    }

    fn metadata(&self, name: &str) -> Option<&str> {
        self.extended_properties
            .as_ref()?
            .private
            .get(name)
            .map(String::as_str)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    #[serde(default)]
    items: Vec<RemoteEvent>,
    next_page_token: Option<String>,
    next_sync_token: Option<String>,
    time_zone: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Watch {
    id: String,
    resource_id: String,
    expiration: String,
}

impl Calendar {
    pub fn new(client: Client, config: Google, timezone: String) -> Self {
        Self {
            client,
            config,
            timezone,
        }
    }

    fn url(&self, container: &str, suffix: &[&str]) -> Url {
        let mut segments = vec!["calendars", container, "events"];
        segments.extend_from_slice(suffix);
        endpoint(&self.config.calendar_api, &segments)
    }

    pub fn channel(&self, db: &Db) -> error::Result<Channel> {
        Channel::get(db, PROVIDER, &self.config.calendar)
    }

    async fn get(&self, container: &str, id: &str) -> Result<Option<RemoteEvent>> {
        match self
            .client
            .json(
                "get event",
                self.client.request(Method::GET, self.url(container, &[id])),
            )
            .await
        {
            Ok(event) => Ok(Some(event)),
            Err(error) if client::missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn recover(&self, create: &Create, item: &Item) -> Result<Option<Binding>> {
        if create.sent_at_ms.is_none() {
            return Ok(None);
        }
        let Some(remote) = self.get(&create.container, &create.key).await? else {
            return Ok(None);
        };
        if remote.cancelled() {
            return Ok(None);
        }
        ensure!(
            remote.metadata("aumn_id") == Some(item.id()),
            "deterministic Google event ID belongs to another item"
        );
        let version = remote
            .metadata("aumn_ver")
            .and_then(|value| value.parse().ok())
            .or(create.sent_version)
            .unwrap_or(0);
        let mut binding = Binding::local(item, PROVIDER, &create.container, remote.id, remote.etag);
        binding.version = version;
        Ok(Some(binding))
    }

    pub async fn create(&self, db: &Db, create: &Create, item: &Item) -> Result<Binding> {
        let mut body = self.payload(item)?;
        append_series_exclusions(db, None, item, &mut body)?;
        body["id"] = json!(create.key);
        let response: Result<RemoteEvent> = self
            .client
            .json(
                "insert event",
                self.client
                    .request(Method::POST, self.url(&create.container, &[]))
                    .query(&[("sendUpdates", "none")])
                    .json(&body),
            )
            .await;
        let remote = match response {
            Ok(remote) => remote,
            Err(error) if client::status(&error) == Some(StatusCode::CONFLICT) => {
                let mut sent = create.clone();
                sent.sent_at_ms = Some(db::now_ms());
                return self
                    .recover(&sent, item)
                    .await?
                    .context("Google event insert conflicted before the event was readable");
            }
            Err(error) => return Err(error),
        };
        Ok(Binding::local(
            item,
            PROVIDER,
            &create.container,
            remote.id,
            remote.etag,
        ))
    }

    pub async fn update(&self, db: &Db, binding: &Binding, item: &Item) -> Result<Option<Binding>> {
        let url = self.url(&binding.container, &[&binding.remote]);
        let mut body = self.payload(item)?;
        if let Item::Event(event) = item {
            let before = event_baseline(db, binding, event)?;
            if !before.as_ref().is_some_and(|before| {
                event_reminders(&before.fields) != event_reminders(&event.fields)
            }) {
                body.as_object_mut().unwrap().remove("reminders");
            }
            if before
                .as_ref()
                .is_some_and(|before| before.fields.rrule != event.fields.rrule)
            {
                append_series_exclusions(db, Some(binding), item, &mut body)?;
            } else {
                body.as_object_mut().unwrap().remove("recurrence");
            }
        }
        let mut etag = binding.etag.clone();
        for _ in 0..2 {
            let request = self
                .client
                .request(Method::PATCH, url.clone())
                .query(&[("sendUpdates", "none")])
                .json(&body);
            match self
                .client
                .json::<RemoteEvent>("patch event", with_etag(request, etag.as_deref()))
                .await
            {
                Ok(event) => {
                    return Ok(Some(Binding::local(
                        item,
                        PROVIDER,
                        &binding.container,
                        event.id,
                        event.etag,
                    )));
                }
                Err(error) if client::missing(&error) => return Ok(None),
                Err(error) if client::status(&error) == Some(StatusCode::PRECONDITION_FAILED) => {
                    let remote = self.get(&binding.container, &binding.remote).await?;
                    let Some(remote) = remote.filter(|value| !value.cancelled()) else {
                        return Ok(None);
                    };
                    etag = remote.etag;
                }
                Err(error) => return Err(error),
            }
        }
        anyhow::bail!("Google event kept changing during push")
    }

    pub async fn delete(&self, binding: &Binding) -> Result<()> {
        let url = self.url(&binding.container, &[&binding.remote]);
        let mut etag = binding.etag.clone();
        for _ in 0..2 {
            let request = self
                .client
                .request(Method::DELETE, url.clone())
                .query(&[("sendUpdates", "none")]);
            match self
                .client
                .send("delete event", with_etag(request, etag.as_deref()))
                .await
            {
                Ok(_) => return Ok(()),
                Err(error) if client::missing(&error) => return Ok(()),
                Err(error) if client::status(&error) == Some(StatusCode::PRECONDITION_FAILED) => {
                    let remote = self.get(&binding.container, &binding.remote).await?;
                    let Some(remote) = remote.filter(|value| !value.cancelled()) else {
                        return Ok(());
                    };
                    etag = remote.etag;
                }
                Err(error) => return Err(error),
            }
        }
        anyhow::bail!("Google event kept changing during deletion")
    }

    fn payload(&self, item: &Item) -> Result<Value> {
        let mut private = json!({
            "aumn_id": item.id(), "aumn_ver": item.version().to_string(), "aumn_kind": item.kind(),
        });
        let mut body = match item {
            Item::Event(event) => {
                let fields = &event.fields;
                let zone = fields.timezone.as_deref().unwrap_or(&self.timezone);
                private["aumn_event_kind"] = json!(fields.event_kind);
                let (start, end) = if fields.all_day {
                    (
                        json!({"date":fields.start_date, "timeZone":zone}),
                        json!({"date":fields.end_date, "timeZone":zone}),
                    )
                } else {
                    (
                        at(fields.start(), zone)?,
                        at(fields.end().max(fields.start() + 1_000), zone)?,
                    )
                };
                let rules = fields
                    .rrule
                    .as_deref()
                    .map(|rule| events::recurrence_lines(rule).collect::<Vec<_>>())
                    .unwrap_or_default();
                let reminders: Vec<_> = event_reminders(fields)
                    .iter()
                    .copied()
                    .take(5)
                    .map(|minutes| json!({"method":"popup", "minutes":minutes}))
                    .collect();
                json!({
                    "summary":fields.title, "description":fields.description, "location":fields.location,
                    "start":start, "end":end, "recurrence":rules,
                    "reminders":{"useDefault":false,"overrides":reminders},
                })
            }
            Item::Todo(todo) => {
                let due = todo
                    .fields
                    .due_at_ms
                    .context("exact todo missing deadline")?;
                private["aumn_todo_status"] = json!(todo.status);
                json!({
                    "summary":todo.fields.title, "description":todo.fields.notes,
                    "start":at(due, &self.timezone)?, "end":at(due + 60_000, &self.timezone)?,
                    "reminders":{"useDefault":false,"overrides": if todo.status=="todo" { json!([{"method":"popup","minutes":0}]) } else { json!([]) }},
                })
            }
        };
        body["extendedProperties"] = json!({"private":private});
        Ok(body)
    }

    async fn pages(
        &self,
        channel: &Channel,
        cursor: Option<&str>,
    ) -> Result<(Vec<RemoteEvent>, String, String)> {
        let mut events = Vec::new();
        let mut page = None::<String>;
        let mut zone = None;
        loop {
            let mut request = self
                .client
                .request(Method::GET, self.url(&channel.container, &[]))
                .query(&[
                    ("showDeleted", "true"),
                    ("singleEvents", "false"),
                    ("maxResults", "2500"),
                ]);
            if let Some(cursor) = cursor {
                request = request.query(&[("syncToken", cursor)]);
            }
            if let Some(token) = page.as_deref() {
                request = request.query(&[("pageToken", token)]);
            }
            let result: Page = self.client.json("list events", request).await?;
            events.extend(result.items);
            zone = result.time_zone.or(zone);
            if result.next_page_token.is_none() {
                return Ok((
                    events,
                    result
                        .next_sync_token
                        .context("Google Calendar response did not include a sync token")?,
                    zone.unwrap_or_else(|| self.timezone.clone()),
                ));
            }
            ensure!(
                page != result.next_page_token,
                "Google Calendar repeated a page token"
            );
            page = result.next_page_token;
        }
    }

    pub async fn pull(&self, db: &Db, channel: &Channel) -> Result<()> {
        let mut cursor = channel.cursor.as_deref();
        let result = match self.pages(channel, cursor).await {
            Err(error) if client::status(&error) == Some(StatusCode::GONE) && cursor.is_some() => {
                db.write(|tx| channel.update(tx, None, false))?;
                cursor = None;
                self.pages(channel, None).await?
            }
            result => result?,
        };
        let (mut events, next, zone) = result;
        let readonly = self.config.is_readonly(&channel.container);
        // Public calendars report their own zone (e.g. America/New_York for holidays);
        // anchor their all-day dates to local midnights instead.
        let zone = if readonly {
            self.timezone.clone()
        } else {
            zone
        };
        let source = if readonly {
            events::READONLY_SOURCE
        } else {
            PROVIDER
        };
        events.sort_by_key(|event| event.recurring_event_id.is_some());
        let seen: HashSet<_> = if cursor.is_none() {
            events.iter().map(|event| event.id.clone()).collect()
        } else {
            HashSet::new()
        };
        let container = &channel.container;
        for events in events.chunks(24) {
            db.write(|tx| {
                for event in events {
                    self.apply(tx, container, &zone, source, event)?;
                }
                Ok(())
            })?;
            tokio::task::yield_now().await;
        }
        db.write(|tx| {
            if cursor.is_none() {
                for binding in store::missing(tx, PROVIDER, container, &seen)? {
                    remove(tx, &binding)?;
                }
                prune_overrides(tx, container, &seen)?;
            }
            channel.update(tx, Some(&next), cursor.is_none())
        })?;
        Ok(())
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        container: &str,
        zone: &str,
        source: &str,
        remote: &RemoteEvent,
    ) -> error::Result<()> {
        let binding = Binding::for_remote(tx, PROVIDER, container, &remote.id)?;
        if let Some(binding) = &binding
            && binding.skip(tx, remote.etag.as_deref())?
        {
            return Ok(());
        }
        if binding.is_none()
            && let Some(id) = remote.metadata("aumn_id")
        {
            let kind = if remote.metadata("aumn_kind") == Some("todo") {
                "todo"
            } else {
                "event"
            };
            if store::pending(tx, kind, id)? {
                return Ok(());
            }
        }
        let exception = match (&remote.recurring_event_id, &remote.original_start_time) {
            (Some(master), Some(start)) => {
                let Some(binding) = Binding::for_remote(tx, PROVIDER, container, master)? else {
                    return Ok(());
                };
                let series = Event::get(tx, &binding.id)?;
                if !series.active() {
                    return Ok(());
                }
                let original = start.at(series.fields.timezone.as_deref().unwrap_or(zone))?;
                Some((binding, original))
            }
            _ => None,
        };
        if remote.cancelled() {
            if let Some(binding) = binding.as_ref() {
                remove(tx, binding)?;
            }
            if let Some((master, original)) = exception
                && record_override(
                    tx,
                    &master,
                    &remote.id,
                    original,
                    binding.as_ref().map(|binding| binding.id.as_str()),
                )?
            {
                bump_series(tx, &master)?;
            }
            return Ok(());
        }
        if let Some(binding) = binding.as_ref().filter(|binding| binding.kind == "todo") {
            return self.apply_timed_todo(tx, binding, remote);
        }
        let external = external_id(container, &remote.id);
        let old = match binding.as_ref() {
            Some(binding) => Event::load(tx, &binding.id)?,
            None => Event::by_external(tx, source, &external)?,
        };
        let fields = match event_fields(old.as_ref(), remote, zone) {
            Ok(fields) => fields,
            Err(error) => {
                tracing::warn!(%error, "ignored unsupported Google Calendar event");
                return Ok(());
            }
        };
        let event = if let Some(old) = old {
            let mut event = old.clone();
            event.fields = fields;
            event.status = "confirmed".into();
            if event != old {
                event.advance(tx)?;
                event.save(tx, Some(&old), "sync:google_cal", "edited", None)?;
            }
            event
        } else {
            Event::new(
                tx,
                NewEvent {
                    source_ref: None,
                    external_id: Some(external),
                    fields,
                },
                source,
                "confirmed",
                "sync:google_cal",
                None,
            )?
        };
        let version = event.version;
        let id = event.id.clone();
        Binding::local(
            &Item::Event(Box::new(event)),
            PROVIDER,
            container,
            remote.id.clone(),
            remote.etag.clone(),
        )
        .save(tx, version)?;
        if let Some((master, original)) = exception
            && record_override(tx, &master, &remote.id, original, Some(&id))?
        {
            bump_series(tx, &master)?;
        }
        Ok(())
    }

    fn apply_timed_todo(
        &self,
        tx: &Transaction<'_>,
        binding: &Binding,
        remote: &RemoteEvent,
    ) -> error::Result<()> {
        let old = Todo::get(tx, &binding.id)?;
        let Some(start) = remote.start.as_ref() else {
            return Ok(());
        };
        let mut new = old.clone();
        new.fields.title = remote
            .summary
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "(untitled)".into());
        new.fields.notes = remote.description.clone().unwrap_or_default();
        new.fields.due_at_ms = Some(start.at(&self.timezone)?);
        if new != old {
            new.advance(tx)?;
            new.save(tx)?;
        }
        let binding = Binding {
            etag: remote.etag.clone(),
            ..binding.clone()
        };
        binding.save(tx, new.version)
    }

    pub async fn renew(&self, db: &Db, channel: &Channel) -> Result<()> {
        let Some(address) = &self.config.webhook_url else {
            return Ok(());
        };
        let now = db::now_ms();
        if channel
            .watch_expires_ms
            .is_some_and(|expires| expires > now + 2 * time::DAY_MS)
        {
            return Ok(());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let hash = auth::hash(&token);
        let request = self.client.request(Method::POST, self.url(&channel.container, &["watch"])).json(&json!({
            "id":id, "type":"web_hook", "address":address, "token":token, "params":{"ttl":"604800"},
        }));
        channel.begin_watch(db, &id, &hash, now + 7 * time::DAY_MS)?;
        let watch: Watch = match self.client.json("watch events", request).await {
            Ok(watch) => watch,
            Err(error) => {
                Channel::remove_watch(db, &id)?;
                return Err(error);
            }
        };
        ensure!(
            watch.id == id && !watch.resource_id.is_empty(),
            "invalid Google watch reply"
        );
        let expires: i64 = watch
            .expiration
            .parse()
            .context("invalid Google watch expiration")?;
        ensure!(expires > now, "Google watch already expired");
        channel.save_watch(db, &id, &watch.resource_id, &hash, expires)?;
        if let (Some(old_id), Some(resource)) = (&channel.watch_id, &channel.resource) {
            let stop = self
                .client
                .request(
                    Method::POST,
                    endpoint(&self.config.calendar_api, &["channels", "stop"]),
                )
                .json(&json!({"id":old_id,"resourceId":resource}));
            if self.client.send("stop old event watch", stop).await.is_ok() {
                Channel::remove_watch(db, old_id)?;
            }
        }
        Ok(())
    }
}

fn bump_series(tx: &Transaction<'_>, binding: &Binding) -> error::Result<()> {
    if store::pending(tx, &binding.kind, &binding.id)? {
        tx.execute(
            "UPDATE calendar_events SET updated_at_ms=?1 WHERE id=?2",
            params![db::change_time(tx)?, binding.id],
        )?;
        return Ok(());
    }
    let mut series = Event::get(tx, &binding.id)?;
    let before = series.clone();
    series.advance(tx)?;
    series.save(
        tx,
        Some(&before),
        "sync:google_cal",
        "edited",
        Some("recurrence exception changed"),
    )?;
    binding.save(tx, series.version)
}

fn record_override(
    tx: &Transaction<'_>,
    master: &Binding,
    remote: &str,
    original: i64,
    local: Option<&str>,
) -> error::Result<bool> {
    let changed = tx.execute(
        "INSERT INTO sync_occurrence_overrides(remote_container,remote_id,series_id,original_at_ms,local_event_id,series_event_id)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(remote_container,remote_id) DO UPDATE SET series_id=excluded.series_id,
            original_at_ms=excluded.original_at_ms,series_event_id=excluded.series_event_id,
            local_event_id=coalesce(excluded.local_event_id,local_event_id)
          WHERE series_id IS NOT excluded.series_id OR original_at_ms IS NOT excluded.original_at_ms
            OR series_event_id IS NOT excluded.series_event_id
            OR (excluded.local_event_id IS NOT NULL AND local_event_id IS NOT excluded.local_event_id)",
        params![master.container,remote,master.remote,original,local,master.id],
    )?;
    Ok(changed > 0)
}

fn prune_overrides(
    tx: &Transaction<'_>,
    container: &str,
    seen: &HashSet<String>,
) -> error::Result<()> {
    // Only prune exceptions belonging to a live remote series in this snapshot.
    // After a local cancel, retain the schedule so that a restore can re-publish it.
    let mut statement = tx.prepare(
        "SELECT o.remote_id,o.series_id,o.local_event_id FROM sync_occurrence_overrides o
         JOIN sync_bindings b ON b.provider='google_cal' AND b.local_kind='event'
           AND b.remote_container=o.remote_container AND b.remote_id=o.series_id AND b.local_id=o.series_event_id
         JOIN calendar_events e ON e.id=o.series_event_id
         WHERE o.remote_container=?1 AND e.status='confirmed'",
    )?;
    let overrides = statement
        .query_map([container], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut series_changed = std::collections::BTreeSet::new();
    for (remote, series, local) in overrides {
        if seen.contains(&remote) || !seen.contains(&series) {
            continue;
        }
        if let Some(local) = local
            && store::pending(tx, "event", &local)?
        {
            continue;
        }
        tx.execute(
            "DELETE FROM sync_occurrence_overrides WHERE remote_container=?1 AND remote_id=?2",
            params![container, remote],
        )?;
        series_changed.insert(series);
    }
    for series in series_changed {
        if let Some(binding) = Binding::for_remote(tx, PROVIDER, container, &series)? {
            bump_series(tx, &binding)?;
        }
    }
    Ok(())
}

fn remove(tx: &Transaction<'_>, binding: &Binding) -> error::Result<()> {
    if binding.kind == "event"
        && let Some(series) = events::parent_series(tx, &binding.id)?
        && !series.active()
    {
        // A deleted series makes its instances invisible. Keep their local
        // records and retained schedule available if the series is restored.
        return binding.delete(tx);
    }
    store::cancelled(tx, binding)
}

fn event_fields(
    old: Option<&Event>,
    remote: &RemoteEvent,
    calendar_zone: &str,
) -> error::Result<EventFields> {
    use crate::error::Error;
    let start = remote
        .start
        .as_ref()
        .ok_or_else(|| Error::invalid("missing start"))?;
    let end = remote.end.as_ref();
    let local = old.map(|event| &event.fields);
    let zone = start
        .time_zone
        .as_deref()
        .or_else(|| local.and_then(|f| f.timezone.as_deref()))
        .unwrap_or(calendar_zone);
    let start_ms = start.at(zone)?;
    let mut end_ms = end.map(|end| end.at(zone)).transpose()?.unwrap_or(start_ms);
    let kind = local
        .map(|event| event.event_kind.as_str())
        .or_else(|| remote.metadata("aumn_event_kind"))
        .unwrap_or(if end_ms == start_ms && start.date.is_none() {
            "reminder"
        } else {
            "span"
        });
    if kind != "span" && start.date.is_none() && end_ms == start_ms + 1_000 {
        end_ms = start_ms;
    }
    let mut fields = EventFields {
        title: remote
            .summary
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "(untitled)".into()),
        description: remote.description.clone().unwrap_or_default(),
        location: remote.location.clone(),
        category: local
            .map(|f| f.category.clone())
            .unwrap_or_else(|| "general".into()),
        event_kind: kind.into(),
        all_day: start.date.is_some(),
        start_at_ms: Some(start_ms),
        end_at_ms: Some(end_ms),
        start_date: start.date.clone(),
        end_date: end.and_then(|end| end.date.clone()),
        timezone: Some(zone.into()),
        rrule: (!remote.recurrence.is_empty()).then(|| remote.recurrence.join("\n")),
        priority: local.map(|f| f.priority).unwrap_or(2),
        confidence: local.and_then(|f| f.confidence),
        reminders: remote
            .reminders
            .as_ref()
            .map(|r| r.overrides.iter().map(|r| r.minutes).collect())
            .unwrap_or_default(),
    };
    fields.validate(zone)?;
    Ok(fields)
}

fn at(ms: i64, zone: &str) -> Result<Value> {
    Ok(json!({"dateTime":time::text(ms)?, "timeZone":zone}))
}

fn event_reminders(fields: &EventFields) -> &[u32] {
    if fields.reminders.is_empty() && fields.event_kind != "span" {
        &[0]
    } else {
        &fields.reminders
    }
}

fn event_baseline(db: &Db, binding: &Binding, event: &Event) -> error::Result<Option<Event>> {
    if binding.version >= event.version {
        return Ok(None);
    }
    db.read(|conn| {
        let before: Option<String> = conn
            .prepare_cached(
                "SELECT before_snapshot_json FROM calendar_event_revisions
                 WHERE event_id=?1 AND to_version=?2",
            )?
            .query_row(params![event.id, binding.version + 1], |row| row.get(0))
            .optional()?
            .flatten();
        // Without a baseline, leave the provider configuration intact.
        Ok(before
            .map(|json| db::decode::<Event>(json, 0))
            .transpose()?)
    })
}

fn append_series_exclusions(
    db: &Db,
    binding: Option<&Binding>,
    item: &Item,
    body: &mut Value,
) -> error::Result<()> {
    let Item::Event(event) = item else {
        return Ok(());
    };
    if event.fields.rrule.is_none() {
        return Ok(());
    }
    let times = db.read(|conn| {
        let mut statement = conn.prepare_cached(
            "SELECT DISTINCT original_at_ms FROM sync_occurrence_overrides
             WHERE series_event_id=?1 AND (?2 IS NULL OR remote_container<>?2 OR series_id<>?3)
             ORDER BY original_at_ms",
        )?;
        Ok(statement
            .query_map(
                params![
                    event.id,
                    binding.map(|binding| &binding.container),
                    binding.map(|binding| &binding.remote)
                ],
                |row| row.get::<_, i64>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let recurrence = body["recurrence"].as_array_mut().unwrap();
    let zone = time::zone(event.fields.timezone.as_deref().unwrap_or("UTC"))?;
    for at in times {
        let exdate = if event.fields.all_day {
            format!(
                "EXDATE;VALUE=DATE:{}",
                time::day_of(at, &zone)?.to_string().replace('-', "")
            )
        } else {
            format!("EXDATE:{}", time::timestamp(at)?.strftime("%Y%m%dT%H%M%SZ"))
        };
        if !recurrence.iter().any(|rule| rule == exdate.as_str()) {
            recurrence.push(exdate.into());
        }
    }
    Ok(())
}

pub fn with_etag(request: reqwest::RequestBuilder, etag: Option<&str>) -> reqwest::RequestBuilder {
    match etag {
        Some(etag) => request.header(IF_MATCH, etag),
        None => request,
    }
}

pub fn external_id(container: &str, id: &str) -> String {
    format!("{}:{container}{id}", container.len())
}
