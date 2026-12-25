use super::expander::expand_local_datetimes;
use super::parser::{ContentLine, escape_ics_text, fold_ics_line, parse_rrule_spec};
use super::types::RRuleSpec;
use crate::{
    error::{Error, Result},
    time,
};
use jiff::{
    Timestamp,
    civil::DateTime,
    tz::{Offset, TimeZone},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapPolicy {
    #[default]
    ShiftForward,
    SnapToTransition,
    Reject,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoldPolicy {
    #[default]
    Earlier,
    Later,
    Reject,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ObservanceKind {
    Standard,
    Daylight,
}

impl ObservanceKind {
    pub fn is_dst(self) -> bool {
        self == Self::Daylight
    }

    pub fn as_ics(self) -> &'static str {
        match self {
            Self::Standard => "STANDARD",
            Self::Daylight => "DAYLIGHT",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservanceRule {
    pub kind: ObservanceKind,
    pub dtstart_local: String,
    pub offset_from_secs: i32,
    pub offset_to_secs: i32,
    pub tzname: Option<String>,
    pub rrule: Option<RRuleSpec>,
    pub rdates_local: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledTransition {
    pub utc_at_ms: i64,
    pub offset_from_secs: i32,
    pub offset_to_secs: i32,
    pub is_dst: bool,
    pub tzname: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VTimezoneDef {
    pub tzid: String,
    pub tzurl: Option<String>,
    pub last_modified_ms: Option<i64>,
    pub observances: Vec<ObservanceRule>,
    pub transitions: Vec<CompiledTransition>,
}

pub fn parse_tz_offset_secs(raw: &str) -> Result<i32> {
    let trimmed = raw.trim();
    let (sign, digits) = if let Some(rest) = trimmed.strip_prefix('-') {
        (-1i32, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (1i32, rest)
    } else {
        return Err(Error::invalid(format!(
            "UTC offset must begin with '+' or '-': {trimmed}"
        )));
    };
    if !matches!(digits.len(), 4 | 6) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::invalid(format!("invalid UTC offset format: {trimmed}")));
    }
    let hours: i32 = digits[0..2]
        .parse()
        .map_err(|_| Error::invalid("invalid offset hours"))?;
    let mins: i32 = digits[2..4]
        .parse()
        .map_err(|_| Error::invalid("invalid offset minutes"))?;
    let secs: i32 = if digits.len() == 6 {
        digits[4..6]
            .parse()
            .map_err(|_| Error::invalid("invalid offset seconds"))?
    } else {
        0
    };
    if hours > 23 || mins > 59 || secs > 59 {
        return Err(Error::invalid(format!(
            "UTC offset component out of bounds: {trimmed}"
        )));
    }
    Ok(sign * (hours * 3_600 + mins * 60 + secs))
}

pub fn format_tz_offset_secs(offset_secs: i32) -> String {
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs = offset_secs.unsigned_abs();
    let hours = abs / 3_600;
    let mins = (abs / 60) % 60;
    let secs = abs % 60;
    if secs == 0 {
        format!("{sign}{hours:02}{mins:02}")
    } else {
        format!("{sign}{hours:02}{mins:02}{secs:02}")
    }
}

fn local_dt_to_utc_ms(dt: DateTime, offset_secs: i32) -> Result<i64> {
    let offset = Offset::from_seconds(offset_secs).map_err(Error::invalid)?;
    let ts = offset.to_timestamp(dt).map_err(Error::invalid)?;
    Ok(ts.as_millisecond())
}

fn utc_ms_to_local_dt(utc_ms: i64, offset_secs: i32) -> Result<DateTime> {
    let ts = Timestamp::from_millisecond(utc_ms).map_err(Error::invalid)?;
    let offset = Offset::from_seconds(offset_secs).map_err(Error::invalid)?;
    Ok(offset.to_datetime(ts))
}

impl VTimezoneDef {
    pub fn compile(
        tzid: String,
        tzurl: Option<String>,
        last_modified_ms: Option<i64>,
        observances: Vec<ObservanceRule>,
        min_year: i16,
        max_year: i16,
    ) -> Result<Self> {
        if tzid.trim().is_empty() {
            return Err(Error::invalid("VTIMEZONE requires nonempty TZID"));
        }
        if observances.is_empty() {
            return Err(Error::invalid(
                "VTIMEZONE requires at least one STANDARD or DAYLIGHT observance",
            ));
        }
        let mut transitions = Vec::<CompiledTransition>::new();
        for obs in &observances {
            let dtstart: DateTime = obs
                .dtstart_local
                .parse()
                .map_err(|_| Error::invalid("invalid VTIMEZONE observance DTSTART"))?;
            let mut local_starts = vec![dtstart];
            if let Some(rule) = &obs.rrule {
                let expanded = expand_local_datetimes(dtstart, rule, min_year, max_year, 2_048)?;
                local_starts.extend(expanded);
            }
            for rdate_str in &obs.rdates_local {
                let rd: DateTime = rdate_str
                    .parse()
                    .map_err(|_| Error::invalid("invalid VTIMEZONE observance RDATE"))?;
                local_starts.push(rd);
            }
            local_starts.sort();
            local_starts.dedup();
            let tzname = obs
                .tzname
                .clone()
                .unwrap_or_else(|| obs.kind.as_ics().to_owned());
            for local_start in local_starts {
                let utc_at_ms = local_dt_to_utc_ms(local_start, obs.offset_from_secs)?;
                transitions.push(CompiledTransition {
                    utc_at_ms,
                    offset_from_secs: obs.offset_from_secs,
                    offset_to_secs: obs.offset_to_secs,
                    is_dst: obs.kind.is_dst(),
                    tzname: tzname.clone(),
                });
            }
        }
        transitions.sort_by_key(|t| (t.utc_at_ms, t.offset_to_secs));
        transitions.dedup_by(|a, b| {
            a.utc_at_ms == b.utc_at_ms && a.offset_to_secs == b.offset_to_secs
        });
        Ok(Self {
            tzid,
            tzurl,
            last_modified_ms,
            observances,
            transitions,
        })
    }

    pub fn offset_at_utc(&self, utc_ms: i64) -> (i32, bool, &str) {
        if self.transitions.is_empty() {
            return (0, false, "UTC");
        }
        match self
            .transitions
            .binary_search_by_key(&utc_ms, |t| t.utc_at_ms)
        {
            Ok(idx) => {
                let tr = &self.transitions[idx];
                (tr.offset_to_secs, tr.is_dst, tr.tzname.as_str())
            }
            Err(0) => {
                let first = &self.transitions[0];
                (first.offset_from_secs, false, first.tzname.as_str())
            }
            Err(idx) => {
                let prev = &self.transitions[idx - 1];
                (prev.offset_to_secs, prev.is_dst, prev.tzname.as_str())
            }
        }
    }

    /// Resolve a civil wall-clock `DateTime` against compiled VTIMEZONE transitions,
    /// handling spring-forward gaps and fall-back folds explicitly.
    pub fn resolve_local(
        &self,
        local: DateTime,
        gap: GapPolicy,
        fold: FoldPolicy,
    ) -> Result<(i64, bool)> {
        if self.transitions.is_empty() {
            return Ok((local_dt_to_utc_ms(local, 0)?, false));
        }
        // Probe candidate offsets active within ±36 hours of an approximate UTC instant.
        let approx_utc = local_dt_to_utc_ms(local, 0)?;
        let window_lo = approx_utc.saturating_sub(36 * 3_600_000);
        let window_hi = approx_utc.saturating_add(36 * 3_600_000);

        let mut candidate_offsets = Vec::<i32>::with_capacity(4);
        let (base_off, _, _) = self.offset_at_utc(approx_utc);
        candidate_offsets.push(base_off);
        for tr in &self.transitions {
            if tr.utc_at_ms >= window_lo && tr.utc_at_ms <= window_hi {
                if !candidate_offsets.contains(&tr.offset_from_secs) {
                    candidate_offsets.push(tr.offset_from_secs);
                }
                if !candidate_offsets.contains(&tr.offset_to_secs) {
                    candidate_offsets.push(tr.offset_to_secs);
                }
            }
        }

        let mut exact_matches = Vec::<i64>::new();
        for offset in candidate_offsets {
            let utc_candidate = local_dt_to_utc_ms(local, offset)?;
            let (active_offset, _, _) = self.offset_at_utc(utc_candidate);
            if active_offset == offset && !exact_matches.contains(&utc_candidate) {
                exact_matches.push(utc_candidate);
            }
        }
        exact_matches.sort_unstable();

        match exact_matches.as_slice() {
            [only] => Ok((*only, false)),
            [earlier, later, ..] => match fold {
                FoldPolicy::Earlier => Ok((*earlier, false)),
                FoldPolicy::Later => Ok((*later, true)),
                FoldPolicy::Reject => Err(Error::invalid(format!(
                    "ambiguous local time {local} during DST fall-back in {}",
                    self.tzid
                ))),
            },
            [] => {
                // Spring-forward gap: locate the transition whose gap swallowed `local`.
                let gap_tr = self.transitions.iter().find(|tr| {
                    if tr.offset_to_secs <= tr.offset_from_secs {
                        return false;
                    }
                    let Ok(before_dt) = utc_ms_to_local_dt(tr.utc_at_ms, tr.offset_from_secs)
                    else {
                        return false;
                    };
                    let Ok(after_dt) = utc_ms_to_local_dt(tr.utc_at_ms, tr.offset_to_secs) else {
                        return false;
                    };
                    local >= before_dt && local < after_dt
                });
                match (gap, gap_tr) {
                    (GapPolicy::Reject, _) => Err(Error::invalid(format!(
                        "nonexistent local time {local} during DST spring-forward in {}",
                        self.tzid
                    ))),
                    (GapPolicy::SnapToTransition, Some(tr)) => Ok((tr.utc_at_ms, true)),
                    (GapPolicy::ShiftForward, Some(tr)) => {
                        // RFC 5545 §3.3.5: interpret nonexistent local time using pre-transition offset,
                        // which advances the instant past the transition by the exact offset into the gap.
                        Ok((local_dt_to_utc_ms(local, tr.offset_from_secs)?, true))
                    }
                    (_, None) => Ok((local_dt_to_utc_ms(local, base_off)?, true)),
                }
            }
        }
    }

    pub fn to_ics_block(&self) -> String {
        let mut out = String::new();
        out.push_str(&fold_ics_line("BEGIN:VTIMEZONE"));
        out.push_str(&fold_ics_line(&format!("TZID:{}", self.tzid)));
        if let Some(url) = &self.tzurl {
            out.push_str(&fold_ics_line(&format!("TZURL:{url}")));
        }
        if let Some(lm) = self.last_modified_ms
            && let Ok(ts) = Timestamp::from_millisecond(lm)
        {
            out.push_str(&fold_ics_line(&format!(
                "LAST-MODIFIED:{}",
                ts.strftime("%Y%m%dT%H%M%SZ")
            )));
        }
        for obs in &self.observances {
            let tag = obs.kind.as_ics();
            out.push_str(&fold_ics_line(&format!("BEGIN:{tag}")));
            if let Ok(dt) = obs.dtstart_local.parse::<DateTime>() {
                out.push_str(&fold_ics_line(&format!(
                    "DTSTART:{}",
                    dt.strftime("%Y%m%dT%H%M%S")
                )));
            }
            out.push_str(&fold_ics_line(&format!(
                "TZOFFSETFROM:{}",
                format_tz_offset_secs(obs.offset_from_secs)
            )));
            out.push_str(&fold_ics_line(&format!(
                "TZOFFSETTO:{}",
                format_tz_offset_secs(obs.offset_to_secs)
            )));
            if let Some(name) = &obs.tzname {
                out.push_str(&fold_ics_line(&format!("TZNAME:{}", escape_ics_text(name))));
            }
            if let Some(rule) = &obs.rrule {
                out.push_str(&fold_ics_line(&format!(
                    "RRULE:{}",
                    super::parser::format_rrule_spec(rule)
                )));
            }
            for rdate in &obs.rdates_local {
                if let Ok(dt) = rdate.parse::<DateTime>() {
                    out.push_str(&fold_ics_line(&format!(
                        "RDATE:{}",
                        dt.strftime("%Y%m%dT%H%M%S")
                    )));
                }
            }
            out.push_str(&fold_ics_line(&format!("END:{tag}")));
        }
        out.push_str(&fold_ics_line("END:VTIMEZONE"));
        out
    }
}

#[derive(Clone, Default)]
pub struct TimezoneRegistry {
    custom: BTreeMap<String, VTimezoneDef>,
    iana_cache: BTreeMap<String, TimeZone>,
}

impl TimezoneRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_vtimezone(&mut self, def: VTimezoneDef) {
        self.custom.insert(def.tzid.clone(), def);
    }

    pub fn custom_zone(&self, tzid: &str) -> Option<&VTimezoneDef> {
        self.custom.get(tzid.trim())
    }

    pub fn ensure_zone(&mut self, tzid: &str) -> Result<()> {
        let trimmed = tzid.trim();
        if self.custom.contains_key(trimmed) || self.iana_cache.contains_key(trimmed) {
            return Ok(());
        }
        let tz = time::zone(trimmed)?;
        self.iana_cache.insert(trimmed.to_owned(), tz);
        Ok(())
    }

    pub fn from_ics_lines(unfolded_lines: &[String]) -> Result<Self> {
        let mut registry = Self::new();
        let mut in_vtz = false;
        let mut current_obs_kind: Option<ObservanceKind> = None;
        let mut tzid: Option<String> = None;
        let mut tzurl: Option<String> = None;
        let mut last_modified_ms: Option<i64> = None;
        let mut observances = Vec::<ObservanceRule>::new();
        let mut obs_props = Vec::<ContentLine>::new();

        for raw in unfolded_lines {
            let cl = ContentLine::parse(raw)?;
            match cl.name.as_str() {
                "BEGIN" => {
                    let comp = cl.value.trim().to_ascii_uppercase();
                    if comp == "VTIMEZONE" {
                        in_vtz = true;
                        tzid = None;
                        tzurl = None;
                        last_modified_ms = None;
                        observances.clear();
                    } else if in_vtz && comp == "STANDARD" {
                        current_obs_kind = Some(ObservanceKind::Standard);
                        obs_props.clear();
                    } else if in_vtz && comp == "DAYLIGHT" {
                        current_obs_kind = Some(ObservanceKind::Daylight);
                        obs_props.clear();
                    }
                }
                "END" => {
                    let comp = cl.value.trim().to_ascii_uppercase();
                    if in_vtz && matches!(comp.as_str(), "STANDARD" | "DAYLIGHT") {
                        let Some(kind) = current_obs_kind.take() else {
                            return Err(Error::invalid("mismatched VTIMEZONE observance END"));
                        };
                        observances.push(parse_observance_block(kind, &obs_props)?);
                        obs_props.clear();
                    } else if in_vtz && comp == "VTIMEZONE" {
                        in_vtz = false;
                        let id = tzid
                            .take()
                            .ok_or_else(|| Error::invalid("VTIMEZONE missing TZID"))?;
                        let compiled = VTimezoneDef::compile(
                            id,
                            tzurl.take(),
                            last_modified_ms.take(),
                            std::mem::take(&mut observances),
                            1970,
                            2100,
                        )?;
                        registry.register_vtimezone(compiled);
                    }
                }
                _ if in_vtz && current_obs_kind.is_some() => {
                    obs_props.push(cl);
                }
                "TZID" if in_vtz => {
                    tzid = Some(cl.value.trim().to_owned());
                }
                "TZURL" if in_vtz => {
                    tzurl = Some(cl.value.trim().to_owned());
                }
                "LAST-MODIFIED" if in_vtz => {
                    if let Some(utc) = cl.value.trim().strip_suffix(['Z', 'z'])
                        && let Ok(dt) = DateTime::strptime("%Y%m%dT%H%M%S", utc)
                        && let Ok(z) = TimeZone::UTC.to_zoned(dt)
                    {
                        last_modified_ms = Some(z.timestamp().as_millisecond());
                    }
                }
                _ => {}
            }
        }
        Ok(registry)
    }

    pub fn resolve_local_ms(&self, tzid: &str, local: DateTime) -> Result<i64> {
        let (ms, _) =
            self.resolve_local_with_policy(tzid, local, GapPolicy::ShiftForward, FoldPolicy::Earlier)?;
        Ok(ms)
    }

    pub fn resolve_local_with_policy(
        &self,
        tzid: &str,
        local: DateTime,
        gap: GapPolicy,
        fold: FoldPolicy,
    ) -> Result<(i64, bool)> {
        let trimmed = tzid.trim();
        if let Some(custom) = self.custom.get(trimmed) {
            return custom.resolve_local(local, gap, fold);
        }
        let zone = self
            .iana_cache
            .get(trimmed)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| time::zone(trimmed))?;
        let ambig = zone.to_ambiguous_zoned(local);
        match ambig.clone().unambiguous() {
            Ok(zoned) => Ok((zoned.timestamp().as_millisecond(), false)),
            Err(_) => {
                let earlier_res = ambig.clone().earlier();
                let later_res = ambig.clone().later();
                if let (Ok(e), Ok(l)) = (&earlier_res, &later_res)
                    && e.offset() != l.offset()
                    && e.datetime() == local
                    && l.datetime() == local
                {
                    return match fold {
                        FoldPolicy::Earlier => Ok((e.timestamp().as_millisecond(), false)),
                        FoldPolicy::Later => Ok((l.timestamp().as_millisecond(), true)),
                        FoldPolicy::Reject => Err(Error::invalid(format!(
                            "ambiguous local time {local} during DST fold in {trimmed}"
                        ))),
                    };
                }
                match gap {
                    GapPolicy::Reject => Err(Error::invalid(format!(
                        "nonexistent local time {local} during DST gap in {trimmed}"
                    ))),
                    GapPolicy::ShiftForward => Ok((ambig.compatible().map_err(Error::invalid)?.timestamp().as_millisecond(), true)),
                    GapPolicy::SnapToTransition => Ok((later_res.map_err(Error::invalid)?.timestamp().as_millisecond(), true)),
                }
            }
        }
    }

    pub fn utc_to_local(&self, tzid: &str, utc_ms: i64) -> Result<(DateTime, i32, bool, String)> {
        let trimmed = tzid.trim();
        if let Some(custom) = self.custom.get(trimmed) {
            let (off, is_dst, name) = custom.offset_at_utc(utc_ms);
            return Ok((utc_ms_to_local_dt(utc_ms, off)?, off, is_dst, name.to_owned()));
        }
        let zone = self
            .iana_cache
            .get(trimmed)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| time::zone(trimmed))?;
        let ts = time::timestamp(utc_ms)?;
        let info = zone.to_offset_info(ts);
        Ok((
            info.offset().to_datetime(ts),
            info.offset().seconds(),
            info.dst().is_dst(),
            info.abbreviation().to_owned(),
        ))
    }

    pub fn export_vtimezone(&self, tzid: &str, from_ms: i64, to_ms: i64) -> Result<String> {
        let trimmed = tzid.trim();
        if let Some(custom) = self.custom.get(trimmed) {
            return Ok(custom.to_ics_block());
        }
        let zone = time::zone(trimmed)?;
        let begin = time::timestamp(from_ms.saturating_sub(366 * time::DAY_MS)).unwrap_or(Timestamp::MIN);
        let end = time::timestamp(to_ms.saturating_add(5 * 366 * time::DAY_MS)).unwrap_or(Timestamp::MAX);
        let initial = zone.to_offset_info(begin);
        let mut previous = initial.offset();
        let mut grouped = BTreeMap::<(bool, i32, i32, String), Vec<String>>::new();
        let fmt_local = |at: Timestamp, off: Offset| off.to_datetime(at).strftime("%Y%m%dT%H%M%S").to_string();
        grouped
            .entry((initial.dst().is_dst(), previous.seconds(), previous.seconds(), initial.abbreviation().to_owned()))
            .or_default()
            .push(fmt_local(begin, previous));

        for tr in zone.following(begin).take_while(|tr| tr.timestamp() <= end) {
            grouped
                .entry((tr.dst().is_dst(), previous.seconds(), tr.offset().seconds(), tr.abbreviation().to_owned()))
                .or_default()
                .push(fmt_local(tr.timestamp(), previous));
            previous = tr.offset();
        }

        let mut out = fold_ics_line("BEGIN:VTIMEZONE");
        out.push_str(&fold_ics_line(&format!("TZID:{trimmed}")));
        for ((dst, from_secs, to_secs, abbrev), starts) in grouped {
            let class = if dst { "DAYLIGHT" } else { "STANDARD" };
            out.push_str(&fold_ics_line(&format!("BEGIN:{class}")));
            out.push_str(&fold_ics_line(&format!("DTSTART:{}", starts[0])));
            out.push_str(&fold_ics_line(&format!("TZOFFSETFROM:{}", format_tz_offset_secs(from_secs))));
            out.push_str(&fold_ics_line(&format!("TZOFFSETTO:{}", format_tz_offset_secs(to_secs))));
            if !abbrev.is_empty() {
                out.push_str(&fold_ics_line(&format!("TZNAME:{}", escape_ics_text(&abbrev))));
            }
            if starts.len() > 1 {
                out.push_str(&fold_ics_line(&format!("RDATE:{}", starts[1..].join(","))));
            }
            out.push_str(&fold_ics_line(&format!("END:{class}")));
        }
        out.push_str(&fold_ics_line("END:VTIMEZONE"));
        Ok(out)
    }
}

fn parse_observance_block(kind: ObservanceKind, props: &[ContentLine]) -> Result<ObservanceRule> {
    let find = |name: &str| props.iter().find(|p| p.name == name);
    let dtstart_raw = find("DTSTART")
        .ok_or_else(|| Error::invalid("VTIMEZONE observance requires DTSTART"))?
        .value
        .trim();
    let dtstart_clean = dtstart_raw.trim_end_matches(['Z', 'z']);
    let dtstart = DateTime::strptime("%Y%m%dT%H%M%S", dtstart_clean).map_err(Error::invalid)?;
    let offset_from_secs = parse_tz_offset_secs(
        &find("TZOFFSETFROM")
            .ok_or_else(|| Error::invalid("VTIMEZONE observance requires TZOFFSETFROM"))?
            .value,
    )?;
    let offset_to_secs = parse_tz_offset_secs(
        &find("TZOFFSETTO")
            .ok_or_else(|| Error::invalid("VTIMEZONE observance requires TZOFFSETTO"))?
            .value,
    )?;
    let tzname = find("TZNAME").map(|p| p.value.trim().to_owned());
    let rrule = props
        .iter()
        .find(|p| p.name == "RRULE")
        .map(|p| parse_rrule_spec(&p.value))
        .transpose()?;
    let mut rdates_local = Vec::new();
    for prop in props.iter().filter(|p| p.name == "RDATE") {
        for item in prop.value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let clean = item.trim_end_matches(['Z', 'z']);
            let dt = DateTime::strptime("%Y%m%dT%H%M%S", clean).map_err(Error::invalid)?;
            rdates_local.push(dt.to_string());
        }
    }
    Ok(ObservanceRule {
        kind,
        dtstart_local: dtstart.to_string(),
        offset_from_secs,
        offset_to_secs,
        tzname,
        rrule,
        rdates_local,
    })
}
