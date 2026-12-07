use crate::{
    db::{self, Db},
    error::{Error, Result},
    events::{self, Event, EventFields, NewEvent},
    time,
};
use jiff::{
    Timestamp,
    civil::DateTime,
    tz::{Offset, TimeZone},
};
use rusqlite::OptionalExtension;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize)]
pub struct Import {
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
}

struct Parsed {
    uid: String,
    status: String,
    fields: EventFields,
}

struct Property<'a> {
    name: &'a str,
    parameters: &'a str,
    value: &'a str,
}

impl<'a> Property<'a> {
    fn parse(line: &'a str) -> Result<Self> {
        let mut quoted = false;
        let split = line
            .find(|char| {
                if char == '"' {
                    quoted = !quoted;
                }
                char == ':' && !quoted
            })
            .ok_or_else(|| Error::invalid("invalid iCalendar content line"))?;
        let (left, value) = (&line[..split], &line[split + 1..]);
        let (name, parameters) = left.split_once(';').unwrap_or((left, ""));
        Ok(Self {
            name,
            parameters,
            value,
        })
    }

    fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters
            .split(';')
            .filter_map(|item| item.split_once('='))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim_matches('"'))
    }
}

fn parse(input: &str, timezone: &str, source: &str) -> Result<Vec<Parsed>> {
    let mut lines = Vec::<String>::new();
    for line in input
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.is_empty())
    {
        if let Some(part) = line.strip_prefix([' ', '\t']) {
            lines
                .last_mut()
                .ok_or_else(|| Error::invalid("invalid folded iCalendar line"))?
                .push_str(part);
        } else {
            lines.push(line.into());
        }
    }
    let mut stack = Vec::new();
    let mut events = Vec::new();
    let mut properties = Vec::new();
    let mut alarms = Vec::new();
    let mut uids = BTreeSet::new();
    for line in &lines {
        let prop = Property::parse(line)?;
        match prop.name.to_ascii_uppercase().as_str() {
            "BEGIN" => {
                if stack.is_empty() && prop.value != "VCALENDAR" {
                    return Err(Error::invalid("expected BEGIN:VCALENDAR"));
                }
                stack.push(prop.value);
            }
            "END" => {
                if stack.pop() != Some(prop.value) {
                    return Err(Error::invalid("mismatched iCalendar component"));
                }
                if prop.value == "VEVENT" && stack == ["VCALENDAR"] {
                    let event = parse_event(&properties, &alarms, timezone, source)?;
                    if !uids.insert(event.uid.clone()) {
                        return Err(Error::invalid("duplicate VEVENT UID in import"));
                    }
                    events.push(event);
                    properties.clear();
                    alarms.clear();
                }
            }
            _ if stack == ["VCALENDAR", "VEVENT"] => properties.push(prop),
            "TRIGGER" if stack == ["VCALENDAR", "VEVENT", "VALARM"] => {
                if prop.parameter("RELATED") != Some("END")
                    && let Some(input) = prop.value.strip_prefix('-')
                {
                    let seconds = duration(input)?;
                    if seconds % 60 == 0 {
                        alarms.push(u32::try_from(seconds / 60).map_err(Error::invalid)?);
                    }
                }
            }
            _ => {}
        }
    }
    if !stack.is_empty() || events.is_empty() {
        return Err(Error::invalid(
            "expected a complete calendar containing VEVENTs",
        ));
    }
    Ok(events)
}

fn parse_event(
    properties: &[Property<'_>],
    alarms: &[u32],
    timezone: &str,
    source: &str,
) -> Result<Parsed> {
    let get = |name: &str| {
        properties
            .iter()
            .find(|prop| prop.name.eq_ignore_ascii_case(name))
    };
    let text = |name: &str| get(name).map(|p| unescape(p.value));
    let uid = text("UID").ok_or_else(|| Error::invalid("VEVENT requires UID"))?;
    events::idempotency_id(Some(uid.clone()))?;
    if get("RECURRENCE-ID").is_some() {
        return Err(Error::invalid(
            "detached VEVENTs in imported feeds require EXDATE and their own UID",
        ));
    }
    let start = get("DTSTART").ok_or_else(|| Error::invalid("VEVENT requires DTSTART"))?;
    let end = get("DTEND");
    let all_day = start.parameter("VALUE") == Some("DATE") || start.value.len() == 8;
    let timezone = start
        .parameter("TZID")
        .or_else(|| start.value.ends_with('Z').then_some("UTC"))
        .unwrap_or(timezone);
    let mut fields = EventFields {
        title: text("SUMMARY").unwrap_or_else(|| "(untitled)".into()),
        description: text("DESCRIPTION").unwrap_or_default(),
        location: text("LOCATION"),
        category: if source == "infra_renewal" {
            "infra"
        } else {
            "class"
        }
        .into(),
        event_kind: "span".into(),
        all_day,
        start_at_ms: None,
        end_at_ms: None,
        start_date: None,
        end_date: None,
        timezone: Some(timezone.into()),
        rrule: None,
        priority: 2,
        confidence: None,
        reminders: alarms.to_vec(),
    };
    let duration = get("DURATION")
        .map(|prop| duration(prop.value))
        .transpose()?;
    if end.is_some() && duration.is_some() {
        return Err(Error::invalid(
            "VEVENT cannot specify both DTEND and DURATION",
        ));
    }
    if all_day {
        let start = date(start.value)?;
        fields.start_date = Some(start.to_string());
        fields.end_date = match (end, duration) {
            (Some(end), _) => Some(date(end.value)?.to_string()),
            (None, Some(seconds)) if seconds % 86_400 == 0 => Some(
                start
                    .checked_add(jiff::Span::new().days(seconds / 86_400))
                    .map_err(Error::invalid)?
                    .to_string(),
            ),
            (None, Some(_)) => {
                return Err(Error::invalid("all-day duration must be given in days"));
            }
            _ => None,
        };
    } else {
        let start_ms = date_time(start, timezone)?;
        fields.start_at_ms = Some(start_ms);
        fields.end_at_ms = match (end, duration) {
            (Some(end), _) => Some(date_time(end, timezone)?),
            (None, Some(seconds)) => seconds
                .checked_mul(1_000)
                .and_then(|duration| start_ms.checked_add(duration)),
            _ => Some(start_ms),
        };
        if fields.end_at_ms == Some(start_ms) {
            fields.event_kind = text("X-AUMN-EVENT-KIND").unwrap_or_else(|| "reminder".into());
        }
    }
    let recurrence = properties
        .iter()
        .filter_map(|p| {
            let name = p.name.to_ascii_uppercase();
            if ["RRULE", "EXRULE", "RDATE", "EXDATE"].contains(&name.as_str()) {
                Some(if p.parameters.is_empty() {
                    format!("{name}:{}", p.value)
                } else {
                    format!("{name};{}:{}", p.parameters, p.value)
                })
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    if !recurrence.is_empty() {
        fields.rrule = Some(recurrence.join("\n"));
    }
    fields.validate(timezone)?;
    let status = match get("STATUS").map(|prop| prop.value) {
        Some("CANCELLED") => "cancelled",
        Some("TENTATIVE") => "tentative",
        _ => "confirmed",
    }
    .into();
    Ok(Parsed {
        uid,
        fields,
        status,
    })
}

fn date(input: &str) -> Result<jiff::civil::Date> {
    jiff::civil::Date::strptime("%Y%m%d", input).map_err(Error::invalid)
}

fn date_time(prop: &Property<'_>, default_zone: &str) -> Result<i64> {
    if let Some(utc) = prop.value.strip_suffix('Z') {
        let utc = DateTime::strptime("%Y%m%dT%H%M%S", utc).map_err(Error::invalid)?;
        return Ok(TimeZone::UTC
            .to_zoned(utc)
            .map_err(Error::invalid)?
            .timestamp()
            .as_millisecond());
    }
    let local = DateTime::strptime("%Y%m%dT%H%M%S", prop.value).map_err(Error::invalid)?;
    let tz = time::zone(prop.parameter("TZID").unwrap_or(default_zone))?;
    Ok(tz
        .to_zoned(local)
        .map_err(Error::invalid)?
        .timestamp()
        .as_millisecond())
}

fn duration(input: &str) -> Result<i64> {
    // RFC 5545 allows weeks/days and a time part, with no years or months.
    let input = input
        .trim_start_matches('+')
        .strip_prefix('P')
        .ok_or_else(|| Error::invalid("invalid iCalendar duration"))?;
    let mut seconds = 0_i64;
    let mut clock = false;
    let mut start = 0;
    let mut units = 0;
    for (index, char) in input.char_indices() {
        if char.is_ascii_digit() {
            continue;
        }
        if index == start && char == 'T' && !clock {
            clock = true;
            start = index + 1;
            continue;
        }
        let count = input[start..index].parse::<i64>().map_err(Error::invalid)?;
        let unit = match (clock, char) {
            (false, 'W') => 604_800,
            (false, 'D') => 86_400,
            (true, 'H') => 3_600,
            (true, 'M') => 60,
            (true, 'S') => 1,
            _ => return Err(Error::invalid("invalid iCalendar duration unit")),
        };
        seconds = count
            .checked_mul(unit)
            .and_then(|s| seconds.checked_add(s))
            .ok_or_else(|| Error::invalid("iCalendar duration overflow"))?;
        units += 1;
        start = index + 1;
    }
    if start != input.len() || units == 0 {
        return Err(Error::invalid("invalid iCalendar duration"));
    }
    Ok(seconds)
}

fn unescape(input: &str) -> String {
    let mut result = String::new();
    let mut chars = input.chars();
    while let Some(char) = chars.next() {
        if char == '\\' {
            match chars.next() {
                Some('n' | 'N') => result.push('\n'),
                Some(next) => result.push(next),
                None => result.push(char),
            }
        } else {
            result.push(char);
        }
    }
    result
}

pub fn import(db: &Db, input: &str, source: &str, timezone: &str) -> Result<Import> {
    if !matches!(source, "school_ics" | "infra_renewal") {
        return Err(Error::invalid("invalid iCalendar import source"));
    }
    let events = parse(input, timezone, source)?;
    db.write(|tx| {
        let mut summary = Import {
            created: 0,
            updated: 0,
            unchanged: 0,
        };
        for parsed in events {
            let old = tx
                .query_row(
                    "SELECT * FROM calendar_events WHERE ics_uid=?1",
                    [&parsed.uid],
                    Event::row,
                )
                .optional()?;
            let event = if let Some(old) = old {
                if old.source != source {
                    return Err(Error::conflict(
                        "iCalendar UID already belongs to a different source",
                    ));
                }
                if old.fields == parsed.fields && old.status == parsed.status {
                    summary.unchanged += 1;
                    continue;
                }
                let mut new = old.clone();
                new.fields = parsed.fields;
                new.status = parsed.status;
                new.advance(tx)?;
                new.save(
                    tx,
                    Some(&old),
                    "sync:ics",
                    if new.status == "cancelled" {
                        "cancelled"
                    } else {
                        "edited"
                    },
                    None,
                )?;
                summary.updated += 1;
                db::mirror_change(tx, "event", &new.id, new.active(), old.active())?;
                continue;
            } else {
                Event::new(
                    tx,
                    NewEvent {
                        external_id: Some(parsed.uid.clone()),
                        source_ref: None,
                        fields: parsed.fields,
                    },
                    source,
                    &parsed.status,
                    "sync:ics",
                    Some(parsed.uid),
                )?
            };
            summary.created += 1;
            db::mirror_change(tx, "event", &event.id, event.active(), false)?;
        }
        Ok(summary)
    })
}

fn escape(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace("\r\n", "\n")
        .replace(['\r', '\n'], "\\n")
        .replace(';', "\\;")
        .replace(',', "\\,")
}

fn line(output: &mut String, input: &str) {
    let mut width = 0;
    for char in input.chars() {
        if width + char.len_utf8() > 75 {
            output.push_str("\r\n ");
            width = 1;
        }
        output.push(char);
        width += char.len_utf8();
    }
    output.push_str("\r\n");
}

fn utc(ms: i64) -> Result<String> {
    Ok(time::timestamp(ms)?.strftime("%Y%m%dT%H%M%SZ").to_string())
}

fn offset_text(offset: Offset) -> String {
    let seconds = offset.seconds().unsigned_abs();
    let sign = if offset.seconds() < 0 { '-' } else { '+' };
    let mut output = format!("{sign}{:02}{:02}", seconds / 3600, (seconds / 60) % 60);
    if !seconds.is_multiple_of(60) {
        output.push_str(&format!("{:02}", seconds % 60));
    }
    output
}

fn vtimezone(output: &mut String, name: &str, first: i64, last: i64) -> Result<()> {
    let zone = time::zone(name)?;
    let begin = time::timestamp(first.saturating_sub(366 * time::DAY_MS)).unwrap_or(Timestamp::MIN);
    let end =
        time::timestamp(last.saturating_add(20 * 366 * time::DAY_MS)).unwrap_or(Timestamp::MAX);
    let initial = zone.to_offset_info(begin);
    let mut previous = initial.offset();
    let mut transitions = BTreeMap::<(bool, Offset, Offset, String), Vec<String>>::new();
    let stamp = |at, offset: Offset| offset.to_datetime(at).strftime("%Y%m%dT%H%M%S").to_string();
    transitions
        .entry((
            initial.dst().is_dst(),
            previous,
            previous,
            initial.abbreviation().into(),
        ))
        .or_default()
        .push(stamp(begin, previous));
    for transition in zone
        .following(begin)
        .take_while(|transition| transition.timestamp() <= end)
    {
        let key = (
            transition.dst().is_dst(),
            previous,
            transition.offset(),
            transition.abbreviation().into(),
        );
        transitions
            .entry(key)
            .or_default()
            .push(stamp(transition.timestamp(), previous));
        previous = transition.offset();
    }
    line(output, "BEGIN:VTIMEZONE");
    line(output, &format!("TZID:{name}"));
    for ((dst, from, to, abbreviation), starts) in transitions {
        let class = if dst { "DAYLIGHT" } else { "STANDARD" };
        line(output, &format!("BEGIN:{class}"));
        line(output, &format!("DTSTART:{}", starts[0]));
        line(output, &format!("TZOFFSETFROM:{}", offset_text(from)));
        line(output, &format!("TZOFFSETTO:{}", offset_text(to)));
        if !abbreviation.is_empty() {
            line(output, &format!("TZNAME:{}", escape(&abbreviation)));
        }
        if starts.len() > 1 {
            line(output, &format!("RDATE:{}", starts[1..].join(",")));
        }
        line(output, &format!("END:{class}"));
    }
    line(output, "END:VTIMEZONE");
    Ok(())
}

pub fn export(db: &Db) -> Result<String> {
    let (events, exclusions) = db.read(|conn| {
        Ok((
            events::list(conn, &events::EventQuery::default())?,
            events::overrides(conn, None, None)?,
        ))
    })?;
    let mut output = String::from(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//aumnertic//aumn-cal//EN\r\nCALSCALE:GREGORIAN\r\n",
    );
    let mut zones = BTreeMap::<&str, (i64, i64)>::new();
    for event in &events {
        let f = &event.fields;
        if let Some(zone) = f.timezone.as_deref().filter(|zone| *zone != "UTC")
            && !f.all_day
            && f.rrule.is_some()
        {
            let bounds = zones.entry(zone).or_insert((f.start(), f.end()));
            bounds.0 = bounds.0.min(f.start());
            bounds.1 = bounds.1.max(f.end());
        }
    }
    for (name, (first, last)) in zones {
        vtimezone(&mut output, name, first, last)?;
    }
    for event in events {
        let f = &event.fields;
        line(&mut output, "BEGIN:VEVENT");
        line(&mut output, &format!("UID:{}", escape(&event.ics_uid)));
        line(
            &mut output,
            &format!("DTSTAMP:{}", utc(event.updated_at_ms)?),
        );
        line(&mut output, &format!("SEQUENCE:{}", event.version - 1));
        line(&mut output, &format!("SUMMARY:{}", escape(&f.title)));
        if !f.description.is_empty() {
            line(
                &mut output,
                &format!("DESCRIPTION:{}", escape(&f.description)),
            );
        }
        if let Some(location) = &f.location {
            line(&mut output, &format!("LOCATION:{}", escape(location)));
        }
        let zone = time::zone(f.timezone.as_deref().unwrap_or("UTC"))?;
        if f.all_day {
            for (key, date) in [("DTSTART", &f.start_date), ("DTEND", &f.end_date)] {
                line(
                    &mut output,
                    &format!(
                        "{key};VALUE=DATE:{}",
                        date.as_deref().unwrap().replace('-', "")
                    ),
                );
            }
        } else {
            let recurring_non_utc = f.rrule.is_some() && f.timezone.as_deref() != Some("UTC");
            for (key, at) in [("DTSTART", f.start()), ("DTEND", f.end())] {
                if key == "DTEND" && f.start() == f.end() {
                    continue;
                }
                if recurring_non_utc {
                    let local = time::timestamp(at)?
                        .to_zoned(zone.clone())
                        .strftime("%Y%m%dT%H%M%S")
                        .to_string();
                    line(
                        &mut output,
                        &format!("{key};TZID={}:{local}", f.timezone.as_deref().unwrap()),
                    );
                } else {
                    line(&mut output, &format!("{key}:{}", utc(at)?));
                }
            }
        }
        line(&mut output, &format!("X-AUMN-EVENT-KIND:{}", f.event_kind));
        if let Some(rule) = &f.rrule {
            for rule in events::recurrence_lines(rule) {
                line(&mut output, &rule);
            }
        }
        if let Some(excluded) = exclusions.get(&event.id) {
            for &at in excluded {
                let value = if f.all_day {
                    format!(
                        "EXDATE;VALUE=DATE:{}",
                        time::day_of(at, &zone)?.to_string().replace('-', "")
                    )
                } else {
                    format!("EXDATE:{}", utc(at)?)
                };
                line(&mut output, &value);
            }
        }
        for mins in &f.reminders {
            line(&mut output, "BEGIN:VALARM");
            line(&mut output, "ACTION:DISPLAY");
            line(&mut output, &format!("DESCRIPTION:{}", escape(&f.title)));
            line(&mut output, &format!("TRIGGER:-PT{mins}M"));
            line(&mut output, "END:VALARM");
        }
        line(&mut output, "END:VEVENT");
    }
    line(&mut output, "END:VCALENDAR");
    Ok(output)
}
