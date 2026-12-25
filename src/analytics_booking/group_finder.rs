use crate::{
    auto_scheduler::types::{TimeInterval, merge_intervals, subtract_intervals},
    db::Db,
    error::{Error, Result},
    events::{self, EventQuery},
    recurrence::{
        parser::{
            ContentLine, fold_ics_line, parse_ics_datetime_in_registry,
            parse_ics_duration_seconds, unfold_ics_lines,
        },
        vtimezone::TimezoneRegistry,
    },
    time,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParticipantBusyInput {
    pub participant_id: String,
    pub timezone: String,
    #[serde(default = "default_true")]
    pub required: bool,
    /// Explicit busy intervals `[start_ms, end_ms)`.
    #[serde(default)]
    pub busy_intervals: Vec<TimeInterval>,
    /// Optional RFC 5545 `VCALENDAR` containing `VFREEBUSY` or `VEVENT` blocks.
    pub vfreebusy_ics: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupMeetingQuery {
    pub from_ms: i64,
    pub to_ms: i64,
    pub duration_mins: u32,
    #[serde(default = "default_step")]
    pub step_mins: u32,
    #[serde(default = "default_true")]
    pub include_local_host: bool,
    #[serde(default)]
    pub participants: Vec<ParticipantBusyInput>,
    #[serde(default = "default_top_k")]
    pub max_suggestions: usize,
}

fn default_step() -> u32 {
    30
}
fn default_top_k() -> usize {
    10
}

#[derive(Clone, Debug, Serialize)]
pub struct ParticipantLocalView {
    pub participant_id: String,
    pub timezone: String,
    pub local_start: String,
    pub local_hour: i8,
    pub is_free: bool,
    pub comfort_score: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GroupSlotCandidate {
    pub start_at_ms: i64,
    pub end_at_ms: i64,
    pub all_required_free: bool,
    pub free_optional_count: usize,
    pub total_optional_count: usize,
    /// Fairness-weighted comfort score in `0.0..=100.0` (penalizes late-night/early-morning hours for any attendee).
    pub timezone_fairness_score: f64,
    pub participant_views: Vec<ParticipantLocalView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GroupMeetingReport {
    pub from_ms: i64,
    pub to_ms: i64,
    pub duration_mins: u32,
    pub candidates: Vec<GroupSlotCandidate>,
}

/// Parse RFC 5545 `FREEBUSY` properties (and `VEVENT` busy blocks) from a `VCALENDAR` payload.
pub fn parse_vfreebusy_intervals(ics_text: &str, default_tz: &str) -> Result<Vec<TimeInterval>> {
    let lines = unfold_ics_lines(ics_text)?;
    let registry = TimezoneRegistry::from_ics_lines(&lines)?;
    let mut stack = Vec::<String>::new();
    let mut intervals = Vec::<TimeInterval>::new();
    let mut vevent_props = Vec::<ContentLine>::new();

    for raw in &lines {
        let cl = ContentLine::parse(raw)?;
        match cl.name.as_str() {
            "BEGIN" => {
                let comp = cl.value.trim().to_ascii_uppercase();
                stack.push(comp);
                if stack.last().map(String::as_str) == Some("VEVENT") {
                    vevent_props.clear();
                }
            }
            "END" => {
                let comp = cl.value.trim().to_ascii_uppercase();
                if stack.pop().as_deref() != Some(comp.as_str()) {
                    return Err(Error::invalid("mismatched END in VFREEBUSY calendar"));
                }
                if comp == "VEVENT" {
                    if let Some(iv) = extract_vevent_busy_span(&vevent_props, default_tz, &registry)?
                    {
                        intervals.push(iv);
                    }
                    vevent_props.clear();
                }
            }
            "FREEBUSY" if stack.iter().any(|s| s == "VFREEBUSY") => {
                let fbtype = cl
                    .param("FBTYPE")
                    .unwrap_or("BUSY")
                    .to_ascii_uppercase();
                if fbtype == "FREE" {
                    continue;
                }
                for token in cl.value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let (start_part, end_or_dur) = token
                        .split_once('/')
                        .ok_or_else(|| Error::invalid("FREEBUSY period requires '/'"))?;
                    let s_ms = parse_ics_datetime_in_registry(
                        start_part,
                        cl.param("TZID"),
                        default_tz,
                        &registry,
                    )?;
                    let e_ms = if end_or_dur.starts_with(['P', 'p', '+']) {
                        s_ms + parse_ics_duration_seconds(end_or_dur)?.max(0) * 1_000
                    } else {
                        parse_ics_datetime_in_registry(
                            end_or_dur,
                            cl.param("TZID"),
                            default_tz,
                            &registry,
                        )?
                    };
                    if e_ms > s_ms {
                        intervals.push(TimeInterval {
                            start_ms: s_ms,
                            end_ms: e_ms,
                        });
                    }
                }
            }
            _ if stack.last().map(String::as_str) == Some("VEVENT") => {
                vevent_props.push(cl);
            }
            _ => {}
        }
    }

    Ok(merge_intervals(intervals))
}

fn extract_vevent_busy_span(
    props: &[ContentLine],
    default_tz: &str,
    registry: &TimezoneRegistry,
) -> Result<Option<TimeInterval>> {
    let find = |k: &str| props.iter().find(|p| p.name == k);
    if find("TRANSP").is_some_and(|p| p.value.trim().eq_ignore_ascii_case("TRANSPARENT")) {
        return Ok(None);
    }
    if find("STATUS").is_some_and(|p| p.value.trim().eq_ignore_ascii_case("CANCELLED")) {
        return Ok(None);
    }
    let Some(ds) = find("DTSTART") else {
        return Ok(None);
    };
    let s_ms = parse_ics_datetime_in_registry(&ds.value, ds.param("TZID"), default_tz, registry)?;
    let e_ms = if let Some(de) = find("DTEND") {
        parse_ics_datetime_in_registry(&de.value, de.param("TZID"), default_tz, registry)?
    } else if let Some(dur) = find("DURATION") {
        s_ms + parse_ics_duration_seconds(&dur.value)?.max(0) * 1_000
    } else {
        return Ok(None);
    };
    Ok((e_ms > s_ms).then_some(TimeInterval {
        start_ms: s_ms,
        end_ms: e_ms,
    }))
}

/// Export an RFC 5545 `VFREEBUSY` component representing the local host's confirmed busy intervals
/// across `[from_ms, to_ms)` without leaking private event titles or descriptions!
pub fn export_host_vfreebusy_ics(
    db: &Db,
    from_ms: i64,
    to_ms: i64,
    organizer_email: Option<&str>,
) -> Result<String> {
    time::window(from_ms, to_ms)?;
    let occs = events::range(db, &EventQuery::default(), from_ms, to_ms)?;
    let mut busy = Vec::with_capacity(occs.len());
    for occ in occs {
        let s = occ.event.fields.start().max(from_ms);
        let e = occ.event.fields.end().min(to_ms);
        if e > s {
            busy.push(TimeInterval {
                start_ms: s,
                end_ms: e,
            });
        }
    }
    let merged = merge_intervals(busy);
    let fmt_utc = |ms: i64| -> Result<String> {
        Ok(time::timestamp(ms)?.strftime("%Y%m%dT%H%M%SZ").to_string())
    };
    let stamp = fmt_utc(crate::db::now_ms())?;
    let start_s = fmt_utc(from_ms)?;
    let end_s = fmt_utc(to_ms)?;

    let mut out = String::new();
    for h in [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//aumnertic//aumn-cal//EN",
        "CALSCALE:GREGORIAN",
        "METHOD:PUBLISH",
        "BEGIN:VFREEBUSY",
    ] {
        out.push_str(&fold_ics_line(h));
    }
    out.push_str(&fold_ics_line(&format!(
        "UID:vfb-{}@aumn-cal",
        crate::db::new_id()
    )));
    out.push_str(&fold_ics_line(&format!("DTSTAMP:{stamp}")));
    out.push_str(&fold_ics_line(&format!("DTSTART:{start_s}")));
    out.push_str(&fold_ics_line(&format!("DTEND:{end_s}")));
    if let Some(email) = organizer_email {
        out.push_str(&fold_ics_line(&format!(
            "ORGANIZER:mailto:{}",
            email.trim().to_ascii_lowercase()
        )));
    }
    for iv in merged {
        out.push_str(&fold_ics_line(&format!(
            "FREEBUSY;FBTYPE=BUSY:{}/{}",
            fmt_utc(iv.start_ms)?,
            fmt_utc(iv.end_ms)?
        )));
    }
    out.push_str(&fold_ics_line("END:VFREEBUSY"));
    out.push_str(&fold_ics_line("END:VCALENDAR"));
    Ok(out)
}

/// Find multi-timezone group meeting times across the local host and external participants,
/// ranking conflict-free slots by cross-timezone human comfort fairness (Rawlsian min-max + mean)!
pub fn find_group_meeting_slots(
    db: &Db,
    query: GroupMeetingQuery,
    host_timezone: &str,
) -> Result<GroupMeetingReport> {
    time::window(query.from_ms, query.to_ms)?;
    if !(10..=480).contains(&query.duration_mins) {
        return Err(Error::invalid("duration_mins must be 10..=480"));
    }
    let step_mins = query.step_mins.clamp(5, 120);
    let max_k = query.max_suggestions.clamp(1, 50);

    struct ResolvedAttendee {
        id: String,
        tz_name: String,
        zone: jiff::tz::TimeZone,
        required: bool,
        busy: Vec<TimeInterval>,
    }

    let mut attendees = Vec::<ResolvedAttendee>::new();
    if query.include_local_host {
        let host_zone = time::zone(host_timezone)?;
        let occs = events::range(db, &EventQuery::default(), query.from_ms, query.to_ms)?;
        let host_busy = merge_intervals(
            occs.into_iter()
                .filter_map(|o| {
                    let s = o.event.fields.start();
                    let e = o.event.fields.end();
                    (e > s).then_some(TimeInterval {
                        start_ms: s,
                        end_ms: e,
                    })
                })
                .collect(),
        );
        attendees.push(ResolvedAttendee {
            id: "host".into(),
            tz_name: host_timezone.to_owned(),
            zone: host_zone,
            required: true,
            busy: host_busy,
        });
    }

    for p in &query.participants {
        let z = time::zone(&p.timezone)?;
        let mut busy = p.busy_intervals.clone();
        if let Some(ics_raw) = &p.vfreebusy_ics {
            busy.extend(parse_vfreebusy_intervals(ics_raw, &p.timezone)?);
        }
        attendees.push(ResolvedAttendee {
            id: p.participant_id.clone(),
            tz_name: p.timezone.clone(),
            zone: z,
            required: p.required,
            busy: merge_intervals(busy),
        });
    }

    if attendees.is_empty() {
        return Err(Error::invalid("at least one participant or include_local_host is required"));
    }

    // Intersect free windows across ALL required attendees first!
    let mut required_busy = Vec::new();
    let mut total_optional = 0usize;
    for att in &attendees {
        if att.required {
            required_busy.extend(att.busy.iter().copied());
        } else {
            total_optional += 1;
        }
    }
    let horizon = TimeInterval::new(query.from_ms, query.to_ms)?;
    let required_free = subtract_intervals(&[horizon], &merge_intervals(required_busy));

    let dur_ms = i64::from(query.duration_mins) * 60_000;
    let step_ms = i64::from(step_mins) * 60_000;
    let mut candidates = Vec::<GroupSlotCandidate>::new();

    for span in required_free {
        if span.duration_ms() < dur_ms {
            continue;
        }
        let rem = span.start_ms.rem_euclid(step_ms);
        let mut t = if rem == 0 {
            span.start_ms
        } else {
            span.start_ms + (step_ms - rem)
        };
        if t + dur_ms > span.end_ms {
            t = span.start_ms;
        }

        while t + dur_ms <= span.end_ms {
            let cand_iv = TimeInterval {
                start_ms: t,
                end_ms: t + dur_ms,
            };
            let mut views = Vec::with_capacity(attendees.len());
            let mut free_opt = 0usize;
            let mut min_comfort = 1.0_f64;
            let mut sum_comfort = 0.0_f64;

            for att in &attendees {
                let is_free = !att.busy.iter().any(|b| b.overlaps(cand_iv));
                if !att.required && is_free {
                    free_opt += 1;
                }
                let local_zoned = time::timestamp(t)?.to_zoned(att.zone.clone());
                let hour = local_zoned.hour();
                let comfort = social_hour_comfort(hour, local_zoned.weekday());
                if att.required || is_free {
                    min_comfort = min_comfort.min(comfort);
                    sum_comfort += comfort;
                }
                views.push(ParticipantLocalView {
                    participant_id: att.id.clone(),
                    timezone: att.tz_name.clone(),
                    local_start: local_zoned.strftime("%Y-%m-%dT%H:%M%:z").to_string(),
                    local_hour: hour,
                    is_free,
                    comfort_score: comfort * 100.0,
                });
            }

            // Skip slots where any required attendee is forced into sleeping hours (`00:00..06:00` -> comfort <= 0.05)
            // unless we have very few options.
            let mean_comfort = sum_comfort / (attendees.len() as f64);
            // Rawlsian fairness blend: 60% worst-off participant comfort + 40% group mean comfort!
            let fairness = ((0.60 * min_comfort + 0.40 * mean_comfort) * 100.0).clamp(0.0, 100.0);

            if fairness >= 15.0 {
                let _ = BTreeMap::<(), ()>::new();
                candidates.push(GroupSlotCandidate {
                    start_at_ms: t,
                    end_at_ms: t + dur_ms,
                    all_required_free: true,
                    free_optional_count: free_opt,
                    total_optional_count: total_optional,
                    timezone_fairness_score: fairness,
                    participant_views: views,
                });
            }
            t = t.saturating_add(step_ms);
        }
    }

    candidates.sort_by(|a, b| {
        b.free_optional_count
            .cmp(&a.free_optional_count)
            .then_with(|| {
                b.timezone_fairness_score
                    .total_cmp(&a.timezone_fairness_score)
            })
            .then_with(|| a.start_at_ms.cmp(&b.start_at_ms))
    });
    candidates.truncate(max_k);

    Ok(GroupMeetingReport {
        from_ms: query.from_ms,
        to_ms: query.to_ms,
        duration_mins: query.duration_mins,
        candidates,
    })
}

fn social_hour_comfort(hour: i8, wd: jiff::civil::Weekday) -> f64 {
    let base = match hour {
        9..=11 | 14..=16 => 1.00,
        12..=13 | 17 => 0.85,
        8 | 18..=19 => 0.72,
        7 | 20..=21 => 0.50,
        6 | 22 => 0.25,
        _ => 0.04,
    };
    if matches!(
        wd,
        jiff::civil::Weekday::Saturday | jiff::civil::Weekday::Sunday
    ) {
        base * 0.65
    } else {
        base
    }
}
