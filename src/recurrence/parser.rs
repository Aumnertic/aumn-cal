use super::types::{
    DetachedInstance, ExDateEntry, Frequency, InstanceStatus, RDateEntry, RRuleSpec, RecurrenceId,
    RecurrenceRange, RecurrenceSchedule, SkipStrategy, UntilBound, Weekday, WeekdayNum,
};
use super::vtimezone::TimezoneRegistry;
use crate::{
    error::{Error, Result},
    time,
};
use jiff::{
    Timestamp,
    civil::{Date, DateTime},
};
use std::collections::BTreeMap;

/// Fold a single iCalendar content line at 75 octets without splitting multi-byte UTF-8 scalars.
pub fn fold_ics_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + (input.len() / 70 + 1) * 3);
    let mut width = 0usize;
    for ch in input.chars() {
        let len = ch.len_utf8();
        if width + len > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(ch);
        width += len;
    }
    out.push_str("\r\n");
    out
}

/// Unfold RFC 5545 CRLF/LF + WSP folded lines while stripping UTF-8 BOM and blank lines.
pub fn unfold_ics_lines(input: &str) -> Result<Vec<String>> {
    let mut lines = Vec::<String>::new();
    for raw in input.trim_start_matches('\u{feff}').lines() {
        let cleaned = raw.strip_suffix('\r').unwrap_or(raw);
        if cleaned.is_empty() {
            continue;
        }
        if let Some(rest) = cleaned.strip_prefix([' ', '\t']) {
            let last = lines
                .last_mut()
                .ok_or_else(|| Error::invalid("leading folded continuation line in iCalendar"))?;
            last.push_str(rest);
        } else {
            lines.push(cleaned.to_owned());
        }
    }
    Ok(lines)
}

pub fn encode_param_rfc6868(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\n' => out.push_str("^n"),
            '\r' => {}
            '^' => out.push_str("^^"),
            '"' => out.push_str("^'"),
            other => out.push(other),
        }
    }
    out
}

pub fn decode_param_rfc6868(input: &str) -> String {
    if !input.contains('^') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '^' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('^') => out.push('^'),
                Some('\'') => out.push('"'),
                Some(other) => {
                    out.push('^');
                    out.push(other);
                }
                None => out.push('^'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn escape_ics_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}

pub fn unescape_ics_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(esc) => out.push(esc),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentLine {
    pub name: String,
    pub params: BTreeMap<String, Vec<String>>,
    pub value: String,
}

impl ContentLine {
    pub fn parse(line: &str) -> Result<Self> {
        let mut quoted = false;
        let mut colon_idx = None;
        for (idx, ch) in line.char_indices() {
            if ch == '"' {
                quoted = !quoted;
            } else if ch == ':' && !quoted {
                colon_idx = Some(idx);
                break;
            }
        }
        if quoted {
            return Err(Error::invalid("unterminated double quote in iCalendar parameter"));
        }
        let split = colon_idx.ok_or_else(|| Error::invalid("missing ':' in iCalendar line"))?;
        let left = &line[..split];
        let value = line[split + 1..].to_owned();
        let (raw_name, raw_params) = left.split_once(';').unwrap_or((left, ""));
        let name = raw_name.trim().to_ascii_uppercase();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Error::invalid(format!("invalid iCalendar property name: {name}")));
        }
        let mut params = BTreeMap::<String, Vec<String>>::new();
        if !raw_params.is_empty() {
            for token in split_unquoted(raw_params, ';') {
                let (p_key, p_val) = token
                    .split_once('=')
                    .ok_or_else(|| Error::invalid("malformed iCalendar parameter"))?;
                let key = p_key.trim().to_ascii_uppercase();
                if key.is_empty() {
                    return Err(Error::invalid("empty iCalendar parameter key"));
                }
                let values = split_unquoted(p_val, ',')
                    .into_iter()
                    .map(|item| decode_param_rfc6868(item.trim().trim_matches('"')))
                    .collect::<Vec<_>>();
                params.entry(key).or_default().extend(values);
            }
        }
        Ok(Self {
            name,
            params,
            value,
        })
    }

    pub fn param(&self, key: &str) -> Option<&str> {
        self.params
            .get(&key.to_ascii_uppercase())
            .and_then(|vals| vals.first())
            .map(String::as_str)
    }
}

fn split_unquoted(input: &str, delimiter: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quoted = false;
    let mut start = 0;
    for (idx, ch) in input.char_indices() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == delimiter && !quoted {
            parts.push(&input[start..idx]);
            start = idx + 1;
        }
    }
    parts.push(&input[start..]);
    parts
}

pub fn parse_ics_duration_seconds(raw: &str) -> Result<i64> {
    let trimmed = raw.trim();
    let (negative, rest) = if let Some(r) = trimmed.strip_prefix('-') {
        (true, r)
    } else {
        (false, trimmed.strip_prefix('+').unwrap_or(trimmed))
    };
    let body = rest
        .strip_prefix(['P', 'p'])
        .ok_or_else(|| Error::invalid("iCalendar duration must begin with P"))?;
    let (mut total_secs, mut in_time, mut num_start, mut units) = (0i64, false, 0usize, 0usize);
    for (idx, ch) in body.char_indices() {
        if ch.is_ascii_digit() {
            continue;
        }
        if idx == num_start && matches!(ch, 'T' | 't') && !in_time {
            in_time = true;
            num_start = idx + 1;
            continue;
        }
        let count: i64 = body[num_start..idx]
            .parse()
            .map_err(|_| Error::invalid("invalid duration quantity"))?;
        let factor = match (in_time, ch.to_ascii_uppercase()) {
            (false, 'W') => 604_800,
            (false, 'D') => 86_400,
            (true, 'H') => 3_600,
            (true, 'M') => 60,
            (true, 'S') => 1,
            _ => return Err(Error::invalid("invalid iCalendar duration unit")),
        };
        total_secs = count
            .checked_mul(factor)
            .and_then(|v| total_secs.checked_add(v))
            .ok_or_else(|| Error::invalid("iCalendar duration overflow"))?;
        units += 1;
        num_start = idx + 1;
    }
    if num_start != body.len() || units == 0 {
        return Err(Error::invalid("incomplete iCalendar duration"));
    }
    Ok(if negative { -total_secs } else { total_secs })
}

pub fn parse_ics_date(raw: &str) -> Result<Date> {
    let trimmed = raw.trim();
    if trimmed.len() == 8 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        Date::strptime("%Y%m%d", trimmed).map_err(Error::invalid)
    } else {
        time::date(trimmed)
    }
}

pub fn parse_ics_datetime_in_registry(
    raw: &str,
    tzid: Option<&str>,
    default_tz: &str,
    registry: &TimezoneRegistry,
) -> Result<i64> {
    let trimmed = raw.trim();
    if let Some(utc_part) = trimmed.strip_suffix(['Z', 'z']) {
        let dt = DateTime::strptime("%Y%m%dT%H%M%S", utc_part).map_err(Error::invalid)?;
        return registry.resolve_local_ms("UTC", dt);
    }
    let dt = DateTime::strptime("%Y%m%dT%H%M%S", trimmed).map_err(Error::invalid)?;
    registry.resolve_local_ms(tzid.unwrap_or(default_tz), dt)
}

pub fn parse_rrule_spec(raw: &str) -> Result<RRuleSpec> {
    let body = raw
        .trim()
        .strip_prefix("RRULE:")
        .or_else(|| raw.trim().strip_prefix("EXRULE:"))
        .unwrap_or_else(|| raw.trim());
    if body.is_empty() {
        return Err(Error::invalid("empty RRULE specification"));
    }
    let mut has_freq = false;
    let mut spec = RRuleSpec::new(Frequency::Daily);
    let mut seen_keys = std::collections::BTreeSet::new();

    for part in body.split(';').filter(|p| !p.trim().is_empty()) {
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| Error::invalid(format!("invalid RRULE clause: {part}")))?;
        let key = k.trim().to_ascii_uppercase();
        let val = v.trim();
        if !seen_keys.insert(key.clone()) {
            return Err(Error::invalid(format!("duplicate RRULE clause: {key}")));
        }
        match key.as_str() {
            "FREQ" => {
                spec.freq = Frequency::from_ics(val)?;
                has_freq = true;
            }
            "INTERVAL" => spec.interval = val.parse().map_err(|_| Error::invalid("invalid INTERVAL"))?,
            "COUNT" => spec.count = Some(val.parse().map_err(|_| Error::invalid("invalid COUNT"))?),
            "UNTIL" => spec.until = Some(parse_until_bound(val)?),
            "BYSECOND" => spec.by_second = parse_num_list(val)?,
            "BYMINUTE" => spec.by_minute = parse_num_list(val)?,
            "BYHOUR" => spec.by_hour = parse_num_list(val)?,
            "BYDAY" => spec.by_day = val.split(',').map(parse_byday_token).collect::<Result<_>>()?,
            "BYMONTHDAY" => spec.by_month_day = parse_num_list(val)?,
            "BYYEARDAY" => spec.by_year_day = parse_num_list(val)?,
            "BYWEEKNO" => spec.by_week_no = parse_num_list(val)?,
            "BYMONTH" => spec.by_month = parse_num_list(val)?,
            "BYSETPOS" => spec.by_set_pos = parse_num_list(val)?,
            "WKST" => spec.wkst = Weekday::from_ics(val)?,
            "RSCALE" => spec.rscale = Some(val.to_ascii_uppercase()),
            "SKIP" => spec.skip = SkipStrategy::from_ics(val)?,
            other => return Err(Error::invalid(format!("unknown RRULE property part: {other}"))),
        }
    }
    if !has_freq {
        return Err(Error::invalid("RRULE requires FREQ"));
    }
    sort_dedup(&mut spec.by_second);
    sort_dedup(&mut spec.by_minute);
    sort_dedup(&mut spec.by_hour);
    sort_dedup(&mut spec.by_month);
    sort_dedup(&mut spec.by_month_day);
    sort_dedup(&mut spec.by_year_day);
    sort_dedup(&mut spec.by_week_no);
    sort_dedup(&mut spec.by_set_pos);
    sort_dedup(&mut spec.by_day);
    spec.validate()?;
    Ok(spec)
}

fn sort_dedup<T: Ord>(items: &mut Vec<T>) {
    items.sort_unstable();
    items.dedup();
}

fn parse_until_bound(val: &str) -> Result<UntilBound> {
    if val.len() == 8 && val.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(UntilBound::CivilDate(parse_ics_date(val)?.to_string()));
    }
    if let Some(utc_raw) = val.strip_suffix(['Z', 'z']) {
        let dt = DateTime::strptime("%Y%m%dT%H%M%S", utc_raw).map_err(Error::invalid)?;
        let z = jiff::tz::TimeZone::UTC.to_zoned(dt).map_err(Error::invalid)?;
        return Ok(UntilBound::UtcMs(z.timestamp().as_millisecond()));
    }
    let dt = DateTime::strptime("%Y%m%dT%H%M%S", val).map_err(Error::invalid)?;
    Ok(UntilBound::Floating(dt.to_string()))
}

fn parse_num_list<T: std::str::FromStr>(val: &str) -> Result<Vec<T>> {
    val.split(',')
        .map(|item| {
            item.trim()
                .parse::<T>()
                .map_err(|_| Error::invalid(format!("invalid integer in RRULE: {item}")))
        })
        .collect()
}

pub fn parse_byday_token(token: &str) -> Result<WeekdayNum> {
    let trimmed = token.trim();
    if trimmed.len() < 2 || !trimmed.is_char_boundary(trimmed.len() - 2) {
        return Err(Error::invalid(format!("invalid BYDAY token: {token}")));
    }
    let (ord_str, wd_str) = trimmed.split_at(trimmed.len() - 2);
    let wd = Weekday::from_ics(wd_str)?;
    if ord_str.is_empty() {
        Ok(WeekdayNum::plain(wd))
    } else {
        let ord: i8 = ord_str.parse().map_err(|_| Error::invalid("invalid BYDAY ordinal"))?;
        WeekdayNum::nth(ord, wd)
    }
}

pub fn format_rrule_spec(spec: &RRuleSpec) -> String {
    let mut parts = vec![format!("FREQ={}", spec.freq.as_ics())];
    if let Some(rscale) = &spec.rscale {
        parts.push(format!("RSCALE={}", rscale.to_ascii_uppercase()));
    }
    if spec.interval != 1 {
        parts.push(format!("INTERVAL={}", spec.interval));
    }
    if let Some(count) = spec.count {
        parts.push(format!("COUNT={count}"));
    }
    if let Some(until) = &spec.until {
        match until {
            UntilBound::UtcMs(ms) => {
                if let Ok(ts) = Timestamp::from_millisecond(*ms) {
                    parts.push(format!("UNTIL={}", ts.strftime("%Y%m%dT%H%M%SZ")));
                }
            }
            UntilBound::CivilDate(d) => {
                parts.push(format!("UNTIL={}", d.replace('-', "")));
            }
            UntilBound::Floating(dt) => {
                if let Ok(parsed) = dt.parse::<DateTime>() {
                    parts.push(format!("UNTIL={}", parsed.strftime("%Y%m%dT%H%M%S")));
                }
            }
        }
    }
    if !spec.by_month.is_empty() {
        parts.push(format!("BYMONTH={}", join_nums(&spec.by_month)));
    }
    if !spec.by_week_no.is_empty() {
        parts.push(format!("BYWEEKNO={}", join_nums(&spec.by_week_no)));
    }
    if !spec.by_year_day.is_empty() {
        parts.push(format!("BYYEARDAY={}", join_nums(&spec.by_year_day)));
    }
    if !spec.by_month_day.is_empty() {
        parts.push(format!("BYMONTHDAY={}", join_nums(&spec.by_month_day)));
    }
    if !spec.by_day.is_empty() {
        let joined = spec
            .by_day
            .iter()
            .map(|d| d.to_ics())
            .collect::<Vec<_>>()
            .join(",");
        parts.push(format!("BYDAY={joined}"));
    }
    if !spec.by_hour.is_empty() {
        parts.push(format!("BYHOUR={}", join_nums(&spec.by_hour)));
    }
    if !spec.by_minute.is_empty() {
        parts.push(format!("BYMINUTE={}", join_nums(&spec.by_minute)));
    }
    if !spec.by_second.is_empty() {
        parts.push(format!("BYSECOND={}", join_nums(&spec.by_second)));
    }
    if !spec.by_set_pos.is_empty() {
        parts.push(format!("BYSETPOS={}", join_nums(&spec.by_set_pos)));
    }
    if spec.wkst != Weekday::Mo {
        parts.push(format!("WKST={}", spec.wkst.as_ics()));
    }
    if spec.skip != SkipStrategy::Omit {
        parts.push(format!("SKIP={}", spec.skip.as_ics()));
    }
    parts.join(";")
}

fn join_nums<T: std::fmt::Display>(items: &[T]) -> String {
    items
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

pub fn parse_rdate_line(
    line: &ContentLine,
    default_tz: &str,
    registry: &TimezoneRegistry,
) -> Result<Vec<RDateEntry>> {
    let val_type = line
        .param("VALUE")
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "DATE-TIME".to_owned());
    let tzid = line.param("TZID").map(str::to_owned);
    let mut entries = Vec::new();
    for item in line.value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match val_type.as_str() {
            "DATE" => {
                let d = parse_ics_date(item)?;
                entries.push(RDateEntry::CivilDate {
                    date: d.to_string(),
                });
            }
            "PERIOD" => {
                let (start_str, right_str) = item
                    .split_once('/')
                    .ok_or_else(|| Error::invalid("RDATE VALUE=PERIOD requires '/'"))?;
                let start_ms =
                    parse_ics_datetime_in_registry(start_str, tzid.as_deref(), default_tz, registry)?;
                let end_ms = if right_str.starts_with(['P', 'p', '+']) {
                    let dur_secs = parse_ics_duration_seconds(right_str)?;
                    if dur_secs <= 0 {
                        return Err(Error::invalid("RDATE PERIOD duration must be positive"));
                    }
                    start_ms
                        .checked_add(dur_secs * 1_000)
                        .ok_or_else(|| Error::invalid("RDATE PERIOD overflow"))?
                } else {
                    parse_ics_datetime_in_registry(right_str, tzid.as_deref(), default_tz, registry)?
                };
                if end_ms < start_ms {
                    return Err(Error::invalid("RDATE PERIOD end precedes start"));
                }
                entries.push(RDateEntry::Period {
                    start_ms,
                    end_ms,
                    tzid: tzid.clone(),
                });
            }
            "DATE-TIME" => {
                if item.len() == 8 && item.bytes().all(|b| b.is_ascii_digit()) {
                    let d = parse_ics_date(item)?;
                    entries.push(RDateEntry::CivilDate {
                        date: d.to_string(),
                    });
                } else {
                    let at_ms =
                        parse_ics_datetime_in_registry(item, tzid.as_deref(), default_tz, registry)?;
                    entries.push(RDateEntry::Instant {
                        at_ms,
                        tzid: tzid.clone(),
                    });
                }
            }
            other => {
                return Err(Error::invalid(format!("unsupported RDATE VALUE={other}")));
            }
        }
    }
    Ok(entries)
}

pub fn parse_exdate_line(
    line: &ContentLine,
    default_tz: &str,
    registry: &TimezoneRegistry,
) -> Result<Vec<ExDateEntry>> {
    let val_type = line
        .param("VALUE")
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "DATE-TIME".to_owned());
    let tzid = line.param("TZID").map(str::to_owned);
    let mut entries = Vec::new();
    for item in line.value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if val_type == "DATE" || (item.len() == 8 && item.bytes().all(|b| b.is_ascii_digit())) {
            let d = parse_ics_date(item)?;
            entries.push(ExDateEntry::CivilDate {
                date: d.to_string(),
            });
        } else {
            let at_ms =
                parse_ics_datetime_in_registry(item, tzid.as_deref(), default_tz, registry)?;
            entries.push(ExDateEntry::Instant {
                at_ms,
                tzid: tzid.clone(),
            });
        }
    }
    Ok(entries)
}

pub fn parse_recurrence_id_line(
    line: &ContentLine,
    default_tz: &str,
    registry: &TimezoneRegistry,
) -> Result<RecurrenceId> {
    let range = match line.param("RANGE") {
        Some(r) if r.eq_ignore_ascii_case("THISANDFUTURE") => RecurrenceRange::ThisAndFuture,
        Some(r) if r.eq_ignore_ascii_case("THISANDPRIOR") => {
            return Err(Error::invalid(
                "deprecated RFC 2445 RANGE=THISANDPRIOR is rejected by RFC 5545",
            ));
        }
        Some(other) => {
            return Err(Error::invalid(format!("unknown RECURRENCE-ID RANGE={other}")));
        }
        None => RecurrenceRange::Single,
    };
    let tzid = line.param("TZID").map(str::to_owned);
    let val_is_date = line
        .param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || (line.value.trim().len() == 8 && line.value.trim().bytes().all(|b| b.is_ascii_digit()));
    if val_is_date {
        let d = parse_ics_date(&line.value)?;
        let at_ms = registry.resolve_local_ms(
            tzid.as_deref().unwrap_or(default_tz),
            d.at(0, 0, 0, 0),
        )?;
        Ok(RecurrenceId {
            at_ms,
            civil_date: Some(d.to_string()),
            tzid,
            range,
        })
    } else {
        let at_ms =
            parse_ics_datetime_in_registry(&line.value, tzid.as_deref(), default_tz, registry)?;
        Ok(RecurrenceId {
            at_ms,
            civil_date: None,
            tzid,
            range,
        })
    }
}

/// Parse a complete `VCALENDAR` containing optional `VTIMEZONE` definitions, a master `VEVENT`,
/// and any number of detached `RECURRENCE-ID` `VEVENT` overrides sharing that UID.
pub fn parse_schedule_from_ics(
    ics_text: &str,
    default_tz: &str,
) -> Result<(RecurrenceSchedule, TimezoneRegistry)> {
    let lines = unfold_ics_lines(ics_text)?;
    let mut registry = TimezoneRegistry::from_ics_lines(&lines)?;
    let _ = registry.ensure_zone(default_tz);

    let mut stack = Vec::<String>::new();
    let mut current_vevent = Vec::<ContentLine>::new();
    let mut vevents = Vec::<Vec<ContentLine>>::new();

    for raw in &lines {
        let cl = ContentLine::parse(raw)?;
        match cl.name.as_str() {
            "BEGIN" => {
                let comp = cl.value.trim().to_ascii_uppercase();
                stack.push(comp);
            }
            "END" => {
                let comp = cl.value.trim().to_ascii_uppercase();
                if stack.pop().as_deref() != Some(comp.as_str()) {
                    return Err(Error::invalid("mismatched BEGIN/END in iCalendar"));
                }
                if comp == "VEVENT" && stack.iter().map(String::as_str).eq(["VCALENDAR"]) {
                    vevents.push(std::mem::take(&mut current_vevent));
                }
            }
            _ if stack.iter().map(String::as_str).eq(["VCALENDAR", "VEVENT"]) => {
                current_vevent.push(cl);
            }
            _ => {}
        }
    }

    if vevents.is_empty() {
        return Err(Error::invalid("no VEVENT found in iCalendar input"));
    }

    let mut master_props: Option<Vec<ContentLine>> = None;
    let mut override_blocks = Vec::<Vec<ContentLine>>::new();
    for block in vevents {
        if block.iter().any(|p| p.name == "RECURRENCE-ID") {
            override_blocks.push(block);
        } else if master_props.is_none() {
            master_props = Some(block);
        }
    }
    let master = master_props
        .ok_or_else(|| Error::invalid("iCalendar recurrence series requires a master VEVENT"))?;

    fn find_prop<'a>(props: &'a [ContentLine], key: &str) -> Option<&'a ContentLine> {
        props.iter().find(|p| p.name == key)
    }
    let uid = find_prop(&master, "UID")
        .map(|p| unescape_ics_text(&p.value))
        .ok_or_else(|| Error::invalid("master VEVENT missing UID"))?;
    let dtstart_prop = find_prop(&master, "DTSTART")
        .ok_or_else(|| Error::invalid("master VEVENT missing DTSTART"))?;
    let all_day = dtstart_prop
        .param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || (dtstart_prop.value.trim().len() == 8
            && dtstart_prop.value.trim().bytes().all(|b| b.is_ascii_digit()));
    let tzid = dtstart_prop
        .param("TZID")
        .map(str::to_owned)
        .or_else(|| {
            dtstart_prop
                .value
                .trim()
                .ends_with(['Z', 'z'])
                .then(|| "UTC".to_owned())
        })
        .unwrap_or_else(|| default_tz.to_owned());

    let mut schedule = if all_day {
        let start_d = parse_ics_date(&dtstart_prop.value)?;
        let start_ms = registry.resolve_local_ms(&tzid, start_d.at(0, 0, 0, 0))?;
        let duration_days = if let Some(dtend) = find_prop(&master, "DTEND") {
            let end_d = parse_ics_date(&dtend.value)?;
            i64::from(
                start_d
                    .until((jiff::Unit::Day, end_d))
                    .map_err(Error::invalid)?
                    .get_days(),
            )
            .max(1)
        } else if let Some(dur) = find_prop(&master, "DURATION") {
            (parse_ics_duration_seconds(&dur.value)? / 86_400).max(1)
        } else {
            1
        };
        RecurrenceSchedule::all_day_series(uid.clone(), start_d, duration_days, start_ms, tzid.clone())
    } else {
        let start_ms = parse_ics_datetime_in_registry(
            &dtstart_prop.value,
            dtstart_prop.param("TZID"),
            &tzid,
            &registry,
        )?;
        let duration_ms = if let Some(dtend) = find_prop(&master, "DTEND") {
            let end_ms = parse_ics_datetime_in_registry(
                &dtend.value,
                dtend.param("TZID"),
                &tzid,
                &registry,
            )?;
            if end_ms < start_ms {
                return Err(Error::invalid("VEVENT DTEND precedes DTSTART"));
            }
            end_ms - start_ms
        } else if let Some(dur) = find_prop(&master, "DURATION") {
            let secs = parse_ics_duration_seconds(&dur.value)?;
            if secs < 0 {
                return Err(Error::invalid("VEVENT DURATION cannot be negative"));
            }
            secs * 1_000
        } else {
            0
        };
        RecurrenceSchedule::timed(uid.clone(), start_ms, duration_ms, tzid.clone())
    };

    schedule.summary = find_prop(&master, "SUMMARY")
        .map(|p| unescape_ics_text(&p.value))
        .unwrap_or_default();
    schedule.description = find_prop(&master, "DESCRIPTION")
        .map(|p| unescape_ics_text(&p.value))
        .unwrap_or_default();
    schedule.location = find_prop(&master, "LOCATION").map(|p| unescape_ics_text(&p.value));
    schedule.sequence = find_prop(&master, "SEQUENCE")
        .and_then(|p| p.value.trim().parse().ok())
        .unwrap_or(0);

    for prop in &master {
        match prop.name.as_str() {
            "RRULE" => schedule.rrules.push(parse_rrule_spec(&prop.value)?),
            "EXRULE" => schedule.exrules.push(parse_rrule_spec(&prop.value)?),
            "RDATE" => schedule
                .rdates
                .extend(parse_rdate_line(prop, &tzid, &registry)?),
            "EXDATE" => schedule
                .exdates
                .extend(parse_exdate_line(prop, &tzid, &registry)?),
            _ => {}
        }
    }

    for block in override_blocks {
        let block_uid = find_prop(&block, "UID")
            .map(|p| unescape_ics_text(&p.value))
            .unwrap_or_default();
        if block_uid != uid {
            continue;
        }
        let rec_line = find_prop(&block, "RECURRENCE-ID").expect("checked RECURRENCE-ID");
        let rec_id = parse_recurrence_id_line(rec_line, &tzid, &registry)?;
        let status = match find_prop(&block, "STATUS")
            .map(|p| p.value.trim().to_ascii_uppercase())
            .as_deref()
        {
            Some("CANCELLED") => InstanceStatus::Cancelled,
            Some("TENTATIVE") => InstanceStatus::Tentative,
            _ => InstanceStatus::Confirmed,
        };
        let mut override_start_ms = None;
        let mut override_end_ms = None;
        let mut override_start_date = None;
        let mut override_end_date = None;
        if let Some(ds) = find_prop(&block, "DTSTART") {
            if schedule.all_day {
                let sd = parse_ics_date(&ds.value)?;
                override_start_ms = Some(registry.resolve_local_ms(&tzid, sd.at(0, 0, 0, 0))?);
                override_start_date = Some(sd.to_string());
                if let Some(de) = find_prop(&block, "DTEND") {
                    let ed = parse_ics_date(&de.value)?;
                    override_end_ms = Some(registry.resolve_local_ms(&tzid, ed.at(0, 0, 0, 0))?);
                    override_end_date = Some(ed.to_string());
                }
            } else {
                let s_ms =
                    parse_ics_datetime_in_registry(&ds.value, ds.param("TZID"), &tzid, &registry)?;
                override_start_ms = Some(s_ms);
                if let Some(de) = find_prop(&block, "DTEND") {
                    override_end_ms = Some(parse_ics_datetime_in_registry(
                        &de.value,
                        de.param("TZID"),
                        &tzid,
                        &registry,
                    )?);
                } else if let Some(dur) = find_prop(&block, "DURATION") {
                    let secs = parse_ics_duration_seconds(&dur.value)?;
                    override_end_ms = Some(s_ms + secs.max(0) * 1_000);
                }
            }
        }
        schedule.detached.push(DetachedInstance {
            recurrence_id: rec_id,
            status,
            override_start_ms,
            override_end_ms,
            override_start_date,
            override_end_date,
            summary: find_prop(&block, "SUMMARY").map(|p| unescape_ics_text(&p.value)),
            description: find_prop(&block, "DESCRIPTION").map(|p| unescape_ics_text(&p.value)),
            location: find_prop(&block, "LOCATION").map(|p| unescape_ics_text(&p.value)),
            sequence: find_prop(&block, "SEQUENCE")
                .and_then(|p| p.value.trim().parse().ok())
                .unwrap_or(schedule.sequence),
        });
    }

    Ok((schedule, registry))
}
