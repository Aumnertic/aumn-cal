pub mod expander;
pub mod itip;
pub mod overrides;
pub mod parser;
pub mod types;
pub mod vtimezone;

use crate::{
    db::Db,
    error::{Error, Result},
    events::{self, Event},
    time,
};
use serde::{Deserialize, Serialize};
pub use types::{
    DetachedInstance, ExDateEntry, ExpandedOccurrence, ExpansionLimits, ExpansionReport, Frequency,
    InstanceStatus, OccurrenceOrigin, RDateEntry, RRuleSpec, RecurrenceId, RecurrenceRange,
    RecurrenceSchedule, SkipStrategy, UntilBound, Weekday, WeekdayNum,
};
pub use vtimezone::{FoldPolicy, GapPolicy, TimezoneRegistry, VTimezoneDef};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpandRequest {
    pub event_id: Option<String>,
    pub ics: Option<String>,
    pub from_ms: i64,
    pub to_ms: i64,
    pub max_instances: Option<usize>,
    #[serde(default)]
    pub include_cancelled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItipBatchRequest {
    pub messages: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ItipBatchResponse {
    pub uid: String,
    pub sequence: i64,
    pub series_cancelled: bool,
    pub attendee_count: usize,
    pub counter_proposal_count: usize,
    pub results: Vec<itip::ItipApplyResult>,
}

pub fn schedule_from_stored_event(
    conn: &rusqlite::Connection,
    event: &Event,
    default_tz: &str,
) -> Result<(RecurrenceSchedule, TimezoneRegistry)> {
    let tzid = event
        .fields
        .timezone
        .clone()
        .unwrap_or_else(|| default_tz.to_owned());
    let mut registry = TimezoneRegistry::new();
    registry.ensure_zone(&tzid)?;

    let mut schedule = if event.fields.all_day {
        let sd = time::date(
            event
                .fields
                .start_date
                .as_deref()
                .ok_or_else(|| Error::invalid("all-day event missing start_date"))?,
        )?;
        let ed = match &event.fields.end_date {
            Some(s) => time::date(s)?,
            None => sd.tomorrow().map_err(Error::invalid)?,
        };
        let days = i64::from(sd.until((jiff::Unit::Day, ed)).map_err(Error::invalid)?.get_days()).max(1);
        RecurrenceSchedule::all_day_series(event.ics_uid.clone(), sd, days, event.fields.start(), tzid.clone())
    } else {
        RecurrenceSchedule::timed(
            event.ics_uid.clone(),
            event.fields.start(),
            (event.fields.end() - event.fields.start()).max(0),
            tzid.clone(),
        )
    };
    schedule.summary = event.fields.title.clone();
    schedule.description = event.fields.description.clone();
    schedule.location = event.fields.location.clone();
    schedule.sequence = (event.version - 1).max(0);

    if let Some(raw_rules) = &event.fields.rrule {
        for line_str in events::recurrence_lines(raw_rules) {
            let cl = parser::ContentLine::parse(&line_str)?;
            match cl.name.as_str() {
                "RRULE" => schedule.rrules.push(parser::parse_rrule_spec(&cl.value)?),
                "EXRULE" => schedule.exrules.push(parser::parse_rrule_spec(&cl.value)?),
                "RDATE" => schedule.rdates.extend(parser::parse_rdate_line(&cl, &tzid, &registry)?),
                "EXDATE" => schedule.exdates.extend(parser::parse_exdate_line(&cl, &tzid, &registry)?),
                _ => {}
            }
        }
    }
    if let Some(excluded_set) = events::overrides(conn, None, None)?.get(&event.id) {
        for &at_ms in excluded_set {
            schedule.exdates.push(ExDateEntry::Instant { at_ms, tzid: Some(tzid.clone()) });
        }
    }
    Ok((schedule, registry))
}

pub fn handle_expand(db: &Db, req: ExpandRequest, default_tz: &str) -> Result<ExpansionReport> {
    time::window(req.from_ms, req.to_ms)?;
    let limits = ExpansionLimits {
        max_instances: req.max_instances.unwrap_or(2_500).clamp(1, 10_000),
        max_iterations: 100_000,
        include_cancelled_overrides: req.include_cancelled,
    };
    match (req.event_id.as_deref(), req.ics.as_deref()) {
        (Some(event_id), None) => {
            let (sched, reg) = db.read(|conn| {
                let ev = Event::get(conn, event_id)?;
                schedule_from_stored_event(conn, &ev, default_tz)
            })?;
            overrides::expand_schedule(&sched, &reg, req.from_ms, req.to_ms, limits)
        }
        (None, Some(ics_text)) => {
            let (sched, reg) = parser::parse_schedule_from_ics(ics_text, default_tz)?;
            overrides::expand_schedule(&sched, &reg, req.from_ms, req.to_ms, limits)
        }
        _ => Err(Error::invalid("supply exactly one of `event_id` or `ics`")),
    }
}

pub fn handle_itip_batch(req: ItipBatchRequest, default_tz: &str) -> Result<ItipBatchResponse> {
    if req.messages.is_empty() {
        return Err(Error::invalid("messages list cannot be empty"));
    }
    let parsed_msgs = req
        .messages
        .iter()
        .map(|m| itip::parse_itip_message(m, default_tz))
        .collect::<Result<Vec<_>>>()?;
    let first_ev = parsed_msgs[0]
        .events
        .first()
        .ok_or_else(|| Error::invalid("missing VEVENT"))?;
    let start = first_ev.start_ms.unwrap_or(0);
    let dur = first_ev.end_ms.map(|e| (e - start).max(0)).unwrap_or(3_600_000);
    let mut sched = RecurrenceSchedule::timed(first_ev.uid.clone(), start, dur, first_ev.tzid.clone());
    sched.summary = first_ev.summary.clone().unwrap_or_default();
    sched.rrules = first_ev.rrules.clone();

    let mut state = itip::ItipScheduleState::from_schedule(sched);
    let mut all_results = Vec::new();
    for msg in &parsed_msgs {
        all_results.extend(itip::apply_itip_message(&mut state, msg)?);
    }
    Ok(ItipBatchResponse {
        uid: state.schedule.uid,
        sequence: state.schedule.sequence,
        series_cancelled: state.series_cancelled,
        attendee_count: state.master_attendees.len(),
        counter_proposal_count: state.counter_proposals.len(),
        results: all_results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::{Actor, Tokens},
        db::Db,
        events::{self, EventFields, EventQuery, NewEvent},
        ics, time,
    };
    use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};

    #[test]
    fn bugfixes_cover_dst_fold_gap_windows_tz_auth_and_ics_edge_cases() {
        let ny = time::zone("Eastern Standard Time").unwrap();
        let gap_ms = time::parse_in("2027-03-14T02:30:00", &ny).unwrap();
        let post_gap = time::parse_in("2027-03-14T03:30:00", &ny).unwrap();
        assert_eq!(gap_ms, post_gap);
        assert!(time::parse_in_strict("2027-03-14T02:30:00", &ny).is_err());

        let fold_first = time::parse_in("2027-11-07T01:30:00", &ny).unwrap();
        let before_fold = time::parse_in("2027-11-07T00:30:00", &ny).unwrap();
        assert_eq!(fold_first - before_fold, 3_600_000);

        let tokens = Tokens {
            human: Some("human-secret-123".into()),
            agent: Some("agent-secret-456".into()),
            ics: Some("ics-secret-789".into()),
        };
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("bearer   agent-secret-456  "));
        assert_eq!(tokens.authenticate(&headers).unwrap(), Actor::Agent);
        assert!(crate::auth::matches_hash(
            &crate::auth::hash("human-secret-123").to_ascii_uppercase(),
            "human-secret-123"
        ));
        assert!(!crate::auth::matches_hash("short", "human-secret-123"));

        let db = Db::open(":memory:".as_ref()).unwrap();
        let ev = events::create(
            &db,
            NewEvent {
                source_ref: None,
                external_id: None,
                fields: EventFields {
                    title: "Sprint".into(),
                    description: String::new(),
                    location: None,
                    category: "general".into(),
                    event_kind: "span".into(),
                    all_day: true,
                    start_at_ms: None,
                    end_at_ms: None,
                    start_date: Some("2027-03-13".into()),
                    end_date: Some("2027-03-14".into()),
                    timezone: Some("America/New_York".into()),
                    rrule: Some("RRULE:FREQ=DAILY;UNTIL=20270316\nEXDATE;TZID=America/New_York;VALUE=date:20270315".into()),
                    priority: 2,
                    confidence: None,
                    reminders: vec![],
                },
            },
            Actor::Human,
            false,
            "America/New_York",
        )
        .unwrap();
        let from = time::parse_in("2027-03-13T00:00:00", &ny).unwrap();
        let to = time::parse_in("2027-03-18T00:00:00", &ny).unwrap();
        let occs = events::range(&db, &EventQuery::default(), from, to).unwrap();
        assert_eq!(occs.len(), 3, "expected Mar 13, 14, 16 for {}", ev.id);

        let feed = concat!(
            "BEGIN:vcalendar\r\nVERSION:2.0\r\n",
            "BEGIN:vevent\r\nUID:series-1@example\r\n",
            "DTSTART;X-NOTE=\"Room;A^'1\";TZID=\"Eastern Standard Time\":20270405T090000\r\n",
            "DURATION:PT1H\r\nRRULE:FREQ=DAILY;COUNT=3\r\nSUMMARY:Lecture\r\n",
            "BEGIN:valarm\r\nACTION:DISPLAY\r\nTRIGGER:PT0S\r\nEND:valarm\r\n",
            "END:vevent\r\n",
            "BEGIN:VEVENT\r\nUID:series-1@example\r\n",
            "RECURRENCE-ID;TZID=\"Eastern Standard Time\":20270406T090000\r\n",
            "DTSTART;TZID=\"Eastern Standard Time\":20270406T110000\r\n",
            "DURATION:PT1H\r\nSUMMARY:Moved Lecture\r\nSTATUS:tentative\r\n",
            "END:VEVENT\r\nEND:vcalendar\r\n"
        );
        let imp = ics::import(&db, feed, "school_ics", "America/New_York").unwrap();
        assert_eq!(imp.created, 2);
        let w_from = time::parse_in("2027-04-05T00:00:00", &ny).unwrap();
        let w_to = time::parse_in("2027-04-08T00:00:00", &ny).unwrap();
        let confirmed = events::range(&db, &EventQuery::default(), w_from, w_to).unwrap();
        assert_eq!(confirmed.len(), 2);
        assert_eq!(confirmed[0].event.fields.reminders, vec![0]);
    }

    #[test]
    fn vtimezone_bysetpos_rdate_period_thisandfuture_and_itip_workflow() {
        let ics_doc = concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n",
            "BEGIN:VTIMEZONE\r\nTZID:Custom/Metropolis\r\n",
            "BEGIN:STANDARD\r\nDTSTART:20261101T020000\r\nTZOFFSETFROM:-0400\r\nTZOFFSETTO:-0500\r\n",
            "RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU\r\nTZNAME:MST\r\nEND:STANDARD\r\n",
            "BEGIN:DAYLIGHT\r\nDTSTART:20270314T020000\r\nTZOFFSETFROM:-0500\r\nTZOFFSETTO:-0400\r\n",
            "RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU\r\nTZNAME:MDT\r\nEND:DAYLIGHT\r\n",
            "END:VTIMEZONE\r\n",
            "BEGIN:VEVENT\r\nUID:board-review@aumn\r\n",
            "DTSTART;TZID=Custom/Metropolis:20270129T100000\r\nDURATION:PT1H\r\n",
            "RRULE:FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1;COUNT=4\r\n",
            "RDATE;TZID=Custom/Metropolis;VALUE=PERIOD:20270215T140000/PT2H\r\n",
            "EXDATE;TZID=Custom/Metropolis:20270226T100000\r\n",
            "SUMMARY:Last Weekday Review\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:board-review@aumn\r\n",
            "RECURRENCE-ID;TZID=Custom/Metropolis;RANGE=THISANDFUTURE:20270331T100000\r\n",
            "DTSTART;TZID=Custom/Metropolis:20270331T110000\r\nDURATION:PT90M\r\n",
            "SUMMARY:Shifted Spring Review\r\nSEQUENCE:2\r\nEND:VEVENT\r\n",
            "END:VCALENDAR\r\n"
        );
        let (schedule, registry) = parser::parse_schedule_from_ics(ics_doc, "UTC").unwrap();
        let from_ms = registry.resolve_local_ms("Custom/Metropolis", "2027-01-01T00:00:00".parse().unwrap()).unwrap();
        let to_ms = registry.resolve_local_ms("Custom/Metropolis", "2027-06-01T00:00:00".parse().unwrap()).unwrap();
        let report = overrides::expand_schedule(&schedule, &registry, from_ms, to_ms, ExpansionLimits::default()).unwrap();
        assert_eq!(report.occurrences.len(), 4);
        assert_eq!(report.occurrences[1].end_at_ms - report.occurrences[1].start_at_ms, 2 * 3_600_000);
        assert_eq!(report.occurrences[2].summary, "Shifted Spring Review");
        assert_eq!(report.occurrences[3].summary, "Shifted Spring Review");

        let split_target = report.occurrences[2].recurrence_id_ms;
        let (prior, future) = overrides::split_series_this_and_future(
            &schedule,
            &registry,
            split_target,
            "board-review-v2@aumn".into(),
            None,
            None,
        )
        .unwrap();
        let prior_rep = overrides::expand_schedule(&prior, &registry, from_ms, to_ms, ExpansionLimits::default()).unwrap();
        assert_eq!(prior_rep.occurrences.len(), 2);
        assert_eq!(future.uid, "board-review-v2@aumn");

        let leap_rule = parser::parse_rrule_spec("FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=29;SKIP=BACKWARD;COUNT=3").unwrap();
        leap_rule.validate().unwrap();
        let leap_start = registry.resolve_local_ms("UTC", "2024-02-29T09:00:00".parse().unwrap()).unwrap();
        let mut leap_sched = RecurrenceSchedule::timed("leap@aumn", leap_start, 3_600_000, "UTC");
        leap_sched.rrules.push(leap_rule);
        let leap_rep = overrides::expand_schedule(
            &leap_sched,
            &registry,
            leap_start - 1_000,
            registry.resolve_local_ms("UTC", "2027-01-01T00:00:00".parse().unwrap()).unwrap(),
            ExpansionLimits::default(),
        )
        .unwrap();
        assert_eq!(leap_rep.occurrences.len(), 3);

        let req_ics = concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n",
            "UID:sync-meet@aumn\r\nSEQUENCE:1\r\nDTSTAMP:20270501T080000Z\r\n",
            "DTSTART:20270510T150000Z\r\nDTEND:20270510T160000Z\r\nSUMMARY:Architecture Sync\r\n",
            "ORGANIZER;CN=Lead:mailto:lead@aumn.dev\r\n",
            "ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:alice@aumn.dev\r\n",
            "ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:bob@aumn.dev\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let reply_ics = itip::build_itip_reply_ics(
            "sync-meet@aumn",
            1,
            time::parse_in("2027-05-01T09:00:00Z", &time::zone("UTC").unwrap()).unwrap(),
            None,
            "alice@aumn.dev",
            Some("Alice"),
            itip::PartStat::Accepted,
            None,
            Some("See you there"),
        )
        .unwrap();
        let counter_ics = concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:COUNTER\r\nBEGIN:VEVENT\r\n",
            "UID:sync-meet@aumn\r\nSEQUENCE:1\r\nDTSTAMP:20270501T093000Z\r\n",
            "DTSTART:20270510T170000Z\r\nDTEND:20270510T180000Z\r\n",
            "ATTENDEE;PARTSTAT=TENTATIVE:mailto:bob@aumn.dev\r\n",
            "COMMENT:Prefer two hours later\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let batch = handle_itip_batch(
            ItipBatchRequest {
                messages: vec![req_ics.into(), reply_ics, counter_ics.into()],
            },
            "UTC",
        )
        .unwrap();
        assert_eq!(batch.attendee_count, 2);
        assert_eq!(batch.counter_proposal_count, 1);
    }
}
