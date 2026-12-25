use super::parser::{
    ContentLine, escape_ics_text, fold_ics_line, parse_ics_date, parse_ics_datetime_in_registry,
    parse_ics_duration_seconds, parse_recurrence_id_line, parse_rrule_spec, unescape_ics_text,
    unfold_ics_lines,
};
use super::types::{
    DetachedInstance, InstanceStatus, RDateEntry, RRuleSpec, RecurrenceId, RecurrenceSchedule,
};
use super::vtimezone::TimezoneRegistry;
use crate::{
    error::{Error, Result},
    time,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ItipMethod {
    Publish,
    Request,
    Reply,
    Add,
    Cancel,
    Refresh,
    Counter,
    DeclineCounter,
}

impl ItipMethod {
    pub fn from_ics(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "PUBLISH" => Ok(Self::Publish),
            "REQUEST" => Ok(Self::Request),
            "REPLY" => Ok(Self::Reply),
            "ADD" => Ok(Self::Add),
            "CANCEL" => Ok(Self::Cancel),
            "REFRESH" => Ok(Self::Refresh),
            "COUNTER" => Ok(Self::Counter),
            "DECLINECOUNTER" => Ok(Self::DeclineCounter),
            other => Err(Error::invalid(format!("unsupported iTIP METHOD: {other}"))),
        }
    }

    pub fn as_ics(self) -> &'static str {
        match self {
            Self::Publish => "PUBLISH",
            Self::Request => "REQUEST",
            Self::Reply => "REPLY",
            Self::Add => "ADD",
            Self::Cancel => "CANCEL",
            Self::Refresh => "REFRESH",
            Self::Counter => "COUNTER",
            Self::DeclineCounter => "DECLINECOUNTER",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING-KEBAB-CASE")]
pub enum PartStat {
    #[default]
    NeedsAction,
    Accepted,
    Declined,
    Tentative,
    Delegated,
}

impl PartStat {
    pub fn from_ics(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "NEEDS-ACTION" => Ok(Self::NeedsAction),
            "ACCEPTED" => Ok(Self::Accepted),
            "DECLINED" => Ok(Self::Declined),
            "TENTATIVE" => Ok(Self::Tentative),
            "DELEGATED" => Ok(Self::Delegated),
            other => Err(Error::invalid(format!("invalid PARTSTAT: {other}"))),
        }
    }

    pub fn as_ics(self) -> &'static str {
        match self {
            Self::NeedsAction => "NEEDS-ACTION",
            Self::Accepted => "ACCEPTED",
            Self::Declined => "DECLINED",
            Self::Tentative => "TENTATIVE",
            Self::Delegated => "DELEGATED",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Organizer {
    pub cal_address: String,
    pub cn: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attendee {
    pub cal_address: String,
    pub cn: Option<String>,
    pub role: String,
    pub partstat: PartStat,
    pub rsvp: bool,
    pub comment: Option<String>,
    pub updated_dtstamp_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterProposal {
    pub attendee_address: String,
    pub recurrence_id_ms: Option<i64>,
    pub proposed_start_ms: i64,
    pub proposed_end_ms: i64,
    pub proposed_location: Option<String>,
    pub comment: Option<String>,
    pub sequence: i64,
    pub dtstamp_ms: i64,
    pub declined: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItipEventPayload {
    pub uid: String,
    pub sequence: i64,
    pub dtstamp_ms: i64,
    pub recurrence_id: Option<RecurrenceId>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub all_day: bool,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub tzid: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub status: Option<InstanceStatus>,
    pub organizer: Option<Organizer>,
    pub attendees: Vec<Attendee>,
    pub rrules: Vec<RRuleSpec>,
    pub comment: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItipMessage {
    pub method: ItipMethod,
    pub events: Vec<ItipEventPayload>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ItipScheduleState {
    pub schedule: RecurrenceSchedule,
    pub last_dtstamp_ms: i64,
    pub series_cancelled: bool,
    pub organizer: Option<Organizer>,
    pub master_attendees: BTreeMap<String, Attendee>,
    pub instance_attendees: BTreeMap<i64, BTreeMap<String, Attendee>>,
    pub counter_proposals: Vec<CounterProposal>,
}

impl ItipScheduleState {
    pub fn from_schedule(schedule: RecurrenceSchedule) -> Self {
        Self {
            schedule,
            last_dtstamp_ms: 0,
            series_cancelled: false,
            organizer: None,
            master_attendees: BTreeMap::new(),
            instance_attendees: BTreeMap::new(),
            counter_proposals: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItipDisposition {
    Applied,
    IgnoredStaleSequence,
    IgnoredStaleDtstamp,
    RefreshRequested,
    CounterRecorded,
    CounterDeclined,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ItipApplyResult {
    pub method: ItipMethod,
    pub uid: String,
    pub disposition: ItipDisposition,
    pub request_status_code: &'static str,
    pub summary_note: String,
}

pub fn normalize_cal_address(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("mailto:")
        .or_else(|| trimmed.strip_prefix("MAILTO:"))
    {
        format!("mailto:{}", rest.trim().to_ascii_lowercase())
    } else if trimmed.contains('@') && !trimmed.contains(':') {
        format!("mailto:{}", trimmed.to_ascii_lowercase())
    } else {
        trimmed.to_ascii_lowercase()
    }
}

pub fn parse_itip_message(ics_text: &str, default_tz: &str) -> Result<ItipMessage> {
    let lines = unfold_ics_lines(ics_text)?;
    let registry = TimezoneRegistry::from_ics_lines(&lines)?;
    let mut stack = Vec::<String>::new();
    let mut method: Option<ItipMethod> = None;
    let mut props = Vec::<ContentLine>::new();
    let mut events = Vec::<ItipEventPayload>::new();

    for raw in &lines {
        let cl = ContentLine::parse(raw)?;
        match cl.name.as_str() {
            "BEGIN" => {
                let comp = cl.value.trim().to_ascii_uppercase();
                if stack.is_empty() && comp != "VCALENDAR" {
                    return Err(Error::invalid("iTIP message must begin with VCALENDAR"));
                }
                stack.push(comp);
            }
            "END" => {
                let comp = cl.value.trim().to_ascii_uppercase();
                if stack.pop().as_deref() != Some(comp.as_str()) {
                    return Err(Error::invalid("mismatched END in iTIP message"));
                }
                if comp == "VEVENT" && stack.iter().map(String::as_str).eq(["VCALENDAR"]) {
                    events.push(parse_itip_vevent(&props, default_tz, &registry)?);
                    props.clear();
                }
            }
            "METHOD" if stack.iter().map(String::as_str).eq(["VCALENDAR"]) => {
                method = Some(ItipMethod::from_ics(&cl.value)?);
            }
            _ if stack.iter().map(String::as_str).eq(["VCALENDAR", "VEVENT"]) => props.push(cl),
            _ => {}
        }
    }
    let method = method.ok_or_else(|| Error::invalid("iTIP requires METHOD"))?;
    if events.is_empty() {
        return Err(Error::invalid("iTIP requires at least one VEVENT"));
    }
    Ok(ItipMessage { method, events })
}

fn parse_itip_vevent(
    props: &[ContentLine],
    default_tz: &str,
    registry: &TimezoneRegistry,
) -> Result<ItipEventPayload> {
    let find = |key: &str| props.iter().find(|p| p.name == key);
    let uid = find("UID")
        .map(|p| unescape_ics_text(&p.value))
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Error::invalid("iTIP VEVENT requires UID"))?;
    let sequence: i64 = find("SEQUENCE")
        .map(|p| p.value.trim().parse().map_err(|_| Error::invalid("invalid SEQUENCE")))
        .transpose()?
        .unwrap_or(0);
    if sequence < 0 {
        return Err(Error::invalid("SEQUENCE must be nonnegative"));
    }
    let dtstamp_ms = match find("DTSTAMP") {
        Some(ds) => parse_ics_datetime_in_registry(&ds.value, ds.param("TZID"), "UTC", registry)?,
        None => 0,
    };
    let ds_prop = find("DTSTART");
    let tzid = ds_prop
        .and_then(|p| p.param("TZID").map(str::to_owned))
        .or_else(|| ds_prop.filter(|p| p.value.trim().ends_with(['Z', 'z'])).map(|_| "UTC".to_owned()))
        .unwrap_or_else(|| default_tz.to_owned());

    let (mut all_day, mut start_ms, mut end_ms, mut start_date, mut end_date) =
        (false, None, None, None, None);
    if let Some(ds) = ds_prop {
        all_day = ds.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
            || (ds.value.trim().len() == 8 && ds.value.trim().bytes().all(|b| b.is_ascii_digit()));
        if all_day {
            let sd = parse_ics_date(&ds.value)?;
            let ed = match find("DTEND") {
                Some(de) => parse_ics_date(&de.value)?,
                None => sd.tomorrow().map_err(Error::invalid)?,
            };
            start_ms = Some(registry.resolve_local_ms(&tzid, sd.at(0, 0, 0, 0))?);
            end_ms = Some(registry.resolve_local_ms(&tzid, ed.at(0, 0, 0, 0))?);
            start_date = Some(sd.to_string());
            end_date = Some(ed.to_string());
        } else {
            let s = parse_ics_datetime_in_registry(&ds.value, ds.param("TZID"), &tzid, registry)?;
            let e = if let Some(de) = find("DTEND") {
                parse_ics_datetime_in_registry(&de.value, de.param("TZID"), &tzid, registry)?
            } else if let Some(dur) = find("DURATION") {
                s + parse_ics_duration_seconds(&dur.value)?.max(0) * 1_000
            } else {
                s
            };
            start_ms = Some(s);
            end_ms = Some(e);
        }
    }
    let recurrence_id = find("RECURRENCE-ID")
        .map(|p| parse_recurrence_id_line(p, &tzid, registry))
        .transpose()?;
    let organizer = find("ORGANIZER").map(|p| Organizer {
        cal_address: normalize_cal_address(&p.value),
        cn: p.param("CN").map(str::to_owned),
    });
    let comment = find("COMMENT").map(|p| unescape_ics_text(&p.value));
    let mut attendees = Vec::new();
    for prop in props.iter().filter(|p| p.name == "ATTENDEE") {
        let partstat = prop.param("PARTSTAT").map(PartStat::from_ics).transpose()?.unwrap_or_default();
        attendees.push(Attendee {
            cal_address: normalize_cal_address(&prop.value),
            cn: prop.param("CN").map(str::to_owned),
            role: prop.param("ROLE").unwrap_or("REQ-PARTICIPANT").to_ascii_uppercase(),
            partstat,
            rsvp: prop.param("RSVP").is_some_and(|v| v.eq_ignore_ascii_case("TRUE")),
            comment: comment.clone(),
            updated_dtstamp_ms: dtstamp_ms,
        });
    }
    let rrules = props
        .iter()
        .filter(|p| p.name == "RRULE")
        .map(|p| parse_rrule_spec(&p.value))
        .collect::<Result<Vec<_>>>()?;
    let status = match find("STATUS").map(|p| p.value.trim().to_ascii_uppercase()).as_deref() {
        Some("CANCELLED") => Some(InstanceStatus::Cancelled),
        Some("TENTATIVE") => Some(InstanceStatus::Tentative),
        Some("CONFIRMED") => Some(InstanceStatus::Confirmed),
        _ => None,
    };

    Ok(ItipEventPayload {
        uid,
        sequence,
        dtstamp_ms,
        recurrence_id,
        start_ms,
        end_ms,
        all_day,
        start_date,
        end_date,
        tzid,
        summary: find("SUMMARY").map(|p| unescape_ics_text(&p.value)),
        description: find("DESCRIPTION").map(|p| unescape_ics_text(&p.value)),
        location: find("LOCATION").map(|p| unescape_ics_text(&p.value)),
        status,
        organizer,
        attendees,
        rrules,
        comment,
    })
}

pub fn apply_itip_message(
    state: &mut ItipScheduleState,
    msg: &ItipMessage,
) -> Result<Vec<ItipApplyResult>> {
    let mut results = Vec::with_capacity(msg.events.len());
    for ev in &msg.events {
        if ev.uid != state.schedule.uid {
            return Err(Error::conflict("iTIP VEVENT UID mismatch"));
        }
        let res = match msg.method {
            ItipMethod::Publish | ItipMethod::Request => apply_request(state, msg.method, ev),
            ItipMethod::Reply => apply_reply(state, ev)?,
            ItipMethod::Cancel => apply_cancel(state, ev),
            ItipMethod::Add => apply_add(state, ev)?,
            ItipMethod::Refresh => outcome(ItipMethod::Refresh, &ev.uid, ItipDisposition::RefreshRequested, "Refresh requested"),
            ItipMethod::Counter => apply_counter(state, ev)?,
            ItipMethod::DeclineCounter => apply_decline_counter(state, ev)?,
        };
        results.push(res);
    }
    Ok(results)
}

fn outcome(method: ItipMethod, uid: &str, disposition: ItipDisposition, note: impl Into<String>) -> ItipApplyResult {
    ItipApplyResult {
        method,
        uid: uid.to_owned(),
        disposition,
        request_status_code: "2.0;Success",
        summary_note: note.into(),
    }
}

fn apply_request(state: &mut ItipScheduleState, method: ItipMethod, ev: &ItipEventPayload) -> ItipApplyResult {
    if let Some(rec) = &ev.recurrence_id {
        let cur_seq = state.schedule.detached.iter().find(|d| d.recurrence_id.at_ms == rec.at_ms).map_or(state.schedule.sequence, |d| d.sequence);
        if ev.sequence < cur_seq {
            return outcome(method, &ev.uid, ItipDisposition::IgnoredStaleSequence, "Stale instance sequence");
        }
        state.schedule.detached.retain(|d| d.recurrence_id.at_ms != rec.at_ms);
        state.schedule.detached.push(DetachedInstance {
            recurrence_id: rec.clone(),
            status: ev.status.unwrap_or(InstanceStatus::Confirmed),
            override_start_ms: ev.start_ms,
            override_end_ms: ev.end_ms,
            override_start_date: ev.start_date.clone(),
            override_end_date: ev.end_date.clone(),
            summary: ev.summary.clone(),
            description: ev.description.clone(),
            location: ev.location.clone(),
            sequence: ev.sequence,
        });
        let map = state.instance_attendees.entry(rec.at_ms).or_default();
        for att in &ev.attendees {
            map.insert(att.cal_address.clone(), att.clone());
        }
        return outcome(method, &ev.uid, ItipDisposition::Applied, "Updated detached instance");
    }
    if ev.sequence < state.schedule.sequence {
        return outcome(method, &ev.uid, ItipDisposition::IgnoredStaleSequence, "Stale sequence");
    }
    if ev.sequence == state.schedule.sequence && state.last_dtstamp_ms > 0 && ev.dtstamp_ms < state.last_dtstamp_ms {
        return outcome(method, &ev.uid, ItipDisposition::IgnoredStaleDtstamp, "Stale dtstamp");
    }
    let advanced = ev.sequence > state.schedule.sequence;
    state.schedule.sequence = ev.sequence;
    state.last_dtstamp_ms = ev.dtstamp_ms.max(state.last_dtstamp_ms);
    state.series_cancelled = ev.status == Some(InstanceStatus::Cancelled);
    if let Some(s) = ev.start_ms {
        state.schedule.dtstart_ms = s;
        if let Some(e) = ev.end_ms.filter(|&e| e >= s) {
            state.schedule.duration_ms = e - s;
        }
    }
    state.schedule.all_day = ev.all_day;
    if ev.start_date.is_some() {
        state.schedule.start_date = ev.start_date.clone();
    }
    if let Some(s) = &ev.summary {
        state.schedule.summary = s.clone();
    }
    if let Some(d) = &ev.description {
        state.schedule.description = d.clone();
    }
    if ev.location.is_some() {
        state.schedule.location = ev.location.clone();
    }
    if !ev.rrules.is_empty() {
        state.schedule.rrules = ev.rrules.clone();
    }
    if ev.organizer.is_some() {
        state.organizer = ev.organizer.clone();
    }
    if !ev.attendees.is_empty() {
        let mut next = BTreeMap::new();
        for mut att in ev.attendees.clone() {
            if !advanced
                && att.partstat == PartStat::NeedsAction
                && let Some(prev) = state.master_attendees.get(&att.cal_address)
                && prev.updated_dtstamp_ms > att.updated_dtstamp_ms
            {
                att.partstat = prev.partstat;
                att.updated_dtstamp_ms = prev.updated_dtstamp_ms;
            }
            next.insert(att.cal_address.clone(), att);
        }
        state.master_attendees = next;
    }
    outcome(method, &ev.uid, ItipDisposition::Applied, "Applied master schedule")
}

fn apply_reply(state: &mut ItipScheduleState, ev: &ItipEventPayload) -> Result<ItipApplyResult> {
    if ev.attendees.is_empty() {
        return Err(Error::invalid("iTIP REPLY requires ATTENDEE"));
    }
    if ev.sequence > state.schedule.sequence {
        return Err(Error::conflict("iTIP REPLY references future SEQUENCE"));
    }
    let target = match &ev.recurrence_id {
        Some(rec) => state.instance_attendees.entry(rec.at_ms).or_default(),
        None => &mut state.master_attendees,
    };
    let mut updated = false;
    for att in &ev.attendees {
        if target.get(&att.cal_address).is_some_and(|old| ev.dtstamp_ms < old.updated_dtstamp_ms) {
            continue;
        }
        target.insert(att.cal_address.clone(), att.clone());
        updated = true;
    }
    let disp = if updated { ItipDisposition::Applied } else { ItipDisposition::IgnoredStaleDtstamp };
    Ok(outcome(ItipMethod::Reply, &ev.uid, disp, "Processed attendee REPLY"))
}

fn apply_cancel(state: &mut ItipScheduleState, ev: &ItipEventPayload) -> ItipApplyResult {
    if ev.sequence < state.schedule.sequence {
        return outcome(ItipMethod::Cancel, &ev.uid, ItipDisposition::IgnoredStaleSequence, "Stale CANCEL");
    }
    if let Some(rec) = &ev.recurrence_id {
        state.schedule.detached.retain(|d| d.recurrence_id.at_ms != rec.at_ms);
        state.schedule.detached.push(DetachedInstance {
            recurrence_id: rec.clone(),
            status: InstanceStatus::Cancelled,
            override_start_ms: ev.start_ms,
            override_end_ms: ev.end_ms,
            override_start_date: ev.start_date.clone(),
            override_end_date: ev.end_date.clone(),
            summary: ev.summary.clone(),
            description: ev.description.clone(),
            location: ev.location.clone(),
            sequence: ev.sequence,
        });
        return outcome(ItipMethod::Cancel, &ev.uid, ItipDisposition::Applied, "Cancelled instance");
    }
    state.series_cancelled = true;
    state.schedule.sequence = ev.sequence;
    state.last_dtstamp_ms = ev.dtstamp_ms.max(state.last_dtstamp_ms);
    outcome(ItipMethod::Cancel, &ev.uid, ItipDisposition::Applied, "Cancelled series")
}

fn apply_add(state: &mut ItipScheduleState, ev: &ItipEventPayload) -> Result<ItipApplyResult> {
    let s = ev.start_ms.ok_or_else(|| Error::invalid("iTIP ADD requires DTSTART"))?;
    let e = ev.end_ms.unwrap_or(s + state.schedule.duration_ms);
    if e != s + state.schedule.duration_ms {
        state.schedule.rdates.push(RDateEntry::Period { start_ms: s, end_ms: e, tzid: Some(ev.tzid.clone()) });
    } else {
        state.schedule.rdates.push(RDateEntry::Instant { at_ms: s, tzid: Some(ev.tzid.clone()) });
    }
    state.schedule.sequence = state.schedule.sequence.max(ev.sequence);
    Ok(outcome(ItipMethod::Add, &ev.uid, ItipDisposition::Applied, "Added RDATE instance"))
}

fn apply_counter(state: &mut ItipScheduleState, ev: &ItipEventPayload) -> Result<ItipApplyResult> {
    let proposer = ev.attendees.first().ok_or_else(|| Error::invalid("COUNTER requires ATTENDEE"))?;
    let s = ev.start_ms.ok_or_else(|| Error::invalid("COUNTER requires DTSTART"))?;
    let e = ev.end_ms.unwrap_or(s + state.schedule.duration_ms);
    let rec_ms = ev.recurrence_id.as_ref().map(|r| r.at_ms);
    state.counter_proposals.retain(|c| !(c.attendee_address == proposer.cal_address && c.recurrence_id_ms == rec_ms));
    state.counter_proposals.push(CounterProposal {
        attendee_address: proposer.cal_address.clone(),
        recurrence_id_ms: rec_ms,
        proposed_start_ms: s,
        proposed_end_ms: e,
        proposed_location: ev.location.clone(),
        comment: ev.comment.clone(),
        sequence: ev.sequence,
        dtstamp_ms: ev.dtstamp_ms,
        declined: false,
    });
    Ok(outcome(ItipMethod::Counter, &ev.uid, ItipDisposition::CounterRecorded, "Recorded COUNTER"))
}

fn apply_decline_counter(state: &mut ItipScheduleState, ev: &ItipEventPayload) -> Result<ItipApplyResult> {
    let att = ev.attendees.first().ok_or_else(|| Error::invalid("DECLINECOUNTER requires ATTENDEE"))?;
    let rec_ms = ev.recurrence_id.as_ref().map(|r| r.at_ms);
    for cp in &mut state.counter_proposals {
        if cp.attendee_address == att.cal_address && cp.recurrence_id_ms == rec_ms {
            cp.declined = true;
        }
    }
    Ok(outcome(ItipMethod::DeclineCounter, &ev.uid, ItipDisposition::CounterDeclined, "Declined COUNTER"))
}

pub fn build_itip_reply_ics(
    uid: &str,
    sequence: i64,
    dtstamp_ms: i64,
    organizer: Option<&Organizer>,
    attendee_email: &str,
    attendee_cn: Option<&str>,
    partstat: PartStat,
    recurrence_id_ms: Option<i64>,
    comment: Option<&str>,
) -> Result<String> {
    let stamp = time::timestamp(dtstamp_ms)?.strftime("%Y%m%dT%H%M%SZ").to_string();
    let addr = normalize_cal_address(attendee_email);
    let mut out = String::new();
    for hdr in [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//aumnertic//aumn-cal//EN",
        "CALSCALE:GREGORIAN",
        "METHOD:REPLY",
        "BEGIN:VEVENT",
    ] {
        out.push_str(&fold_ics_line(hdr));
    }
    out.push_str(&fold_ics_line(&format!("UID:{}", escape_ics_text(uid))));
    out.push_str(&fold_ics_line(&format!("SEQUENCE:{sequence}")));
    out.push_str(&fold_ics_line(&format!("DTSTAMP:{stamp}")));
    if let Some(rec_ms) = recurrence_id_ms {
        let rec = time::timestamp(rec_ms)?.strftime("%Y%m%dT%H%M%SZ").to_string();
        out.push_str(&fold_ics_line(&format!("RECURRENCE-ID:{rec}")));
    }
    if let Some(org) = organizer {
        let line = match &org.cn {
            Some(cn) => format!("ORGANIZER;CN=\"{}\":{}", escape_ics_text(cn), org.cal_address),
            None => format!("ORGANIZER:{}", org.cal_address),
        };
        out.push_str(&fold_ics_line(&line));
    }
    let att_line = match attendee_cn {
        Some(cn) => format!("ATTENDEE;PARTSTAT={};CN=\"{}\":{addr}", partstat.as_ics(), escape_ics_text(cn)),
        None => format!("ATTENDEE;PARTSTAT={}:{addr}", partstat.as_ics()),
    };
    out.push_str(&fold_ics_line(&att_line));
    if let Some(note) = comment {
        out.push_str(&fold_ics_line(&format!("COMMENT:{}", escape_ics_text(note))));
    }
    out.push_str(&fold_ics_line("REQUEST-STATUS:2.0;Success"));
    out.push_str(&fold_ics_line("END:VEVENT"));
    out.push_str(&fold_ics_line("END:VCALENDAR"));
    Ok(out)
}
