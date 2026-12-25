use crate::{
    auth,
    config,
    db::{self, Db},
    error::{Error, Result},
    events::{Event, EventFields, NewEvent},
    recurrence::parser::{
        ContentLine, format_rrule_spec, parse_ics_date, parse_ics_datetime_in_registry,
        parse_ics_duration_seconds, parse_rrule_spec, unescape_ics_text, unfold_ics_lines,
    },
    recurrence::vtimezone::TimezoneRegistry,
    time,
};
use reqwest::{
    StatusCode,
    header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED},
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, net::IpAddr, time::Duration};
use url::Url;

const MIN_POLL_INTERVAL_SECS: i64 = 300;
const DEFAULT_POLL_INTERVAL_SECS: i64 = 1_800;
const MAX_POLL_INTERVAL_SECS: i64 = 86_400;
const MAX_FEED_BYTES: usize = 8 * 1024 * 1024;

const SUBSCRIPTION_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS ical_subscriptions (
    id                      TEXT PRIMARY KEY,
    name                    TEXT NOT NULL,
    provider_flavor         TEXT NOT NULL,
    feed_url                TEXT NOT NULL UNIQUE,
    default_category        TEXT NOT NULL DEFAULT 'general',
    etag                    TEXT,
    last_modified_hdr       TEXT,
    last_body_sha256        TEXT,
    remote_cal_name         TEXT,
    remote_timezone         TEXT,
    refresh_interval_secs   INTEGER NOT NULL DEFAULT 1800,
    consecutive_failures    INTEGER NOT NULL DEFAULT 0,
    last_error              TEXT,
    last_polled_at_ms       INTEGER,
    next_poll_at_ms         INTEGER NOT NULL,
    enabled                 INTEGER NOT NULL DEFAULT 1,
    created_at_ms           INTEGER NOT NULL,
    updated_at_ms           INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS ical_subscription_items (
    subscription_id         TEXT NOT NULL REFERENCES ical_subscriptions(id) ON DELETE CASCADE,
    remote_uid              TEXT NOT NULL,
    local_event_id          TEXT NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    content_hash            TEXT NOT NULL,
    updated_at_ms           INTEGER NOT NULL,
    PRIMARY KEY(subscription_id, remote_uid)
);
";

pub fn ensure_subscription_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(SUBSCRIPTION_SCHEMA_SQL)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFlavor {
    GoogleIcs,
    AppleWebcal,
    NextcloudIcs,
    #[default]
    GenericIcal,
}

impl ProviderFlavor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GoogleIcs => "google_ics",
            Self::AppleWebcal => "apple_webcal",
            Self::NextcloudIcs => "nextcloud_ics",
            Self::GenericIcal => "generic_ical",
        }
    }

    pub fn from_str_or_url(raw: Option<&str>, url_text: &str) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("google" | "google_ics") => return Self::GoogleIcs,
            Some("apple" | "icloud" | "apple_webcal") => return Self::AppleWebcal,
            Some("nextcloud" | "nextcloud_ics") => return Self::NextcloudIcs,
            Some("generic" | "generic_ical") => return Self::GenericIcal,
            _ => {}
        }
        let lowered = url_text.to_ascii_lowercase();
        if lowered.starts_with("webcal://")
            || lowered.starts_with("webcals://")
            || lowered.contains("icloud.com")
        {
            Self::AppleWebcal
        } else if lowered.contains("calendar.google.com") || lowered.contains("googleusercontent") {
            Self::GoogleIcs
        } else if lowered.contains("remote.php/dav") || lowered.contains("nextcloud") {
            Self::NextcloudIcs
        } else {
            Self::GenericIcal
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IcalSubscription {
    pub id: String,
    pub name: String,
    pub provider_flavor: ProviderFlavor,
    pub feed_url: String,
    pub default_category: String,
    pub etag: Option<String>,
    pub last_modified_hdr: Option<String>,
    pub last_body_sha256: Option<String>,
    pub remote_cal_name: Option<String>,
    pub remote_timezone: Option<String>,
    pub refresh_interval_secs: i64,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    pub last_polled_at_ms: Option<i64>,
    pub next_poll_at_ms: i64,
    pub enabled: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewIcalSubscription {
    pub name: String,
    pub feed_url: String,
    pub provider_flavor: Option<String>,
    #[serde(default = "default_general_category")]
    pub default_category: String,
    pub refresh_interval_secs: Option<i64>,
}

fn default_general_category() -> String {
    "general".into()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PollOutcome {
    pub subscription_id: String,
    pub not_modified: bool,
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub vanished_cancelled: usize,
    pub remote_cal_name: Option<String>,
    pub remote_timezone: Option<String>,
    pub next_poll_at_ms: i64,
}

#[derive(Clone, Debug)]
pub struct ParsedFeedMetadata {
    pub cal_name: Option<String>,
    pub cal_timezone: Option<String>,
    pub suggested_ttl_secs: Option<i64>,
    pub events: Vec<ParsedFeedEvent>,
}

#[derive(Clone, Debug)]
pub struct ParsedFeedEvent {
    pub remote_uid: String,
    pub status: String,
    pub fields: EventFields,
    pub content_hash: String,
}

/// Normalize `webcal://` and `webcals://` URLs to `https://` and validate against SSRF
/// (allowing `https://` on public hosts or `http://` strictly on loopback `127.0.0.1`/`localhost`/`[::1]`).
pub fn normalize_and_validate_feed_url(raw: &str) -> Result<Url> {
    let trimmed = raw.trim();
    let rewritten = if let Some(rest) = trimmed.strip_prefix("webcal://") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("webcals://") {
        format!("https://{rest}")
    } else {
        trimmed.to_owned()
    };

    let url = Url::parse(&rewritten).map_err(Error::invalid)?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(Error::invalid(
            "subscription URL must not contain userinfo or fragments",
        ));
    }

    match url.scheme() {
        "https" => {
            if let Some(host) = url.host_str()
                && let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
                && is_blocked_metadata_ip(ip)
            {
                return Err(Error::invalid("subscription URL targets restricted IP range"));
            }
            Ok(url)
        }
        "http" => {
            let is_loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
            if !is_loopback {
                return Err(Error::invalid(
                    "plain HTTP subscription URLs are allowed only on loopback",
                ));
            }
            Ok(url)
        }
        other => Err(Error::invalid(format!(
            "unsupported subscription URL scheme: {other}"
        ))),
    }
}

fn is_blocked_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local() || v4.is_broadcast() || v4.is_unspecified(),
        IpAddr::V6(v6) => v6.is_unspecified() || v6.is_unicast_link_local(),
    }
}

fn subscription_row(row: &Row<'_>) -> rusqlite::Result<IcalSubscription> {
    let flavor_raw: String = row.get("provider_flavor")?;
    let feed_url: String = row.get("feed_url")?;
    Ok(IcalSubscription {
        id: row.get("id")?,
        name: row.get("name")?,
        provider_flavor: ProviderFlavor::from_str_or_url(Some(&flavor_raw), &feed_url),
        feed_url,
        default_category: row.get("default_category")?,
        etag: row.get("etag")?,
        last_modified_hdr: row.get("last_modified_hdr")?,
        last_body_sha256: row.get("last_body_sha256")?,
        remote_cal_name: row.get("remote_cal_name")?,
        remote_timezone: row.get("remote_timezone")?,
        refresh_interval_secs: row.get("refresh_interval_secs")?,
        consecutive_failures: row.get::<_, i64>("consecutive_failures")?.max(0) as u32,
        last_error: row.get("last_error")?,
        last_polled_at_ms: row.get("last_polled_at_ms")?,
        next_poll_at_ms: row.get("next_poll_at_ms")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at_ms: row.get("created_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

pub fn register_subscription(db: &Db, req: NewIcalSubscription) -> Result<IcalSubscription> {
    if req.name.trim().is_empty() {
        return Err(Error::invalid("subscription name is required"));
    }
    if !matches!(
        req.default_category.as_str(),
        "class" | "deadline" | "meeting" | "contest" | "personal" | "infra" | "general"
    ) {
        return Err(Error::invalid("invalid default_category"));
    }
    let normalized_url = normalize_and_validate_feed_url(&req.feed_url)?;
    let flavor = ProviderFlavor::from_str_or_url(
        req.provider_flavor.as_deref(),
        &req.feed_url,
    );
    let interval = req
        .refresh_interval_secs
        .unwrap_or(DEFAULT_POLL_INTERVAL_SECS)
        .clamp(MIN_POLL_INTERVAL_SECS, MAX_POLL_INTERVAL_SECS);

    db.write(|tx| {
        ensure_subscription_tables(tx)?;
        let now = db::now_ms();
        let id = db::new_id();
        tx.execute(
            "INSERT INTO ical_subscriptions(
                id,name,provider_flavor,feed_url,default_category,refresh_interval_secs,
                next_poll_at_ms,enabled,created_at_ms,updated_at_ms
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,1,?7,?7)",
            params![
                id,
                req.name.trim(),
                flavor.as_str(),
                normalized_url.as_str(),
                req.default_category,
                interval,
                now
            ],
        )
        .map_err(|err| match err {
            rusqlite::Error::SqliteFailure(e, _)
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                Error::conflict("an iCal subscription for this feed_url already exists")
            }
            other => Error::from(other),
        })?;
        Ok(tx.query_row(
            "SELECT * FROM ical_subscriptions WHERE id=?1",
            [&id],
            subscription_row,
        )?)
    })
}

pub fn list_subscriptions(db: &Db) -> Result<Vec<IcalSubscription>> {
    db.read(|conn| {
        ensure_subscription_tables(conn)?;
        Ok(conn
            .prepare_cached("SELECT * FROM ical_subscriptions ORDER BY created_at_ms, id")?
            .query_map([], subscription_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

pub fn get_subscription(db: &Db, id: &str) -> Result<IcalSubscription> {
    db.read(|conn| {
        ensure_subscription_tables(conn)?;
        conn.query_row(
            "SELECT * FROM ical_subscriptions WHERE id=?1",
            [id],
            subscription_row,
        )
        .optional()?
        .ok_or(Error::NotFound("ical subscription"))
    })
}

pub fn due_subscriptions(db: &Db, now_ms: i64) -> Result<Vec<IcalSubscription>> {
    db.read(|conn| {
        ensure_subscription_tables(conn)?;
        Ok(conn
            .prepare_cached(
                "SELECT * FROM ical_subscriptions
                 WHERE enabled=1 AND next_poll_at_ms <= ?1
                 ORDER BY next_poll_at_ms ASC LIMIT 32",
            )?
            .query_map([now_ms], subscription_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

/// Parse a provider `.ics` feed (Google Calendar, Apple iCloud `webcal`, Nextcloud, etc.),
/// extracting `X-WR-CALNAME`, `X-WR-TIMEZONE`, RFC 7986 `REFRESH-INTERVAL` / `X-PUBLISHED-TTL`,
/// Apple `X-APPLE-STRUCTURED-LOCATION`, and normalized `VEVENT` items.
pub fn parse_provider_feed(
    ics_body: &str,
    flavor: ProviderFlavor,
    default_category: &str,
    fallback_timezone: &str,
) -> Result<ParsedFeedMetadata> {
    let lines = unfold_ics_lines(ics_body)?;
    let mut registry = TimezoneRegistry::from_ics_lines(&lines)?;

    let mut cal_name: Option<String> = None;
    let mut cal_timezone: Option<String> = None;
    let mut suggested_ttl_secs: Option<i64> = None;
    let mut stack = Vec::<String>::new();
    let mut vevent_props = Vec::<ContentLine>::new();
    let mut alarm_mins = Vec::<u32>::new();
    let mut raw_blocks = Vec::<(Vec<ContentLine>, Vec<u32>)>::new();

    for raw in &lines {
        let cl = ContentLine::parse(raw)?;
        match cl.name.as_str() {
            "BEGIN" => {
                let comp = cl.value.trim().to_ascii_uppercase();
                if stack.is_empty() && comp != "VCALENDAR" {
                    return Err(Error::invalid("expected BEGIN:VCALENDAR in subscription feed"));
                }
                stack.push(comp);
            }
            "END" => {
                let comp = cl.value.trim().to_ascii_uppercase();
                if stack.pop().as_deref() != Some(comp.as_str()) {
                    return Err(Error::invalid("mismatched component END in subscription feed"));
                }
                if comp == "VEVENT" && stack.iter().map(String::as_str).eq(["VCALENDAR"]) {
                    raw_blocks.push((
                        std::mem::take(&mut vevent_props),
                        std::mem::take(&mut alarm_mins),
                    ));
                }
            }
            "NAME" | "X-WR-CALNAME" if stack.iter().map(String::as_str).eq(["VCALENDAR"]) => {
                let text = unescape_ics_text(&cl.value);
                if !text.trim().is_empty() {
                    cal_name = Some(text.trim().to_owned());
                }
            }
            "TIMEZONE-ID" | "X-WR-TIMEZONE"
                if stack.iter().map(String::as_str).eq(["VCALENDAR"]) =>
            {
                let tz_text = unescape_ics_text(&cl.value);
                if time::zone(&tz_text).is_ok() {
                    let _ = registry.ensure_zone(&tz_text);
                    cal_timezone = Some(tz_text.trim().to_owned());
                }
            }
            "REFRESH-INTERVAL" | "X-PUBLISHED-TTL"
                if stack.iter().map(String::as_str).eq(["VCALENDAR"]) =>
            {
                if let Ok(secs) = parse_ics_duration_seconds(&cl.value)
                    && secs > 0
                {
                    suggested_ttl_secs = Some(secs.clamp(MIN_POLL_INTERVAL_SECS, MAX_POLL_INTERVAL_SECS));
                }
            }
            "TRIGGER"
                if stack
                    .iter()
                    .map(String::as_str)
                    .eq(["VCALENDAR", "VEVENT", "VALARM"]) =>
            {
                let is_end = cl
                    .param("RELATED")
                    .is_some_and(|r| r.eq_ignore_ascii_case("END"));
                if !is_end {
                    let val = cl.value.trim();
                    if let Some(neg) = val.strip_prefix('-') {
                        if let Ok(secs) = parse_ics_duration_seconds(neg)
                            && secs >= 0
                            && secs % 60 == 0
                            && let Ok(m) = u32::try_from(secs / 60)
                        {
                            alarm_mins.push(m);
                        }
                    } else if let Ok(0) = parse_ics_duration_seconds(val) {
                        alarm_mins.push(0);
                    }
                }
            }
            _ if stack.iter().map(String::as_str).eq(["VCALENDAR", "VEVENT"]) => {
                vevent_props.push(cl);
            }
            _ => {}
        }
    }

    if !stack.is_empty() {
        return Err(Error::invalid("unclosed component in subscription feed"));
    }

    let effective_tz = cal_timezone.as_deref().unwrap_or(fallback_timezone);
    let _ = registry.ensure_zone(effective_tz);

    let mut events = Vec::with_capacity(raw_blocks.len());
    let mut seen_uids = BTreeSet::new();

    for (props, alarms) in raw_blocks {
        let Some(parsed) = convert_feed_vevent(
            &props,
            &alarms,
            flavor,
            default_category,
            effective_tz,
            &registry,
        )?
        else {
            continue;
        };
        if seen_uids.insert(parsed.remote_uid.clone()) {
            events.push(parsed);
        }
    }

    Ok(ParsedFeedMetadata {
        cal_name,
        cal_timezone,
        suggested_ttl_secs,
        events,
    })
}

fn convert_feed_vevent(
    props: &[ContentLine],
    alarms: &[u32],
    flavor: ProviderFlavor,
    default_category: &str,
    default_tz: &str,
    registry: &TimezoneRegistry,
) -> Result<Option<ParsedFeedEvent>> {
    let find = |k: &str| props.iter().find(|p| p.name == k);
    let Some(base_uid) = find("UID")
        .map(|p| unescape_ics_text(&p.value))
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(None);
    };
    let Some(ds) = find("DTSTART") else {
        return Ok(None);
    };

    let all_day = ds
        .param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || (ds.value.trim().len() == 8 && ds.value.trim().bytes().all(|b| b.is_ascii_digit()));
    let raw_tz = ds
        .param("TZID")
        .map(str::to_owned)
        .or_else(|| {
            ds.value
                .trim()
                .ends_with(['Z', 'z'])
                .then(|| "UTC".to_owned())
        })
        .unwrap_or_else(|| default_tz.to_owned());
    let store_tz = time::zone(&raw_tz)
        .ok()
        .and_then(|z| z.iana_name().map(str::to_owned))
        .unwrap_or_else(|| default_tz.to_owned());

    // Distinguish detached RECURRENCE-ID instances cleanly under deterministic composite key.
    let remote_uid = if let Some(rec) = find("RECURRENCE-ID") {
        format!("{base_uid}#rec:{}", rec.value.trim())
    } else {
        base_uid
    };

    let mut location = find("LOCATION")
        .map(|p| unescape_ics_text(&p.value))
        .filter(|s| !s.trim().is_empty());
    if location.is_none()
        && flavor == ProviderFlavor::AppleWebcal
        && let Some(apple_loc) = find("X-APPLE-STRUCTURED-LOCATION")
        && let Some(title) = apple_loc.param("X-TITLE")
        && !title.trim().is_empty()
    {
        location = Some(title.trim().to_owned());
    }

    let category = map_feed_category(
        find("CATEGORIES").map(|p| p.value.as_str()),
        default_category,
    );

    let mut fields = EventFields {
        title: find("SUMMARY")
            .map(|p| unescape_ics_text(&p.value))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "(untitled)".into()),
        description: find("DESCRIPTION")
            .map(|p| unescape_ics_text(&p.value))
            .unwrap_or_default(),
        location,
        category,
        event_kind: "span".into(),
        all_day,
        start_at_ms: None,
        end_at_ms: None,
        start_date: None,
        end_date: None,
        timezone: Some(store_tz.clone()),
        rrule: None,
        priority: 2,
        confidence: None,
        reminders: alarms
            .iter()
            .copied()
            .filter(|&m| m <= 40_320)
            .take(32)
            .collect(),
    };

    if all_day {
        let sd = parse_ics_date(&ds.value)?;
        let ed = if let Some(de) = find("DTEND") {
            parse_ics_date(&de.value)?
        } else if let Some(dur) = find("DURATION") {
            let days = (parse_ics_duration_seconds(&dur.value)? / 86_400).max(1);
            sd.checked_add(jiff::Span::new().days(days))
                .map_err(Error::invalid)?
        } else {
            sd.tomorrow().map_err(Error::invalid)?
        };
        fields.start_date = Some(sd.to_string());
        fields.end_date = Some(ed.to_string());
    } else {
        let s_ms = parse_ics_datetime_in_registry(&ds.value, ds.param("TZID"), &raw_tz, registry)?;
        let e_ms = if let Some(de) = find("DTEND") {
            parse_ics_datetime_in_registry(&de.value, de.param("TZID"), &raw_tz, registry)?
        } else if let Some(dur) = find("DURATION") {
            s_ms + parse_ics_duration_seconds(&dur.value)?.max(0) * 1_000
        } else {
            s_ms
        };
        fields.start_at_ms = Some(s_ms);
        fields.end_at_ms = Some(e_ms.max(s_ms));
        if fields.end_at_ms == Some(s_ms) {
            fields.event_kind = "reminder".into();
        }
    }

    if find("RECURRENCE-ID").is_none() {
        let mut rlines = Vec::new();
        for p in props {
            if p.name == "RRULE"
                && let Ok(spec) = parse_rrule_spec(&p.value)
            {
                rlines.push(format!("RRULE:{}", format_rrule_spec(&spec)));
            }
        }
        if !rlines.is_empty() {
            fields.rrule = Some(rlines.join("\n"));
        }
    }

    fields.validate(&store_tz)?;
    let status = match find("STATUS")
        .map(|p| p.value.trim().to_ascii_uppercase())
        .as_deref()
    {
        Some("CANCELLED") => "cancelled",
        Some("TENTATIVE") => "tentative",
        _ => "confirmed",
    }
    .to_owned();

    let hash_payload = serde_json::to_string(&(&status, &fields)).unwrap_or_default();
    let content_hash = auth::hash(&hash_payload);

    Ok(Some(ParsedFeedEvent {
        remote_uid,
        status,
        fields,
        content_hash,
    }))
}

fn map_feed_category(raw_categories: Option<&str>, fallback: &str) -> String {
    let Some(cats) = raw_categories else {
        return fallback.to_owned();
    };
    for token in cats.split(',').map(|s| s.trim().to_ascii_lowercase()) {
        match token.as_str() {
            "class" | "lecture" | "course" | "education" => return "class".into(),
            "deadline" | "due" | "exam" => return "deadline".into(),
            "meeting" | "call" | "1:1" | "sync" => return "meeting".into(),
            "contest" | "competition" | "hackathon" => return "contest".into(),
            "personal" | "family" | "holiday" => return "personal".into(),
            "infra" | "ops" | "maintenance" | "renewal" => return "infra".into(),
            _ => {}
        }
    }
    fallback.to_owned()
}

/// Apply an already-fetched `.ics` payload (or `304 Not Modified` hit) to `cal.db`,
/// updating ETag / `Last-Modified` / SHA-256 cursors and cancelling vanished events.
pub fn apply_polled_feed(
    db: &Db,
    subscription_id: &str,
    not_modified_304: bool,
    new_etag: Option<&str>,
    new_last_modified: Option<&str>,
    body_text: Option<&str>,
    fallback_timezone: &str,
) -> Result<PollOutcome> {
    let sub = get_subscription(db, subscription_id)?;
    let now = db::now_ms();

    if not_modified_304 {
        let next_poll = now + sub.refresh_interval_secs * 1_000;
        db.write(|tx| {
            tx.execute(
                "UPDATE ical_subscriptions SET etag=coalesce(?2, etag),
                 last_modified_hdr=coalesce(?3, last_modified_hdr),
                 consecutive_failures=0, last_error=NULL,
                 last_polled_at_ms=?4, next_poll_at_ms=?5, updated_at_ms=?4
                 WHERE id=?1",
                params![subscription_id, new_etag, new_last_modified, now, next_poll],
            )?;
            Ok(())
        })?;
        return Ok(PollOutcome {
            subscription_id: subscription_id.to_owned(),
            not_modified: true,
            remote_cal_name: sub.remote_cal_name,
            remote_timezone: sub.remote_timezone,
            next_poll_at_ms: next_poll,
            ..Default::default()
        });
    }

    let body = body_text.ok_or_else(|| Error::invalid("missing feed body on 200 poll reply"))?;
    let body_sha = auth::hash(body);
    if sub.last_body_sha256.as_deref() == Some(body_sha.as_str()) {
        let next_poll = now + sub.refresh_interval_secs * 1_000;
        db.write(|tx| {
            tx.execute(
                "UPDATE ical_subscriptions SET etag=coalesce(?2, etag),
                 last_modified_hdr=coalesce(?3, last_modified_hdr),
                 consecutive_failures=0, last_error=NULL,
                 last_polled_at_ms=?4, next_poll_at_ms=?5, updated_at_ms=?4
                 WHERE id=?1",
                params![subscription_id, new_etag, new_last_modified, now, next_poll],
            )?;
            Ok(())
        })?;
        return Ok(PollOutcome {
            subscription_id: subscription_id.to_owned(),
            not_modified: true,
            remote_cal_name: sub.remote_cal_name,
            remote_timezone: sub.remote_timezone,
            next_poll_at_ms: next_poll,
            ..Default::default()
        });
    }

    let parsed = parse_provider_feed(
        body,
        sub.provider_flavor,
        &sub.default_category,
        fallback_timezone,
    )?;
    let refresh_secs = parsed
        .suggested_ttl_secs
        .unwrap_or(sub.refresh_interval_secs)
        .clamp(MIN_POLL_INTERVAL_SECS, MAX_POLL_INTERVAL_SECS);
    let next_poll = now + refresh_secs * 1_000;

    db.write(|tx| {
        ensure_subscription_tables(tx)?;
        let existing_rows: Vec<(String, String, String)> = tx
            .prepare_cached(
                "SELECT remote_uid, local_event_id, content_hash
                 FROM ical_subscription_items WHERE subscription_id=?1",
            )?
            .query_map([subscription_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut prev_map = std::collections::BTreeMap::<String, (String, String)>::new();
        for (ruid, lid, chash) in existing_rows {
            prev_map.insert(ruid, (lid, chash));
        }

        let mut outcome = PollOutcome {
            subscription_id: subscription_id.to_owned(),
            not_modified: false,
            remote_cal_name: parsed.cal_name.clone().or(sub.remote_cal_name.clone()),
            remote_timezone: parsed.cal_timezone.clone().or(sub.remote_timezone.clone()),
            next_poll_at_ms: next_poll,
            ..Default::default()
        };

        let source_tag = format!("sub:{}", sub.provider_flavor.as_str());
        for item in parsed.events {
            if let Some((local_id, old_hash)) = prev_map.remove(&item.remote_uid) {
                if old_hash == item.content_hash {
                    outcome.unchanged += 1;
                    continue;
                }
                if let Some(mut ev) = Event::load(tx, &local_id)? {
                    let before = ev.clone();
                    ev.fields = item.fields;
                    ev.status = item.status;
                    ev.advance(tx)?;
                    ev.save(tx, Some(&before), "sync:ical_sub", "edited", None)?;
                    tx.execute(
                        "UPDATE ical_subscription_items SET content_hash=?3, updated_at_ms=?4
                         WHERE subscription_id=?1 AND remote_uid=?2",
                        params![subscription_id, item.remote_uid, item.content_hash, now],
                    )?;
                    outcome.updated += 1;
                }
            } else {
                let synth_ics_uid = format!("sub-{}-{}", subscription_id, auth::hash(&item.remote_uid));
                let created = Event::new(
                    tx,
                    NewEvent {
                        external_id: Some(format!("{subscription_id}:{}", item.remote_uid)),
                        source_ref: Some(format!("ical-sub:{subscription_id}")),
                        fields: item.fields,
                    },
                    &source_tag,
                    &item.status,
                    "sync:ical_sub",
                    Some(synth_ics_uid),
                )?;
                tx.execute(
                    "INSERT INTO ical_subscription_items(subscription_id,remote_uid,local_event_id,content_hash,updated_at_ms)
                     VALUES (?1,?2,?3,?4,?5)",
                    params![subscription_id, item.remote_uid, created.id, item.content_hash, now],
                )?;
                outcome.created += 1;
            }
        }

        // Any UID remaining in `prev_map` vanished from the upstream feed -> cancel locally!
        for (vanished_uid, (local_id, _)) in prev_map {
            if let Some(mut ev) = Event::load(tx, &local_id)?
                && ev.status != "cancelled"
            {
                let before = ev.clone();
                ev.status = "cancelled".into();
                ev.advance(tx)?;
                ev.save(tx, Some(&before), "sync:ical_sub", "cancelled", Some("vanished from feed"))?;
                outcome.vanished_cancelled += 1;
            }
            tx.execute(
                "DELETE FROM ical_subscription_items WHERE subscription_id=?1 AND remote_uid=?2",
                params![subscription_id, vanished_uid],
            )?;
        }

        tx.execute(
            "UPDATE ical_subscriptions SET
               etag=coalesce(?2, etag),
               last_modified_hdr=coalesce(?3, last_modified_hdr),
               last_body_sha256=?4,
               remote_cal_name=coalesce(?5, remote_cal_name),
               remote_timezone=coalesce(?6, remote_timezone),
               refresh_interval_secs=?7,
               consecutive_failures=0,
               last_error=NULL,
               last_polled_at_ms=?8,
               next_poll_at_ms=?9,
               updated_at_ms=?8
             WHERE id=?1",
            params![
                subscription_id,
                new_etag,
                new_last_modified,
                body_sha,
                parsed.cal_name,
                parsed.cal_timezone,
                refresh_secs,
                now,
                next_poll
            ],
        )?;

        Ok(outcome)
    })
}

pub fn record_poll_failure(db: &Db, subscription_id: &str, err_msg: &str) -> Result<i64> {
    let sub = get_subscription(db, subscription_id)?;
    let now = db::now_ms();
    let failures = sub.consecutive_failures.saturating_add(1);
    let backoff_secs = (60_i64.saturating_mul(1_i64 << failures.min(8))).min(MAX_POLL_INTERVAL_SECS);
    let next_poll = now + backoff_secs * 1_000;
    db.write(|tx| {
        tx.execute(
            "UPDATE ical_subscriptions SET consecutive_failures=?2, last_error=?3,
             last_polled_at_ms=?4, next_poll_at_ms=?5, updated_at_ms=?4 WHERE id=?1",
            params![subscription_id, i64::from(failures), err_msg, now, next_poll],
        )?;
        Ok(())
    })?;
    Ok(next_poll)
}

/// Perform a live HTTP poll against an external Google / Apple `webcal://` / Nextcloud `.ics` subscription.
pub async fn poll_subscription_http(
    db: &Db,
    subscription_id: &str,
    fallback_timezone: &str,
) -> Result<PollOutcome> {
    let sub = get_subscription(db, subscription_id)?;
    let url = normalize_and_validate_feed_url(&sub.feed_url)?;
    let client = config::http_client()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| Error::Internal(e.into()))?;

    let mut req = client
        .get(url)
        .header("Accept", "text/calendar, text/plain;q=0.8");
    if let Some(etag) = &sub.etag {
        req = req.header(IF_NONE_MATCH, format!("\"{}\"", etag.trim_matches('"')));
    }
    if let Some(lm) = &sub.last_modified_hdr {
        req = req.header(IF_MODIFIED_SINCE, lm);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            let clean = err.without_url().to_string();
            let _ = record_poll_failure(db, subscription_id, &clean);
            return Err(Error::Unavailable(format!("subscription fetch failed: {clean}")));
        }
    };

    let status = resp.status();
    let new_etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_matches('"').to_owned());
    let new_lm = resp
        .headers()
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if status == StatusCode::NOT_MODIFIED {
        return apply_polled_feed(
            db,
            subscription_id,
            true,
            new_etag.as_deref(),
            new_lm.as_deref(),
            None,
            fallback_timezone,
        );
    }

    if !status.is_success() {
        let msg = format!("upstream returned HTTP {status}");
        let _ = record_poll_failure(db, subscription_id, &msg);
        return Err(Error::Unavailable(msg));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| Error::Unavailable(e.without_url().to_string()))?;
    if bytes.len() > MAX_FEED_BYTES {
        let msg = "subscription feed exceeds 8 MiB limit";
        let _ = record_poll_failure(db, subscription_id, msg);
        return Err(Error::invalid(msg));
    }
    let text = String::from_utf8(bytes.to_vec()).map_err(Error::invalid)?;
    let tz = fallback_timezone.to_owned();
    let sid = subscription_id.to_owned();
    db.run(move |db| {
        apply_polled_feed(
            db,
            &sid,
            false,
            new_etag.as_deref(),
            new_lm.as_deref(),
            Some(&text),
            &tz,
        )
    })
    .await
}
