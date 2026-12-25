use crate::{
    auth::Actor,
    auto_scheduler::{
        availability::minute_of_day_to_ms,
        types::{LocalClockRange, TimeInterval, merge_intervals, subtract_intervals},
    },
    db::{self, Db},
    error::{Error, Result},
    events::{self, Event, EventFields, EventQuery, NewEvent},
    recurrence::parser::{escape_ics_text, fold_ics_line},
    time,
    workdays,
};
use jiff::civil::Weekday as JiffWeekday;
use ring::hmac;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use subtle::ConstantTimeEq;

const BOOKING_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS booking_links (
    id                      TEXT PRIMARY KEY,
    slug                    TEXT NOT NULL UNIQUE,
    title                   TEXT NOT NULL,
    description             TEXT NOT NULL DEFAULT '',
    location                TEXT,
    category                TEXT NOT NULL DEFAULT 'meeting',
    duration_mins           INTEGER NOT NULL,
    slot_step_mins          INTEGER NOT NULL DEFAULT 30,
    buffer_before_mins      INTEGER NOT NULL DEFAULT 10,
    buffer_after_mins       INTEGER NOT NULL DEFAULT 10,
    min_notice_mins         INTEGER NOT NULL DEFAULT 120,
    max_advance_days        INTEGER NOT NULL DEFAULT 30,
    max_bookings_per_day    INTEGER NOT NULL DEFAULT 4,
    allowed_weekdays_json   TEXT NOT NULL,
    daily_windows_json      TEXT NOT NULL,
    respect_workdays        INTEGER NOT NULL DEFAULT 1,
    auto_confirm            INTEGER NOT NULL DEFAULT 1,
    hmac_secret             TEXT NOT NULL,
    enabled                 INTEGER NOT NULL DEFAULT 1,
    created_at_ms           INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS booking_reservations (
    id                      TEXT PRIMARY KEY,
    link_id                 TEXT NOT NULL REFERENCES booking_links(id) ON DELETE CASCADE,
    event_id                TEXT NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    guest_name              TEXT NOT NULL,
    guest_email             TEXT NOT NULL,
    guest_timezone          TEXT NOT NULL,
    guest_notes             TEXT NOT NULL DEFAULT '',
    start_at_ms             INTEGER NOT NULL,
    end_at_ms               INTEGER NOT NULL,
    local_host_date         TEXT NOT NULL,
    status                  TEXT NOT NULL DEFAULT 'active'
                              CHECK (status IN ('active', 'cancelled')),
    created_at_ms           INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_booking_res_link_date
  ON booking_reservations(link_id, status, local_host_date, start_at_ms);
";

pub fn ensure_booking_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(BOOKING_SCHEMA_SQL)?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BookingLink {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub location: Option<String>,
    pub category: String,
    pub duration_mins: u32,
    pub slot_step_mins: u32,
    pub buffer_before_mins: u32,
    pub buffer_after_mins: u32,
    pub min_notice_mins: u32,
    pub max_advance_days: u32,
    pub max_bookings_per_day: u32,
    /// Monday=0..Sunday=6
    pub allowed_weekdays: Vec<u8>,
    pub daily_windows: Vec<LocalClockRange>,
    pub respect_workdays: bool,
    pub auto_confirm: bool,
    #[serde(skip_serializing)]
    hmac_secret: String,
    pub enabled: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewBookingLink {
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub location: Option<String>,
    #[serde(default = "default_meeting")]
    pub category: String,
    pub duration_mins: u32,
    #[serde(default = "default_step")]
    pub slot_step_mins: u32,
    #[serde(default = "default_buffer")]
    pub buffer_before_mins: u32,
    #[serde(default = "default_buffer")]
    pub buffer_after_mins: u32,
    #[serde(default = "default_notice")]
    pub min_notice_mins: u32,
    #[serde(default = "default_advance")]
    pub max_advance_days: u32,
    #[serde(default = "default_daily_cap")]
    pub max_bookings_per_day: u32,
    #[serde(default = "default_weekdays")]
    pub allowed_weekdays: Vec<u8>,
    #[serde(default = "default_windows")]
    pub daily_windows: Vec<LocalClockRange>,
    #[serde(default = "default_true")]
    pub respect_workdays: bool,
    #[serde(default = "default_true")]
    pub auto_confirm: bool,
}

fn default_meeting() -> String {
    "meeting".into()
}
fn default_step() -> u32 {
    30
}
fn default_buffer() -> u32 {
    10
}
fn default_notice() -> u32 {
    120
}
fn default_advance() -> u32 {
    30
}
fn default_daily_cap() -> u32 {
    4
}
fn default_weekdays() -> Vec<u8> {
    vec![0, 1, 2, 3, 4]
}
fn default_windows() -> Vec<LocalClockRange> {
    vec![
        LocalClockRange::hm(9, 30, 12, 0),
        LocalClockRange::hm(14, 0, 17, 30),
    ]
}
fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicSlotsQuery {
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub guest_timezone: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BookableSlot {
    pub start_at_ms: i64,
    pub end_at_ms: i64,
    pub guest_local_start: String,
    pub guest_local_end: String,
    pub guest_date: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PublicBookingManifest {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub location: Option<String>,
    pub duration_mins: u32,
    pub host_timezone: String,
    pub guest_timezone: String,
    pub slots: Vec<BookableSlot>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReserveSlotRequest {
    pub start_at_ms: i64,
    pub guest_name: String,
    pub guest_email: String,
    pub guest_timezone: Option<String>,
    #[serde(default)]
    pub guest_notes: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReservationConfirmation {
    pub reservation_id: String,
    pub event_id: String,
    pub status: String,
    pub slug: String,
    pub title: String,
    pub start_at_ms: i64,
    pub end_at_ms: i64,
    pub guest_name: String,
    pub guest_email: String,
    pub guest_timezone: String,
    pub cancel_token: String,
    pub ics_invite: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelBookingRequest {
    pub reservation_id: String,
    pub cancel_token: String,
    pub reason: Option<String>,
}

pub fn validate_booking_slug(slug: &str) -> Result<String> {
    let trimmed = slug.trim().to_ascii_lowercase();
    if !(3..=64).contains(&trimmed.len())
        || trimmed.starts_with('-')
        || trimmed.ends_with('-')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(Error::invalid(
            "booking slug must be 3..=64 lowercase alphanumeric or '-' characters",
        ));
    }
    Ok(trimmed)
}

fn link_row(row: &Row<'_>) -> rusqlite::Result<BookingLink> {
    let wd_raw: String = row.get("allowed_weekdays_json")?;
    let wd_idx = row.as_ref().column_index("allowed_weekdays_json")?;
    let win_raw: String = row.get("daily_windows_json")?;
    let win_idx = row.as_ref().column_index("daily_windows_json")?;

    Ok(BookingLink {
        id: row.get("id")?,
        slug: row.get("slug")?,
        title: row.get("title")?,
        description: row.get("description")?,
        location: row.get("location")?,
        category: row.get("category")?,
        duration_mins: row.get::<_, i64>("duration_mins")?.max(5) as u32,
        slot_step_mins: row.get::<_, i64>("slot_step_mins")?.max(5) as u32,
        buffer_before_mins: row.get::<_, i64>("buffer_before_mins")?.max(0) as u32,
        buffer_after_mins: row.get::<_, i64>("buffer_after_mins")?.max(0) as u32,
        min_notice_mins: row.get::<_, i64>("min_notice_mins")?.max(0) as u32,
        max_advance_days: row.get::<_, i64>("max_advance_days")?.max(1) as u32,
        max_bookings_per_day: row.get::<_, i64>("max_bookings_per_day")?.max(1) as u32,
        allowed_weekdays: db::decode(wd_raw, wd_idx)?,
        daily_windows: db::decode(win_raw, win_idx)?,
        respect_workdays: row.get::<_, i64>("respect_workdays")? != 0,
        auto_confirm: row.get::<_, i64>("auto_confirm")? != 0,
        hmac_secret: row.get("hmac_secret")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at_ms: row.get("created_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

pub fn create_booking_link(db: &Db, req: NewBookingLink) -> Result<BookingLink> {
    let slug = validate_booking_slug(&req.slug)?;
    if req.title.trim().is_empty() {
        return Err(Error::invalid("booking link title is required"));
    }
    if !(10..=480).contains(&req.duration_mins) {
        return Err(Error::invalid("duration_mins must be 10..=480"));
    }
    if !(5..=240).contains(&req.slot_step_mins) {
        return Err(Error::invalid("slot_step_mins must be 5..=240"));
    }
    if req.max_advance_days == 0 || req.max_advance_days > 365 {
        return Err(Error::invalid("max_advance_days must be 1..=365"));
    }
    if req.allowed_weekdays.is_empty() || req.allowed_weekdays.iter().any(|&d| d > 6) {
        return Err(Error::invalid("allowed_weekdays must be nonempty in 0..=6"));
    }
    if req.daily_windows.is_empty() {
        return Err(Error::invalid("daily_windows cannot be empty"));
    }
    for w in &req.daily_windows {
        w.validate()?;
    }

    let secret = format!("{}{}", db::new_id(), db::new_id());
    db.write(|tx| {
        ensure_booking_tables(tx)?;
        let id = db::new_id();
        let now = db::now_ms();
        tx.execute(
            "INSERT INTO booking_links(
                id,slug,title,description,location,category,duration_mins,slot_step_mins,
                buffer_before_mins,buffer_after_mins,min_notice_mins,max_advance_days,
                max_bookings_per_day,allowed_weekdays_json,daily_windows_json,
                respect_workdays,auto_confirm,hmac_secret,enabled,created_at_ms,updated_at_ms
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,1,?19,?19)",
            params![
                id,
                slug,
                req.title.trim(),
                req.description.trim(),
                req.location.as_deref().map(str::trim),
                req.category,
                i64::from(req.duration_mins),
                i64::from(req.slot_step_mins),
                i64::from(req.buffer_before_mins),
                i64::from(req.buffer_after_mins),
                i64::from(req.min_notice_mins),
                i64::from(req.max_advance_days),
                i64::from(req.max_bookings_per_day),
                db::encode(&req.allowed_weekdays)?,
                db::encode(&req.daily_windows)?,
                i64::from(req.respect_workdays),
                i64::from(req.auto_confirm),
                secret,
                now
            ],
        )
        .map_err(|err| match err {
            rusqlite::Error::SqliteFailure(e, _)
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                Error::conflict("booking link slug is already in use")
            }
            other => Error::from(other),
        })?;
        Ok(tx.query_row(
            "SELECT * FROM booking_links WHERE id=?1",
            [&id],
            link_row,
        )?)
    })
}

pub fn list_booking_links(db: &Db) -> Result<Vec<BookingLink>> {
    db.read(|conn| {
        ensure_booking_tables(conn)?;
        Ok(conn
            .prepare_cached("SELECT * FROM booking_links ORDER BY created_at_ms DESC, id")?
            .query_map([], link_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

pub fn delete_booking_link(db: &Db, id: &str) -> Result<()> {
    db.write(|tx| {
        ensure_booking_tables(tx)?;
        let n = tx.execute("DELETE FROM booking_links WHERE id=?1", [id])?;
        if n == 0 {
            return Err(Error::NotFound("booking link"));
        }
        Ok(())
    })
}

pub fn get_active_link_by_slug(conn: &Connection, slug: &str) -> Result<BookingLink> {
    ensure_booking_tables(conn)?;
    let clean = validate_booking_slug(slug)?;
    conn.query_row(
        "SELECT * FROM booking_links WHERE slug=?1 AND enabled=1",
        [&clean],
        link_row,
    )
    .optional()?
    .ok_or(Error::NotFound("booking link"))
}

/// Compute anonymized public bookable slots for `slug`, enforcing `min_notice_mins`,
/// `max_advance_days`, `allowed_weekdays`, official `workdays` notices, `max_bookings_per_day`,
/// and buffer-dilated busy intervals from confirmed & tentative `calendar_events`!
pub fn compute_bookable_slots(
    db: &Db,
    slug: &str,
    query: PublicSlotsQuery,
    host_timezone: &str,
    now_ms: i64,
) -> Result<PublicBookingManifest> {
    let host_zone = time::zone(host_timezone)?;
    let guest_tz_name = query.guest_timezone.as_deref().unwrap_or(host_timezone);
    let guest_zone = time::zone(guest_tz_name)?;

    let link = db.read(|conn| get_active_link_by_slug(conn, slug))?;

    let min_start = now_ms.saturating_add(i64::from(link.min_notice_mins) * 60_000);
    let max_end = now_ms.saturating_add(i64::from(link.max_advance_days) * time::DAY_MS);

    let win_from = query.from_ms.unwrap_or(min_start).max(min_start);
    let win_to = query.to_ms.unwrap_or(max_end).min(max_end);
    if win_to <= win_from {
        return Ok(PublicBookingManifest {
            slug: link.slug,
            title: link.title,
            description: link.description,
            location: link.location,
            duration_mins: link.duration_mins,
            host_timezone: host_timezone.to_owned(),
            guest_timezone: guest_tz_name.to_owned(),
            slots: Vec::new(),
        });
    }

    let raw_slots = compute_available_intervals_for_link(
        db,
        &link,
        win_from,
        win_to,
        host_timezone,
        &host_zone,
    )?;

    let slots = raw_slots
        .into_iter()
        .map(|iv| {
            let gs = time::timestamp(iv.start_ms)
                .map(|t| t.to_zoned(guest_zone.clone()))
                .unwrap();
            let ge = time::timestamp(iv.end_ms)
                .map(|t| t.to_zoned(guest_zone.clone()))
                .unwrap();
            BookableSlot {
                start_at_ms: iv.start_ms,
                end_at_ms: iv.end_ms,
                guest_local_start: gs.strftime("%Y-%m-%dT%H:%M%:z").to_string(),
                guest_local_end: ge.strftime("%Y-%m-%dT%H:%M%:z").to_string(),
                guest_date: gs.date().to_string(),
            }
        })
        .collect();

    Ok(PublicBookingManifest {
        slug: link.slug,
        title: link.title,
        description: link.description,
        location: link.location,
        duration_mins: link.duration_mins,
        host_timezone: host_timezone.to_owned(),
        guest_timezone: guest_tz_name.to_owned(),
        slots,
    })
}

fn compute_available_intervals_for_link(
    db: &Db,
    link: &BookingLink,
    win_from: i64,
    win_to: i64,
    _host_tz_name: &str,
    host_zone: &jiff::tz::TimeZone,
) -> Result<Vec<TimeInterval>> {
    let horizon = TimeInterval::new(win_from, win_to)?;
    let first_date = time::day_of(win_from, host_zone)?;
    let last_date = time::day_of(win_to - 1, host_zone)?;
    let after_last = last_date.tomorrow().map_err(Error::invalid)?;

    let (wd_notices, daily_counts, tentative_spans) = db.read(|conn| {
        let f_str = first_date.to_string();
        let l_str = after_last.to_string();
        let wds = workdays::range(conn, Some(&f_str), Some(&l_str))?;

        let mut counts = BTreeMap::<String, u32>::new();
        let mut stmt = conn.prepare_cached(
            "SELECT local_host_date, count(*) FROM booking_reservations
             WHERE link_id=?1 AND status='active' AND local_host_date >= ?2 AND local_host_date < ?3
             GROUP BY local_host_date",
        )?;
        let rows = stmt.query_map(params![link.id, f_str, l_str], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for r in rows {
            let (d, c) = r?;
            counts.insert(d, c.max(0) as u32);
        }

        // Also block tentative booking reservations so unconfirmed guest holds cannot be double-booked!
        let mut res_stmt = conn.prepare_cached(
            "SELECT start_at_ms, end_at_ms FROM booking_reservations
             WHERE status='active' AND end_at_ms > ?1 AND start_at_ms < ?2",
        )?;
        let holds = res_stmt
            .query_map(params![win_from, win_to], |r| {
                Ok(TimeInterval {
                    start_ms: r.get(0)?,
                    end_ms: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok((wds, counts, holds))
    })?;

    let mut notice_map = BTreeMap::<String, bool>::new();
    for n in wd_notices {
        notice_map.insert(n.date, !n.off_day);
    }

    let pad_before_ms = i64::from(link.buffer_before_mins) * 60_000;
    let pad_after_ms = i64::from(link.buffer_after_mins) * 60_000;

    // Fetch confirmed occurrences with buffer lookbehind/lookahead so edge buffers are honored.
    let occs = events::range(
        db,
        &EventQuery::default(),
        win_from.saturating_sub(pad_after_ms + 3_600_000),
        win_to.saturating_add(pad_before_ms + 3_600_000),
    )?;
    let mut dilated_busy = Vec::with_capacity(occs.len() + tentative_spans.len());
    for occ in occs {
        let s = occ.event.fields.start();
        let e = occ.event.fields.end();
        if e > s {
            dilated_busy.push(TimeInterval { start_ms: s, end_ms: e }.dilated(pad_after_ms, pad_before_ms));
        }
    }
    for hold in tentative_spans {
        dilated_busy.push(hold.dilated(pad_after_ms, pad_before_ms));
    }
    let merged_busy = merge_intervals(dilated_busy);

    let mut allowed_windows = Vec::new();
    let mut cur_d = first_date;
    loop {
        let d_key = cur_d.to_string();
        let booked_today = daily_counts.get(&d_key).copied().unwrap_or(0);
        if booked_today < link.max_bookings_per_day {
            let wd_num = weekday_u8(cur_d.weekday());
            let day_allowed = if link.respect_workdays
                && let Some(&is_work) = notice_map.get(&d_key)
            {
                is_work
            } else {
                link.allowed_weekdays.contains(&wd_num)
            };

            if day_allowed {
                for r in &link.daily_windows {
                    let s_ms = minute_of_day_to_ms(cur_d, r.start_minute_of_day, host_zone)?;
                    let e_ms = minute_of_day_to_ms(cur_d, r.end_minute_of_day, host_zone)?;
                    if e_ms > s_ms
                        && let Some(clamped) = (TimeInterval {
                            start_ms: s_ms,
                            end_ms: e_ms,
                        })
                        .intersect(horizon)
                    {
                        allowed_windows.push(clamped);
                    }
                }
            }
        }
        if cur_d >= last_date {
            break;
        }
        cur_d = cur_d.tomorrow().map_err(Error::invalid)?;
    }

    let free_spans = subtract_intervals(&allowed_windows, &merged_busy);
    let dur_ms = i64::from(link.duration_mins) * 60_000;
    let step_ms = i64::from(link.slot_step_mins) * 60_000;

    let mut candidates = Vec::new();
    for span in free_spans {
        if span.duration_ms() < dur_ms {
            continue;
        }
        let day_midnight = time::day_of(span.start_ms, host_zone)
            .and_then(|d| time::midnight(d, host_zone))
            .unwrap_or(0);
        let rem = (span.start_ms - day_midnight).rem_euclid(step_ms);
        let mut t = if rem == 0 {
            span.start_ms
        } else {
            span.start_ms + (step_ms - rem)
        };
        while t + dur_ms <= span.end_ms {
            candidates.push(TimeInterval {
                start_ms: t,
                end_ms: t + dur_ms,
            });
            t += step_ms;
        }
    }

    Ok(candidates)
}

/// Atomically reserve a public booking slot, re-verifying inside the SQLite write lock
/// that `start_at_ms` is still bookable (preventing concurrent double-booking races!).
pub fn reserve_public_slot(
    db: &Db,
    slug: &str,
    req: ReserveSlotRequest,
    host_timezone: &str,
    now_ms: i64,
) -> Result<ReservationConfirmation> {
    let guest_name = req.guest_name.trim();
    let guest_email = req.guest_email.trim();
    if guest_name.is_empty() || guest_name.len() > 120 {
        return Err(Error::invalid("guest_name is required (1..=120 chars)"));
    }
    if !guest_email.contains('@') || guest_email.len() > 160 {
        return Err(Error::invalid("valid guest_email is required"));
    }
    let guest_tz = req
        .guest_timezone
        .as_deref()
        .unwrap_or(host_timezone)
        .to_owned();
    let _ = time::zone(&guest_tz)?;
    let host_zone = time::zone(host_timezone)?;

    let link = db.read(|conn| get_active_link_by_slug(conn, slug))?;
    let dur_ms = i64::from(link.duration_mins) * 60_000;
    let end_at_ms = req.start_at_ms.saturating_add(dur_ms);

    // Pre-validate against full slot rules (workdays, notice, step alignment, confirmed events).
    let valid_slots = compute_available_intervals_for_link(
        db,
        &link,
        req.start_at_ms,
        end_at_ms,
        host_timezone,
        &host_zone,
    )?;
    if !valid_slots.iter().any(|s| s.start_ms == req.start_at_ms && s.end_ms == end_at_ms) {
        return Err(Error::conflict(
            "requested slot is no longer available or outside booking rules",
        ));
    }

    let local_host_date = time::day_of(req.start_at_ms, &host_zone)?.to_string();
    let pad_before = i64::from(link.buffer_before_mins) * 60_000;
    let pad_after = i64::from(link.buffer_after_mins) * 60_000;

    db.write(|tx| {
        ensure_booking_tables(tx)?;
        let fresh_link = get_active_link_by_slug(tx, slug)?;

        // Re-check race condition inside IMMEDIATE write transaction!
        let overlapping_res: i64 = tx.query_row(
            "SELECT count(*) FROM booking_reservations
             WHERE status='active' AND start_at_ms < ?2 AND end_at_ms > ?1",
            params![
                req.start_at_ms.saturating_sub(pad_before),
                end_at_ms.saturating_add(pad_after)
            ],
            |r| r.get(0),
        )?;
        if overlapping_res > 0 {
            return Err(Error::conflict("slot was just booked by another guest"));
        }

        let day_count: i64 = tx.query_row(
            "SELECT count(*) FROM booking_reservations
             WHERE link_id=?1 AND status='active' AND local_host_date=?2",
            params![fresh_link.id, local_host_date],
            |r| r.get(0),
        )?;
        if day_count >= i64::from(fresh_link.max_bookings_per_day) {
            return Err(Error::conflict("daily booking limit reached for this date"));
        }

        let reservation_id = db::new_id();
        let status = if fresh_link.auto_confirm {
            "confirmed"
        } else {
            "tentative"
        };
        let mut fields = EventFields {
            title: format!("{} — {}", fresh_link.title, guest_name),
            description: format!(
                "Booked via /{}\nGuest: {} <{}>\nTimezone: {}\n{}",
                fresh_link.slug,
                guest_name,
                guest_email,
                guest_tz,
                req.guest_notes.trim()
            )
            .trim()
            .to_owned(),
            location: fresh_link.location.clone(),
            category: fresh_link.category.clone(),
            event_kind: "span".into(),
            all_day: false,
            start_at_ms: Some(req.start_at_ms),
            end_at_ms: Some(end_at_ms),
            start_date: None,
            end_date: None,
            timezone: Some(host_timezone.to_owned()),
            rrule: None,
            priority: 2,
            confidence: (!fresh_link.auto_confirm).then_some(0.95),
            reminders: vec![15],
        };
        fields.validate(host_timezone)?;

        let actor = if fresh_link.auto_confirm {
            Actor::Human
        } else {
            Actor::Agent
        };
        let ev = Event::new(
            tx,
            NewEvent {
                external_id: Some(format!("booking:{reservation_id}")),
                source_ref: Some(format!("booking-link:{}", fresh_link.slug)),
                fields,
            },
            "booking",
            status,
            actor.name(),
            None,
        )?;
        db::mirror_change(tx, "event", &ev.id, ev.active(), false)?;

        tx.execute(
            "INSERT INTO booking_reservations(
                id,link_id,event_id,guest_name,guest_email,guest_timezone,guest_notes,
                start_at_ms,end_at_ms,local_host_date,status,created_at_ms,updated_at_ms
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'active',?11,?11)",
            params![
                reservation_id,
                fresh_link.id,
                ev.id,
                guest_name,
                guest_email,
                guest_tz,
                req.guest_notes.trim(),
                req.start_at_ms,
                end_at_ms,
                local_host_date,
                now_ms
            ],
        )?;

        let cancel_token = sign_cancellation_token(&fresh_link.hmac_secret, &reservation_id);
        let ics_invite = build_booking_ics_invite(
            &ev.ics_uid,
            &ev.fields.title,
            &ev.fields.description,
            ev.fields.location.as_deref(),
            req.start_at_ms,
            end_at_ms,
            guest_name,
            guest_email,
            now_ms,
        )?;

        Ok(ReservationConfirmation {
            reservation_id,
            event_id: ev.id,
            status: status.to_owned(),
            slug: fresh_link.slug,
            title: fresh_link.title,
            start_at_ms: req.start_at_ms,
            end_at_ms,
            guest_name: guest_name.to_owned(),
            guest_email: guest_email.to_owned(),
            guest_timezone: guest_tz,
            cancel_token,
            ics_invite,
        })
    })
}

/// Cancel a guest reservation using its HMAC-SHA256 `cancel_token`, freeing the slot immediately!
pub fn cancel_public_booking(
    db: &Db,
    slug: &str,
    req: CancelBookingRequest,
) -> Result<()> {
    let clean_slug = validate_booking_slug(slug)?;
    db.write(|tx| {
        ensure_booking_tables(tx)?;
        let (link_secret, event_id, res_status): (String, String, String) = tx
            .query_row(
                "SELECT l.hmac_secret, r.event_id, r.status
                 FROM booking_reservations r
                 JOIN booking_links l ON l.id = r.link_id
                 WHERE r.id=?1 AND l.slug=?2",
                params![req.reservation_id, clean_slug],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or(Error::NotFound("booking reservation"))?;

        if !verify_cancellation_token(&link_secret, &req.reservation_id, &req.cancel_token) {
            return Err(Error::Forbidden);
        }
        if res_status == "cancelled" {
            return Ok(());
        }

        let now = db::now_ms();
        tx.execute(
            "UPDATE booking_reservations SET status='cancelled', updated_at_ms=?2 WHERE id=?1",
            params![req.reservation_id, now],
        )?;

        if let Some(mut ev) = Event::load(tx, &event_id)?
            && ev.status != "cancelled"
        {
            let before = ev.clone();
            ev.status = "cancelled".into();
            ev.advance(tx)?;
            ev.save(
                tx,
                Some(&before),
                "guest:booking",
                "cancelled",
                req.reason.as_deref(),
            )?;
            db::mirror_change(tx, "event", &ev.id, false, before.active())?;
        }
        Ok(())
    })
}

fn sign_cancellation_token(secret: &str, reservation_id: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, reservation_id.as_bytes());
    let mut out = String::with_capacity(64);
    for b in tag.as_ref() {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn verify_cancellation_token(secret: &str, reservation_id: &str, token: &str) -> bool {
    let expected = sign_cancellation_token(secret, reservation_id);
    let trimmed = token.trim();
    let mut padded = [0u8; 64];
    let n = trimmed.len().min(64);
    for (dst, &src) in padded[..n].iter_mut().zip(&trimmed.as_bytes()[..n]) {
        *dst = src.to_ascii_lowercase();
    }
    let len_eq = (trimmed.len() as u64).ct_eq(&64u64);
    let val_eq = padded.ct_eq(expected.as_bytes());
    bool::from(len_eq & val_eq)
}

#[allow(clippy::too_many_arguments)]
fn build_booking_ics_invite(
    uid: &str,
    summary: &str,
    description: &str,
    location: Option<&str>,
    start_ms: i64,
    end_ms: i64,
    guest_name: &str,
    guest_email: &str,
    now_ms: i64,
) -> Result<String> {
    let dtstamp = time::timestamp(now_ms)?.strftime("%Y%m%dT%H%M%SZ").to_string();
    let dtstart = time::timestamp(start_ms)?.strftime("%Y%m%dT%H%M%SZ").to_string();
    let dtend = time::timestamp(end_ms)?.strftime("%Y%m%dT%H%M%SZ").to_string();

    let mut out = String::new();
    for h in [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//aumnertic//aumn-cal//EN",
        "CALSCALE:GREGORIAN",
        "METHOD:REQUEST",
        "BEGIN:VEVENT",
    ] {
        out.push_str(&fold_ics_line(h));
    }
    out.push_str(&fold_ics_line(&format!("UID:{}", escape_ics_text(uid))));
    out.push_str(&fold_ics_line(&format!("DTSTAMP:{dtstamp}")));
    out.push_str(&fold_ics_line("SEQUENCE:0"));
    out.push_str(&fold_ics_line(&format!("DTSTART:{dtstart}")));
    out.push_str(&fold_ics_line(&format!("DTEND:{dtend}")));
    out.push_str(&fold_ics_line(&format!("SUMMARY:{}", escape_ics_text(summary))));
    if !description.is_empty() {
        out.push_str(&fold_ics_line(&format!(
            "DESCRIPTION:{}",
            escape_ics_text(description)
        )));
    }
    if let Some(loc) = location {
        out.push_str(&fold_ics_line(&format!("LOCATION:{}", escape_ics_text(loc))));
    }
    out.push_str(&fold_ics_line(&format!(
        "ATTENDEE;CN=\"{}\";PARTSTAT=ACCEPTED;RSVP=FALSE:mailto:{}",
        escape_ics_text(guest_name),
        guest_email.to_ascii_lowercase()
    )));
    out.push_str(&fold_ics_line("STATUS:CONFIRMED"));
    out.push_str(&fold_ics_line("END:VEVENT"));
    out.push_str(&fold_ics_line("END:VCALENDAR"));
    Ok(out)
}

fn weekday_u8(wd: JiffWeekday) -> u8 {
    match wd {
        JiffWeekday::Monday => 0,
        JiffWeekday::Tuesday => 1,
        JiffWeekday::Wednesday => 2,
        JiffWeekday::Thursday => 3,
        JiffWeekday::Friday => 4,
        JiffWeekday::Saturday => 5,
        JiffWeekday::Sunday => 6,
    }
}
