use crate::{
    auth::{self, Actor},
    db::{self, Db},
    error::{Error, Result},
    time,
};
use jiff::tz::TimeZone;
use rrule::RRuleSet;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, named_params, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

/// Source of events mirrored from a read-only Google calendar (for example public holidays).
/// They follow the remote calendar and reject every local mutation.
pub const READONLY_SOURCE: &str = "google_readonly";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventFields {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub location: Option<String>,
    #[serde(default = "general")]
    pub category: String,
    #[serde(default = "span")]
    pub event_kind: String,
    #[serde(default)]
    pub all_day: bool,
    pub start_at_ms: Option<i64>,
    pub end_at_ms: Option<i64>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub timezone: Option<String>,
    pub rrule: Option<String>,
    #[serde(default = "priority")]
    pub priority: u8,
    pub confidence: Option<f64>,
    #[serde(default)]
    pub reminders: Vec<u32>,
}

fn general() -> String {
    "general".into()
}
fn span() -> String {
    "span".into()
}
pub(crate) fn priority() -> u8 {
    2
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub ics_uid: String,
    pub source: String,
    pub external_id: Option<String>,
    pub source_ref: Option<String>,
    #[serde(flatten)]
    pub fields: EventFields,
    pub status: String,
    pub created_by: String,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Deserialize)]
pub struct NewEvent {
    pub source_ref: Option<String>,
    pub external_id: Option<String>,
    #[serde(flatten)]
    pub fields: EventFields,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Edit {
    pub version: i64,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub version: i64,
    pub note: Option<String>,
    #[serde(default)]
    pub patch: Map<String, Value>,
}

#[derive(Clone, Default, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventQuery {
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub status: Option<String>,
    pub source: Option<String>,
    pub external_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Occurrence {
    pub occurrence_id: String,
    #[serde(flatten)]
    pub event: Event,
}

impl EventFields {
    pub fn validate(&mut self, default_zone: &str) -> Result<()> {
        title(&self.title)?;
        if !matches!(
            self.category.as_str(),
            "class" | "deadline" | "meeting" | "contest" | "personal" | "infra" | "general"
        ) {
            return Err(Error::invalid("invalid event category"));
        }
        if !matches!(self.event_kind.as_str(), "span" | "deadline" | "reminder") {
            return Err(Error::invalid("invalid event kind"));
        }
        if self.priority > 3
            || self
                .confidence
                .is_some_and(|value| !(0.0..=1.0).contains(&value))
        {
            return Err(Error::invalid(
                "priority must be 0..3 and confidence must be 0..1",
            ));
        }
        if self.reminders.len() > 32 || self.reminders.iter().any(|mins| *mins > 40_320) {
            return Err(Error::invalid(
                "expected at most 32 reminders within 28 days",
            ));
        }
        self.reminders.sort_unstable();
        self.reminders.dedup();
        let tz = time::zone(self.timezone.get_or_insert_with(|| default_zone.into()))?;
        if self.all_day {
            let start = time::date(
                self.start_date
                    .as_deref()
                    .ok_or_else(|| Error::invalid("all-day events require start_date"))?,
            )?;
            let end = match &self.end_date {
                Some(value) => time::date(value)?,
                None => start.tomorrow().map_err(Error::invalid)?,
            };
            self.start_at_ms = Some(time::midnight(start, &tz)?);
            self.end_at_ms = Some(time::midnight(end, &tz)?);
            self.end_date = Some(end.to_string());
        } else if self.start_date.is_some() || self.end_date.is_some() {
            return Err(Error::invalid(
                "timed events use epoch milliseconds, not start_date/end_date",
            ));
        }
        let start = self
            .start_at_ms
            .ok_or_else(|| Error::invalid("start_at_ms is required"))?;
        let end = if self.all_day || self.event_kind == "span" {
            self.end_at_ms
                .ok_or_else(|| Error::invalid("end_at_ms is required for spans"))?
        } else {
            self.end_at_ms.unwrap_or(start)
        };
        time::timestamp(start)?;
        time::timestamp(end)?;
        if end < start || ((self.all_day || self.event_kind == "span") && end == start) {
            return Err(Error::invalid(
                "end must follow start for spans and all-day events",
            ));
        }
        self.end_at_ms = Some(end);
        if let Some(rule) = &self.rrule {
            if rule.len() > 8_192 {
                return Err(Error::invalid("recurrence is too large"));
            }
            recurrence(self, &tz, rule)?;
        }
        Ok(())
    }

    pub fn start(&self) -> i64 {
        self.start_at_ms.expect("validated start")
    }
    pub fn end(&self) -> i64 {
        self.end_at_ms.expect("validated end")
    }
}

pub(crate) fn title(value: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(Error::invalid("title is required"));
    }
    Ok(())
}

pub(crate) fn patch<T: Serialize + serde::de::DeserializeOwned>(
    old: &T,
    fields: Map<String, Value>,
) -> Result<T> {
    let mut data = serde_json::to_value(old).map_err(|error| Error::Internal(error.into()))?;
    data.as_object_mut()
        .expect("patch target is an object")
        .extend(fields);
    serde_json::from_value(data).map_err(Error::invalid)
}

pub(crate) fn version(expected: i64, current: i64) -> Result<()> {
    (expected == current)
        .then_some(())
        .ok_or_else(|| Error::version(current))
}

pub(crate) fn idempotency_id(value: Option<String>) -> Result<Option<String>> {
    if value
        .as_ref()
        .is_some_and(|id| id.trim().is_empty() || id.len() > 2048)
    {
        return Err(Error::invalid("external_id must contain 1..2048 bytes"));
    }
    Ok(value)
}

impl Event {
    pub fn row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            ics_uid: row.get("ics_uid")?,
            source: row.get("source")?,
            external_id: row.get("external_id")?,
            source_ref: row.get("source_ref")?,
            fields: EventFields {
                title: row.get("title")?,
                description: row.get("description")?,
                location: row.get("location")?,
                category: row.get("category")?,
                event_kind: row.get("event_kind")?,
                all_day: row.get("all_day")?,
                start_at_ms: Some(row.get("start_at_ms")?),
                end_at_ms: Some(row.get("end_at_ms")?),
                start_date: row.get("start_date")?,
                end_date: row.get("end_date")?,
                timezone: Some(row.get("timezone")?),
                rrule: row.get("rrule")?,
                priority: row.get("priority")?,
                confidence: row.get("confidence")?,
                reminders: db::decode(
                    row.get("reminders_json")?,
                    row.as_ref().column_index("reminders_json")?,
                )?,
            },
            status: row.get("status")?,
            created_by: row.get("created_by")?,
            version: row.get("version")?,
            created_at_ms: row.get("created_at_ms")?,
            updated_at_ms: row.get("updated_at_ms")?,
        })
    }

    pub fn load(connection: &Connection, id: &str) -> Result<Option<Self>> {
        Ok(connection
            .prepare_cached("SELECT * FROM calendar_events WHERE id=?1")?
            .query_row([id], Self::row)
            .optional()?)
    }

    pub fn get(connection: &Connection, id: &str) -> Result<Self> {
        Self::load(connection, id)?.ok_or(Error::NotFound("event"))
    }

    pub fn by_external(
        connection: &Connection,
        source: &str,
        external_id: &str,
    ) -> Result<Option<Self>> {
        Ok(connection
            .prepare_cached("SELECT * FROM calendar_events WHERE source=?1 AND external_id=?2")?
            .query_row([source, external_id], Self::row)
            .optional()?)
    }

    pub fn new(
        tx: &Transaction<'_>,
        request: NewEvent,
        source: &str,
        status: &str,
        actor: &str,
        uid: Option<String>,
    ) -> Result<Self> {
        let id = db::new_id();
        let now = db::change_time(tx)?;
        let event = Self {
            ics_uid: uid.unwrap_or_else(|| format!("{id}@aumn-cal")),
            id,
            source: source.into(),
            external_id: request.external_id,
            source_ref: request.source_ref,
            fields: request.fields,
            status: status.into(),
            created_by: actor.into(),
            version: 1,
            created_at_ms: now,
            updated_at_ms: now,
        };
        event.save(tx, None, actor, "created", None)?;
        Ok(event)
    }

    pub fn save(
        &self,
        tx: &Transaction<'_>,
        before: Option<&Self>,
        actor: &str,
        action: &str,
        note: Option<&str>,
    ) -> Result<()> {
        let f = &self.fields;
        tx.prepare_cached(
            "INSERT INTO calendar_events (id,ics_uid,source,external_id,source_ref,title,description,location,
              category,event_kind,all_day,start_at_ms,end_at_ms,start_date,end_date,timezone,rrule,status,priority,
              confidence,reminders_json,max_reminder_min,created_by,version,created_at_ms,updated_at_ms)
             VALUES (:id,:uid,:source,:external,:source_ref,:title,:description,:location,:category,:kind,:all_day,
              :start,:end,:start_date,:end_date,:timezone,:rrule,:status,:priority,:confidence,:reminders,:max_reminder,:actor,
              :version,:created,:updated)
             ON CONFLICT(id) DO UPDATE SET title=excluded.title,description=excluded.description,
              location=excluded.location,category=excluded.category,event_kind=excluded.event_kind,
              all_day=excluded.all_day,start_at_ms=excluded.start_at_ms,end_at_ms=excluded.end_at_ms,
              start_date=excluded.start_date,end_date=excluded.end_date,timezone=excluded.timezone,
              rrule=excluded.rrule,status=excluded.status,priority=excluded.priority,confidence=excluded.confidence,
              reminders_json=excluded.reminders_json,max_reminder_min=excluded.max_reminder_min,version=excluded.version,updated_at_ms=excluded.updated_at_ms"
        )?.execute(named_params! {
            ":id": self.id, ":uid": self.ics_uid, ":source": self.source, ":external": self.external_id,
            ":source_ref": self.source_ref, ":title": f.title, ":description": f.description, ":location": f.location,
            ":category": f.category, ":kind": f.event_kind, ":all_day": f.all_day, ":start": f.start(), ":end": f.end(),
            ":start_date": f.start_date, ":end_date": f.end_date, ":timezone": f.timezone, ":rrule": f.rrule,
            ":status": self.status, ":priority": f.priority, ":confidence": f.confidence, ":reminders": db::encode(&f.reminders)?,
            ":max_reminder": f.reminders.last().copied().unwrap_or(0), ":actor": self.created_by, ":version": self.version, ":created": self.created_at_ms, ":updated": self.updated_at_ms,
        })?;
        tx.execute(
            "INSERT INTO calendar_event_revisions (id,event_id,actor,action,to_version,from_status,to_status,before_snapshot_json,note,created_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                db::new_id(), self.id, actor, action, self.version, before.map(|old| &old.status), self.status,
                before.map(db::encode).transpose()?, note, self.updated_at_ms,
            ],
        )?;
        Ok(())
    }

    pub fn advance(&mut self, tx: &Transaction<'_>) -> Result<()> {
        self.version += 1;
        self.updated_at_ms = db::change_time(tx)?;
        Ok(())
    }

    pub fn active(&self) -> bool {
        self.status == "confirmed"
    }
}

pub fn create(
    db: &Db,
    mut request: NewEvent,
    actor: Actor,
    proposal: bool,
    tz: &str,
) -> Result<Event> {
    request.external_id = idempotency_id(request.external_id)?;
    db.write(|tx| {
        if let Some(key) = &request.external_id
            && let Some(previous) = Event::by_external(tx, actor.source(), key)?
        {
            return Ok(previous);
        }
        request.fields.validate(tz)?;
        let status = if proposal { "tentative" } else { "confirmed" };
        let event = Event::new(tx, request, actor.source(), status, actor.name(), None)?;
        db::mirror_change(tx, "event", &event.id, event.active(), false)?;
        Ok(event)
    })
}

pub fn edit(
    db: &Db,
    id: &str,
    edit: Edit,
    actor: Actor,
    tz: &str,
    key: Option<&str>,
) -> Result<Event> {
    let receipt = mutation_request(key, id, "PATCH", &edit)?;
    mutate(db, actor, receipt, |tx| {
        let old = Event::get(tx, id)?;
        writable(&old)?;
        version(edit.version, old.version)?;
        if !matches!(old.status.as_str(), "tentative" | "confirmed") {
            return Err(Error::conflict("only active events can be edited"));
        }
        let mut new = old.clone();
        new.fields = patch(&old.fields, edit.fields)?;
        new.fields.validate(tz)?;
        change(tx, old, new, actor, "edited", None)
    })
}

pub fn action(
    db: &Db,
    id: &str,
    action: &str,
    request: Action,
    actor: Actor,
    tz: &str,
    key: Option<&str>,
) -> Result<Event> {
    let receipt = mutation_request(key, id, action, &request)?;
    mutate(db, actor, receipt, |tx| {
        let old = Event::get(tx, id)?;
        writable(&old)?;
        version(request.version, old.version)?;
        if action != "confirm" && !request.patch.is_empty() {
            return Err(Error::invalid("only confirm accepts a patch"));
        }
        let mut new = old.clone();
        let revision = match (action, old.status.as_str()) {
            ("confirm", "tentative") => {
                new.fields = patch(&old.fields, request.patch)?;
                new.fields.validate(tz)?;
                new.status = "confirmed".into();
                "confirmed"
            }
            ("dismiss", "tentative") => {
                new.status = "dismissed".into();
                "dismissed"
            }
            ("cancel", "tentative" | "confirmed") => {
                new.status = "cancelled".into();
                "cancelled"
            }
            ("restore", _) => {
                let snapshot: Option<String> = tx.query_row(
                    "SELECT before_snapshot_json FROM calendar_event_revisions WHERE event_id=?1 AND to_version=?2",
                    params![id, old.version], |row| row.get(0),
                )?;
                new = serde_json::from_str(
                    &snapshot.ok_or_else(|| Error::conflict("event has no prior snapshot"))?,
                )
                .map_err(|error| Error::Internal(error.into()))?;
                new.version = old.version;
                new.updated_at_ms = old.updated_at_ms;
                "restored"
            }
            ("confirm" | "dismiss" | "cancel", _) => {
                return Err(Error::conflict(format!(
                    "cannot {action} a {} event",
                    old.status
                )));
            }
            _ => return Err(Error::NotFound("event action")),
        };
        change(tx, old, new, actor, revision, request.note.as_deref())
    })
}

fn writable(event: &Event) -> Result<()> {
    if event.source == READONLY_SOURCE {
        return Err(Error::conflict(
            "this event mirrors a read-only Google calendar and cannot be changed",
        ));
    }
    Ok(())
}

fn mutation_request<'a>(
    key: Option<&'a str>,
    id: &str,
    operation: &str,
    request: &impl Serialize,
) -> Result<Option<(&'a str, String)>> {
    let Some(key) = key else {
        return Ok(None);
    };
    if key.trim().is_empty() || key.len() > 2048 {
        return Err(Error::invalid("Idempotency-Key must contain 1..2048 bytes"));
    }
    let mut data = serde_json::to_value((id, operation, request))
        .map_err(|error| Error::Internal(error.into()))?;
    data.sort_all_objects();
    Ok(Some((key, auth::hash(&data.to_string()))))
}

fn mutate(
    db: &Db,
    actor: Actor,
    receipt: Option<(&str, String)>,
    apply: impl FnOnce(&Transaction<'_>) -> Result<Event>,
) -> Result<Event> {
    db.write(|tx| {
        let Some((key, fingerprint)) = receipt else {
            return apply(tx);
        };
        let previous: Option<(String, String)> = tx
            .query_row(
                "SELECT fingerprint,response_json FROM calendar_mutation_receipts
                 WHERE actor=?1 AND request_key=?2",
                params![actor.name(), key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((original, response)) = previous {
            if !auth::constant_time_str_eq(&original, &fingerprint) {
                return Err(Error::conflict(
                    "Idempotency-Key is already bound to another event mutation",
                ));
            }
            return serde_json::from_str(&response).map_err(|error| Error::Internal(error.into()));
        }
        let event = apply(tx)?;
        tx.execute(
            "INSERT INTO calendar_mutation_receipts (actor,request_key,fingerprint,response_json)
             VALUES (?1,?2,?3,?4)",
            params![actor.name(), key, fingerprint, db::encode(&event)?],
        )?;
        Ok(event)
    })
}

fn change(
    tx: &Transaction<'_>,
    old: Event,
    mut new: Event,
    actor: Actor,
    action: &str,
    note: Option<&str>,
) -> Result<Event> {
    if new == old {
        return Ok(old);
    }
    new.advance(tx)?;
    new.save(tx, Some(&old), actor.name(), action, note)?;
    db::mirror_change(tx, "event", &new.id, new.active(), old.active())?;
    if new.active() != old.active() {
        mirror_series_instances(tx, &new)?;
    }
    Ok(new)
}

pub(crate) fn mirror_series_instances(tx: &Transaction<'_>, series: &Event) -> Result<()> {
    let mut statement = tx.prepare_cached(
        "SELECT DISTINCT e.id FROM sync_occurrence_overrides o JOIN calendar_events e ON e.id=o.local_event_id
         WHERE o.series_event_id=?1 AND e.status='confirmed' ORDER BY e.id",
    )?;
    let ids = statement
        .query_map([&series.id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        db::enqueue(tx, "event", &id, series.active())?;
    }
    Ok(())
}

pub(crate) fn parent_series(conn: &Connection, instance: &str) -> Result<Option<Event>> {
    Ok(conn.prepare_cached(
        "SELECT e.* FROM sync_occurrence_overrides o JOIN calendar_events e ON e.id=o.series_event_id
         WHERE o.local_event_id=?1 ORDER BY o.remote_container,o.remote_id LIMIT 1"
    )?.query_row([instance], Event::row).optional()?)
}

fn validate_status(value: &str) -> Result<()> {
    if value == "all"
        || value
            .split(',')
            .all(|part| matches!(part, "confirmed" | "tentative" | "cancelled" | "dismissed"))
    {
        return Ok(());
    }
    Err(Error::invalid("invalid event status"))
}

pub fn list(connection: &Connection, query: &EventQuery) -> Result<Vec<Event>> {
    if let Some(status) = &query.status {
        validate_status(status)?;
    }
    let mut sql = "SELECT * FROM visible_calendar_events WHERE 1=1".to_owned();
    let mut values = Vec::new();
    match query.status.as_deref() {
        Some("all") => {}
        Some(status) => {
            sql.push_str(" AND instr(',' || ? || ',', ',' || status || ',') > 0");
            values.push(status);
        }
        None if query.external_id.is_none() => sql.push_str(" AND status='confirmed'"),
        None => {}
    }
    if let Some(source) = &query.source {
        sql.push_str(" AND source=?");
        values.push(source);
    }
    if let Some(external) = &query.external_id {
        sql.push_str(" AND external_id=?");
        values.push(external);
    }
    sql.push_str(" ORDER BY start_at_ms,id");
    Ok(connection
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(values), Event::row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn range(db: &Db, query: &EventQuery, from: i64, to: i64) -> Result<Vec<Occurrence>> {
    time::window(from, to)?;
    let (events, overrides) = db.read(|conn| {
        let requested = query.status.as_deref().unwrap_or("confirmed");
        validate_status(requested)?;
        let events = if requested == "confirmed" && query.source.is_none() && query.external_id.is_none() {
            conn.prepare_cached(
                "SELECT * FROM visible_calendar_events WHERE status='confirmed' AND rrule IS NULL
                    AND start_at_ms < ?2 AND end_at_ms >= ?1 AND (end_at_ms > ?1 OR start_at_ms = ?1)
                 UNION ALL
                 SELECT * FROM visible_calendar_events WHERE status='confirmed' AND rrule IS NOT NULL AND start_at_ms < ?2"
            )?.query_map(params![from, to], Event::row)?.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            conn.prepare_cached(
                "SELECT * FROM visible_calendar_events WHERE start_at_ms < ?2
                    AND (rrule IS NOT NULL OR (end_at_ms >= ?1 AND (end_at_ms > ?1 OR start_at_ms = ?1)))
                    AND (?3='all' OR instr(',' || ?3 || ',', ',' || status || ',') > 0)
                    AND (?4 IS NULL OR source=?4) AND (?5 IS NULL OR external_id=?5)"
            )?.query_map(params![from, to, requested, query.source, query.external_id], Event::row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let overrides = if events.iter().any(|event| event.fields.rrule.is_some()) {
            overrides(conn, None, Some(to))?
        } else { HashMap::new() };
        Ok((events, overrides))
    })?;
    let mut rows = Vec::new();
    for event in events {
        if matches!(event.status.as_str(), "confirmed" | "tentative") {
            let excluded = overrides.get(&event.id);
            rows.extend(expand(event, from, to, excluded)?);
        } else if overlaps(&event.fields, from, to) {
            rows.push(occurrence(event));
        }
    }
    rows.sort_unstable_by(|a, b| {
        (a.event.fields.start(), &a.occurrence_id).cmp(&(b.event.fields.start(), &b.occurrence_id))
    });
    Ok(rows)
}

pub fn overrides(
    conn: &Connection,
    from: Option<i64>,
    to: Option<i64>,
) -> Result<HashMap<String, BTreeSet<i64>>> {
    let mut statement = conn.prepare_cached(
        "SELECT series_event_id, original_at_ms FROM sync_occurrence_overrides
         WHERE series_event_id IS NOT NULL AND (?1 IS NULL OR original_at_ms >= ?1)
            AND (?2 IS NULL OR original_at_ms < ?2)",
    )?;
    let rows = statement.query_map(params![from, to], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut overrides = HashMap::<_, BTreeSet<_>>::new();
    for row in rows {
        let (event, at) = row?;
        overrides.entry(event).or_default().insert(at);
    }
    Ok(overrides)
}

pub fn recurrence_lines(value: &str) -> impl Iterator<Item = String> + '_ {
    value.lines().filter(|line| !line.is_empty()).map(|line| {
        if line.contains(':') {
            line.to_owned()
        } else {
            format!("RRULE:{line}")
        }
    })
}

fn recurrence(fields: &EventFields, zone: &TimeZone, value: &str) -> Result<RRuleSet> {
    let raw_zone = fields.timezone.as_deref().unwrap_or("UTC");
    let zone_name = zone
        .iana_name()
        .unwrap_or_else(|| time::canonical_tz_name(raw_zone));
    let local = if fields.all_day {
        let start_date = fields
            .start_date
            .as_deref()
            .ok_or_else(|| Error::invalid("all-day events require start_date"))?;
        format!("{}T000000", start_date.replace('-', ""))
    } else {
        time::timestamp(fields.start())?
            .to_zoned(zone.clone())
            .strftime("%Y%m%dT%H%M%S")
            .to_string()
    };
    let mut rule_set = format!("DTSTART;TZID={zone_name}:{local}");
    let mut count = 0;
    for raw_line in recurrence_lines(value) {
        let Some((head, val)) = raw_line.split_once(':') else {
            return Err(Error::invalid("invalid recurrence property"));
        };
        let (prop_raw, params_raw) = head.split_once(';').unwrap_or((head, ""));
        let prop = prop_raw.to_ascii_uppercase();
        if !matches!(prop.as_str(), "RRULE" | "EXRULE" | "RDATE" | "EXDATE") {
            return Err(Error::invalid("invalid recurrence property"));
        }
        let has_value_date = params_raw.split(';').any(|param| {
            param
                .split_once('=')
                .is_some_and(|(k, v)| {
                    k.eq_ignore_ascii_case("VALUE")
                        && v.trim_matches('"').eq_ignore_ascii_case("DATE")
                })
        });
        let line = if matches!(prop.as_str(), "RDATE" | "EXDATE") && has_value_date {
            let expanded = val
                .split(',')
                .map(|date| format!("{}T000000", date.trim()))
                .collect::<Vec<_>>()
                .join(",");
            format!("{prop};TZID={zone_name}:{expanded}")
        } else if matches!(prop.as_str(), "RRULE" | "EXRULE") {
            let mut normalized_parts = Vec::new();
            for part in val.split(';') {
                if let Some(until_raw) = part
                    .strip_prefix("UNTIL=")
                    .or_else(|| part.strip_prefix("until="))
                {
                    if until_raw.len() == 8 && until_raw.bytes().all(|b| b.is_ascii_digit()) {
                        let d = jiff::civil::Date::strptime("%Y%m%d", until_raw)
                            .map_err(Error::invalid)?;
                        let utc_until = time::end_of_day_utc_stamp(d, zone)?;
                        normalized_parts.push(format!("UNTIL={utc_until}"));
                    } else {
                        normalized_parts.push(format!("UNTIL={until_raw}"));
                    }
                } else {
                    normalized_parts.push(part.to_owned());
                }
            }
            format!("{prop}:{}", normalized_parts.join(";"))
        } else if params_raw.is_empty() {
            format!("{prop}:{val}")
        } else {
            let normalized_params = params_raw
                .split(';')
                .map(|param| {
                    if let Some((k, v)) = param.split_once('=')
                        && k.eq_ignore_ascii_case("TZID")
                    {
                        let clean = v.trim_matches('"');
                        let resolved = time::zone(clean)
                            .ok()
                            .and_then(|tz| tz.iana_name().map(str::to_owned))
                            .unwrap_or_else(|| time::canonical_tz_name(clean).to_owned());
                        format!("TZID={resolved}")
                    } else {
                        param.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join(";");
            format!("{prop};{normalized_params}:{val}")
        };
        rule_set.push('\n');
        rule_set.push_str(&line);
        count += 1;
    }
    if count == 0 {
        return Err(Error::invalid("empty recurrence"));
    }
    rule_set.parse().map_err(Error::invalid)
}

fn overlaps(fields: &EventFields, from: i64, to: i64) -> bool {
    fields.start() < to && (fields.end() > from || fields.start() >= from)
}

fn occurrence(event: Event) -> Occurrence {
    Occurrence {
        occurrence_id: format!("{}@{}", event.id, event.fields.start()),
        event,
    }
}

fn expand(
    event: Event,
    from: i64,
    to: i64,
    excluded: Option<&BTreeSet<i64>>,
) -> Result<Vec<Occurrence>> {
    let Some(rule) = &event.fields.rrule else {
        return Ok(if overlaps(&event.fields, from, to) {
            vec![occurrence(event)]
        } else {
            vec![]
        });
    };
    let zone = time::zone(event.fields.timezone.as_deref().unwrap_or("UTC"))?;
    let fields = &event.fields;
    let duration = fields.end() - fields.start();
    let days = if fields.all_day {
        let start = time::date(fields.start_date.as_deref().unwrap())?;
        let end = time::date(fields.end_date.as_deref().unwrap())?;
        Some(
            start
                .until((jiff::Unit::Day, end))
                .map_err(Error::invalid)?
                .get_days(),
        )
    } else {
        None
    };
    let from_bound = from
        .saturating_sub(duration)
        .saturating_sub(if fields.all_day { time::DAY_MS } else { 0 });
    let mut set = recurrence(fields, &zone, rule)?;
    if let Some(begin) = chrono::DateTime::from_timestamp_millis(from_bound) {
        set = set.after(begin.with_timezone(&rrule::Tz::UTC));
    }
    if let Some(end) = chrono::DateTime::from_timestamp_millis(to) {
        set = set.before(end.with_timezone(&rrule::Tz::UTC));
    }
    let output = set.all(10_001);
    if output.dates.len() > 10_000 || output.limited {
        return Err(Error::invalid(
            "recurrence exceeds the expansion limit for this window",
        ));
    }
    let mut occurrences = Vec::new();
    for stamp in output.dates {
        let start = stamp.timestamp_millis();
        if excluded.is_some_and(|set| set.contains(&start)) {
            continue;
        }
        let mut instance = event.clone();
        let fields = &mut instance.fields;
        fields.start_at_ms = Some(start);
        fields.end_at_ms = Some(start + duration);
        if let Some(days) = days {
            let start_day = time::day_of(start, &zone)?;
            let end_day = start_day
                .checked_add(jiff::Span::new().days(days))
                .map_err(Error::invalid)?;
            fields.start_date = Some(start_day.to_string());
            fields.end_date = Some(end_day.to_string());
            fields.end_at_ms = Some(time::midnight(end_day, &zone)?);
        }
        if overlaps(fields, from, to) {
            occurrences.push(occurrence(instance));
        }
    }
    Ok(occurrences)
}
