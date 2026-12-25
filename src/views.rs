use crate::{
    db::{self, Db},
    error::{Error, Result},
    events::{self, Event, EventQuery, Occurrence},
    goals::{self, Goal},
    time,
    todos::{self, Todo, TodoQuery},
    tracking::{self, TrackedItem, TrackedUpdate},
};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt};

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgendaQuery {
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    #[serde(deserialize_with = "flag")]
    pub include_todos: bool,
}

impl Default for AgendaQuery {
    fn default() -> Self {
        Self {
            from_ms: None,
            to_ms: None,
            include_todos: true,
        }
    }
}

fn flag<'de, D: serde::Deserializer<'de>>(de: D) -> std::result::Result<bool, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = bool;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "a boolean or 0/1")
        }
        fn visit_bool<E: serde::de::Error>(self, value: bool) -> std::result::Result<bool, E> {
            Ok(value)
        }
        fn visit_str<E: serde::de::Error>(self, value: &str) -> std::result::Result<bool, E> {
            match value {
                "true" | "1" => Ok(true),
                "false" | "0" => Ok(false),
                _ => Err(E::custom("expected true, false, 0, or 1")),
            }
        }
    }
    de.deserialize_any(Visitor)
}

pub fn day_window(zone: &TimeZone, now: i64, days_from_today: i64) -> Result<(i64, i64)> {
    let date = time::day_of(now, zone)?
        .checked_add(jiff::Span::new().days(days_from_today))
        .map_err(Error::invalid)?;
    Ok((
        time::midnight(date, zone)?,
        time::midnight(date.tomorrow().map_err(Error::invalid)?, zone)?,
    ))
}

#[derive(Debug, Serialize)]
pub struct Agenda {
    pub from_ms: i64,
    pub to_ms: i64,
    pub timezone: String,
    pub events: Vec<Occurrence>,
    pub todos: Vec<Todo>,
}

pub fn agenda(db: &Db, query: AgendaQuery, timezone: &str) -> Result<Agenda> {
    let zone = time::zone(timezone)?;
    let (from, to) = match (query.from_ms, query.to_ms) {
        (Some(from), Some(to)) => (from, to),
        (None, None) => day_window(&zone, db::now_ms(), 0)?,
        _ => {
            return Err(Error::invalid(
                "from_ms and to_ms must be supplied together",
            ));
        }
    };
    let events = events::range(db, &EventQuery::default(), from, to)?;
    let mut todos = if query.include_todos {
        db.read(|db| todos::list(db, &TodoQuery::default()))?
    } else {
        Vec::new()
    };
    let first = time::day_of(from, &zone)?.to_string();
    let last = time::day_of(to - 1, &zone)?.to_string();
    todos.retain(|todo| {
        todo.status == "todo"
            || todo
                .fields
                .due_at_ms
                .is_some_and(|at| (from..to).contains(&at))
            || todo
                .fields
                .due_date
                .as_ref()
                .is_some_and(|date| (&first..=&last).contains(&date))
    });
    Ok(Agenda {
        from_ms: from,
        to_ms: to,
        timezone: timezone.into(),
        events,
        todos,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReminderQuery {
    pub within_mins: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct Reminder {
    pub key: String,
    pub kind: &'static str,
    pub id: String,
    pub title: String,
    pub version: i64,
    pub location: Option<String>,
    pub occurrence_id: Option<String>,
    pub start_at_ms: i64,
    pub trigger_at_ms: i64,
    pub minutes_before: u32,
}

pub fn reminders(db: &Db, query: ReminderQuery, timezone: &str, now: i64) -> Result<Vec<Reminder>> {
    let within = query.within_mins.unwrap_or(20);
    if within > 1_440 {
        return Err(Error::invalid("within_mins must be at most 1440"));
    }
    let cutoff = now.saturating_add(i64::from(within) * time::MINUTE_MS);
    // Keep recently triggered reminders visible across retries and a missed hook tick.
    let from = now.saturating_sub(5 * time::MINUTE_MS);
    let max_offset: u32 = db.read(|conn| {
        Ok(conn.query_row(
        "SELECT coalesce(max(max_reminder_min),0) FROM calendar_events WHERE status='confirmed'",
        [], |row| row.get(0),
    )?)
    })?;
    let mut reminders = Vec::new();
    let to_bound = cutoff
        .saturating_add(i64::from(max_offset) * time::MINUTE_MS)
        .saturating_add(1);
    for occurrence in events::range(
        db,
        &EventQuery::default(),
        from,
        to_bound,
    )? {
        let event = occurrence.event;
        let start = event.fields.start();
        let default = [0];
        let offsets = if event.fields.reminders.is_empty() {
            if event.fields.event_kind == "span" {
                &[][..]
            } else {
                &default
            }
        } else {
            event.fields.reminders.as_slice()
        };
        for &minutes_before in offsets {
            let trigger = start - i64::from(minutes_before) * time::MINUTE_MS;
            if (from..=cutoff).contains(&trigger) {
                reminders.push(Reminder {
                    key: format!("event:{}:{trigger}", occurrence.occurrence_id),
                    kind: "event",
                    id: event.id.clone(),
                    title: event.fields.title.clone(),
                    version: event.version,
                    location: event.fields.location.clone(),
                    occurrence_id: Some(occurrence.occurrence_id.clone()),
                    start_at_ms: start,
                    trigger_at_ms: trigger,
                    minutes_before,
                });
            }
        }
    }
    let zone = time::zone(timezone)?;
    let first_date = time::day_of(from, &zone)?.to_string();
    let last_date = time::day_of(cutoff, &zone)?.to_string();
    let todos = db.read(|conn| {
        Ok(conn
            .prepare_cached(
                "SELECT * FROM todos WHERE status='todo' AND
            (due_at_ms BETWEEN ?1 AND ?2 OR due_date BETWEEN ?3 AND ?4)",
            )?
            .query_map(
                rusqlite::params![from, cutoff, first_date, last_date],
                Todo::row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    for todo in todos {
        let start = match (todo.fields.due_at_ms, todo.fields.due_date) {
            (Some(at), _) => at,
            (_, Some(date)) => time::midnight(time::date(&date)?, &zone)?,
            _ => continue,
        };
        if (from..=cutoff).contains(&start) {
            reminders.push(Reminder {
                key: format!("todo:{}:{start}", todo.id),
                kind: "todo",
                id: todo.id,
                title: todo.fields.title,
                version: todo.version,
                location: None,
                occurrence_id: None,
                start_at_ms: start,
                trigger_at_ms: start,
                minutes_before: 0,
            });
        }
    }
    reminders.sort_unstable_by(|a, b| (a.trigger_at_ms, &a.key).cmp(&(b.trigger_at_ms, &b.key)));
    Ok(reminders)
}

#[derive(Debug, Serialize)]
pub struct Changes {
    pub cursor_ms: i64,
    pub events: Vec<Event>,
    pub todos: Vec<Todo>,
    pub goals: Vec<Goal>,
    pub tracked_items: Vec<TrackedItem>,
    pub tracked_updates: Vec<TrackedUpdate>,
    pub recurrence_overrides: BTreeMap<String, Vec<RecurrenceOverride>>,
}

#[derive(Debug, Serialize)]
pub struct RecurrenceOverride {
    pub original_at_ms: i64,
    pub event_id: Option<String>,
}

pub fn changes(db: &Db, since: i64) -> Result<Changes> {
    if since < 0 {
        return Err(Error::invalid("updated_since_ms must be nonnegative"));
    }
    db.read(|conn| {
        let tx = conn.unchecked_transaction()?;
        let cursor = db::cursor(&tx)?;
        let events = tx
            .prepare_cached(
                "SELECT * FROM calendar_events WHERE updated_at_ms>?1 ORDER BY updated_at_ms,id",
            )?
            .query_map([since], Event::row)?
            .collect::<rusqlite::Result<Vec<Event>>>()?;
        let todos = tx
            .prepare_cached("SELECT * FROM todos WHERE updated_at_ms>?1 ORDER BY updated_at_ms,id")?
            .query_map([since], Todo::row)?
            .collect::<rusqlite::Result<_>>()?;
        let goals = goals::changed_since(&tx, since)?;
        let tracked_items = tracking::changed_items_since(&tx, since)?;
        let tracked_updates = tracking::changed_updates_since(&tx, since)?;
        // Each changed series supplies a replacement snapshot, including an
        // empty list when its last exception disappeared.
        let mut recurrence_overrides = BTreeMap::new();
        for event in &events {
            if event.fields.rrule.is_some() {
                recurrence_overrides.insert(event.id.clone(), Vec::new());
            }
        }
        {
            let mut statement = tx.prepare_cached(
                "SELECT e.id, o.original_at_ms, o.local_event_id
                 FROM calendar_events e JOIN sync_occurrence_overrides o ON o.series_event_id=e.id
                 WHERE e.updated_at_ms>?1 ORDER BY e.id, o.original_at_ms",
            )?;
            let rows = statement.query_map([since], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    RecurrenceOverride {
                        original_at_ms: row.get(1)?,
                        event_id: row.get(2)?,
                    },
                ))
            })?;
            for row in rows {
                let (series, occurrence) = row?;
                recurrence_overrides
                    .entry(series)
                    .or_default()
                    .push(occurrence);
            }
        }
        tx.commit()?;
        Ok(Changes {
            cursor_ms: cursor.max(since),
            events,
            todos,
            goals,
            tracked_items,
            tracked_updates,
            recurrence_overrides,
        })
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreeSlotsQuery {
    pub from_ms: i64,
    pub to_ms: i64,
    #[serde(default = "default_min_mins")]
    pub min_mins: u32,
}

fn default_min_mins() -> u32 {
    30
}

#[derive(Debug, Serialize)]
pub struct FreeSlots {
    pub basis: &'static str,
    pub from_ms: i64,
    pub to_ms: i64,
    pub min_mins: u32,
    pub timezone: String,
    pub slots: Vec<FreeSlot>,
}

#[derive(Debug, Serialize)]
pub struct FreeSlot {
    pub start_at_ms: i64,
    pub end_at_ms: i64,
}

/// Return maximal gaps in confirmed calendar coverage, not a booking guarantee.
pub fn free_slots(db: &Db, query: FreeSlotsQuery, timezone: &str) -> Result<FreeSlots> {
    let FreeSlotsQuery {
        from_ms,
        to_ms,
        min_mins,
    } = query;
    if !(1..=1_440).contains(&min_mins) {
        return Err(Error::invalid("min_mins must be between 1 and 1440"));
    }
    // range validates the window and expands confirmed occurrences in start
    // order, including all-day timezone boundaries and recurrence exceptions.
    let occurrences = events::range(db, &EventQuery::default(), from_ms, to_ms)?;
    let minimum = i64::from(min_mins) * time::MINUTE_MS;
    let mut slots = Vec::new();
    let mut add_gap = |start_at_ms, end_at_ms| {
        if end_at_ms - start_at_ms >= minimum {
            slots.push(FreeSlot {
                start_at_ms,
                end_at_ms,
            });
        }
    };
    let mut cursor = from_ms;
    for occurrence in occurrences {
        let fields = occurrence.event.fields;
        let start = fields.start().max(from_ms);
        let end = fields.end().min(to_ms);
        // A point reminder must not split an otherwise continuous gap.
        if start >= end {
            continue;
        }
        add_gap(cursor, start);
        cursor = cursor.max(end);
        if cursor == to_ms {
            break;
        }
    }
    add_gap(cursor, to_ms);
    Ok(FreeSlots {
        basis: "confirmed_calendar_events",
        from_ms,
        to_ms,
        min_mins,
        timezone: timezone.into(),
        slots,
    })
}
