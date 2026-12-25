use crate::error::{Error, Result};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Frequency {
    Secondly,
    Minutely,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl Frequency {
    pub fn as_ics(self) -> &'static str {
        match self {
            Self::Secondly => "SECONDLY",
            Self::Minutely => "MINUTELY",
            Self::Hourly => "HOURLY",
            Self::Daily => "DAILY",
            Self::Weekly => "WEEKLY",
            Self::Monthly => "MONTHLY",
            Self::Yearly => "YEARLY",
        }
    }

    pub fn from_ics(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "SECONDLY" => Ok(Self::Secondly),
            "MINUTELY" => Ok(Self::Minutely),
            "HOURLY" => Ok(Self::Hourly),
            "DAILY" => Ok(Self::Daily),
            "WEEKLY" => Ok(Self::Weekly),
            "MONTHLY" => Ok(Self::Monthly),
            "YEARLY" => Ok(Self::Yearly),
            other => Err(Error::invalid(format!("unsupported RRULE FREQ: {other}"))),
        }
    }
}

impl fmt::Display for Frequency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_ics())
    }
}

#[repr(i16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Weekday {
    Mo = 0,
    Tu = 1,
    We = 2,
    Th = 3,
    Fr = 4,
    Sa = 5,
    Su = 6,
}

impl Weekday {
    pub fn as_ics(self) -> &'static str {
        ["MO", "TU", "WE", "TH", "FR", "SA", "SU"][self as usize]
    }

    pub fn index_monday_zero(self) -> i16 {
        self as i16
    }

    pub fn from_jiff(wd: jiff::civil::Weekday) -> Self {
        match wd {
            jiff::civil::Weekday::Monday => Self::Mo,
            jiff::civil::Weekday::Tuesday => Self::Tu,
            jiff::civil::Weekday::Wednesday => Self::We,
            jiff::civil::Weekday::Thursday => Self::Th,
            jiff::civil::Weekday::Friday => Self::Fr,
            jiff::civil::Weekday::Saturday => Self::Sa,
            jiff::civil::Weekday::Sunday => Self::Su,
        }
    }

    pub fn from_ics(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "MO" | "MON" | "MONDAY" => Ok(Self::Mo),
            "TU" | "TUE" | "TUESDAY" => Ok(Self::Tu),
            "WE" | "WED" | "WEDNESDAY" => Ok(Self::We),
            "TH" | "THU" | "THURSDAY" => Ok(Self::Th),
            "FR" | "FRI" | "FRIDAY" => Ok(Self::Fr),
            "SA" | "SAT" | "SATURDAY" => Ok(Self::Sa),
            "SU" | "SUN" | "SUNDAY" => Ok(Self::Su),
            other => Err(Error::invalid(format!("invalid weekday token: {other}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WeekdayNum {
    pub ordinal: Option<i8>,
    pub weekday: Weekday,
}

impl WeekdayNum {
    pub fn plain(weekday: Weekday) -> Self {
        Self { ordinal: None, weekday }
    }

    pub fn nth(ordinal: i8, weekday: Weekday) -> Result<Self> {
        if ordinal == 0 || !(-53..=53).contains(&ordinal) {
            return Err(Error::invalid("BYDAY ordinal must be between -53..-1 or 1..53"));
        }
        Ok(Self { ordinal: Some(ordinal), weekday })
    }

    pub fn to_ics(self) -> String {
        match self.ordinal {
            Some(n) => format!("{n}{}", self.weekday.as_ics()),
            None => self.weekday.as_ics().to_owned(),
        }
    }
}

/// RFC 7529 `SKIP` strategy for invalid calendar dates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum SkipStrategy {
    #[default]
    Omit,
    Backward,
    Forward,
}

impl SkipStrategy {
    pub fn as_ics(self) -> &'static str {
        match self {
            Self::Omit => "OMIT",
            Self::Backward => "BACKWARD",
            Self::Forward => "FORWARD",
        }
    }

    pub fn from_ics(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "OMIT" => Ok(Self::Omit),
            "BACKWARD" => Ok(Self::Backward),
            "FORWARD" => Ok(Self::Forward),
            other => Err(Error::invalid(format!("invalid RFC 7529 SKIP strategy: {other}"))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum UntilBound {
    UtcMs(i64),
    CivilDate(String),
    Floating(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RRuleSpec {
    pub freq: Frequency,
    pub interval: u32,
    pub count: Option<u32>,
    pub until: Option<UntilBound>,
    pub by_second: Vec<u8>,
    pub by_minute: Vec<u8>,
    pub by_hour: Vec<u8>,
    pub by_day: Vec<WeekdayNum>,
    pub by_month_day: Vec<i8>,
    pub by_year_day: Vec<i16>,
    pub by_week_no: Vec<i8>,
    pub by_month: Vec<u8>,
    pub by_set_pos: Vec<i16>,
    pub wkst: Weekday,
    pub rscale: Option<String>,
    pub skip: SkipStrategy,
}

impl RRuleSpec {
    pub fn new(freq: Frequency) -> Self {
        Self {
            freq,
            interval: 1,
            count: None,
            until: None,
            by_second: Vec::new(),
            by_minute: Vec::new(),
            by_hour: Vec::new(),
            by_day: Vec::new(),
            by_month_day: Vec::new(),
            by_year_day: Vec::new(),
            by_week_no: Vec::new(),
            by_month: Vec::new(),
            by_set_pos: Vec::new(),
            wkst: Weekday::Mo,
            rscale: None,
            skip: SkipStrategy::Omit,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.interval == 0 || self.interval > 10_000 {
            return Err(Error::invalid("RRULE INTERVAL must be in 1..=10000"));
        }
        if self.count.is_some() && self.until.is_some() {
            return Err(Error::invalid(
                "RFC 5545 forbids specifying both COUNT and UNTIL in RRULE",
            ));
        }
        if self.count == Some(0) {
            return Err(Error::invalid("RRULE COUNT must be positive"));
        }
        if self.by_second.iter().any(|&s| s > 60) {
            return Err(Error::invalid("BYSECOND values must be in 0..=60"));
        }
        if self.by_minute.iter().any(|&m| m > 59) {
            return Err(Error::invalid("BYMINUTE values must be in 0..=59"));
        }
        if self.by_hour.iter().any(|&h| h > 23) {
            return Err(Error::invalid("BYHOUR values must be in 0..=23"));
        }
        if self
            .by_month_day
            .iter()
            .any(|&d| d == 0 || !(-31..=31).contains(&d))
        {
            return Err(Error::invalid("BYMONTHDAY values must be in -31..-1 or 1..31"));
        }
        if self.freq == Frequency::Weekly && !self.by_month_day.is_empty() {
            return Err(Error::invalid(
                "RFC 5545 forbids BYMONTHDAY when FREQ=WEEKLY",
            ));
        }
        if self
            .by_year_day
            .iter()
            .any(|&d| d == 0 || !(-366..=366).contains(&d))
        {
            return Err(Error::invalid(
                "BYYEARDAY values must be in -366..-1 or 1..366",
            ));
        }
        if matches!(
            self.freq,
            Frequency::Daily | Frequency::Weekly | Frequency::Monthly
        ) && !self.by_year_day.is_empty()
        {
            return Err(Error::invalid(
                "RFC 5545 forbids BYYEARDAY with DAILY, WEEKLY, or MONTHLY frequency",
            ));
        }
        if self
            .by_week_no
            .iter()
            .any(|&w| w == 0 || !(-53..=53).contains(&w))
        {
            return Err(Error::invalid("BYWEEKNO values must be in -53..-1 or 1..53"));
        }
        if self.freq != Frequency::Yearly && !self.by_week_no.is_empty() {
            return Err(Error::invalid(
                "RFC 5545 restricts BYWEEKNO to FREQ=YEARLY",
            ));
        }
        if self.by_month.iter().any(|&m| !(1..=12).contains(&m)) {
            return Err(Error::invalid("BYMONTH values must be in 1..=12"));
        }
        if self
            .by_set_pos
            .iter()
            .any(|&p| p == 0 || !(-366..=366).contains(&p))
        {
            return Err(Error::invalid(
                "BYSETPOS values must be in -366..-1 or 1..366",
            ));
        }
        if !self.by_set_pos.is_empty()
            && self.by_second.is_empty()
            && self.by_minute.is_empty()
            && self.by_hour.is_empty()
            && self.by_day.is_empty()
            && self.by_month_day.is_empty()
            && self.by_year_day.is_empty()
            && self.by_week_no.is_empty()
            && self.by_month.is_empty()
        {
            return Err(Error::invalid(
                "RFC 5545 requires BYSETPOS to be paired with another BYxxx rule part",
            ));
        }
        for wd in &self.by_day {
            if let Some(ord) = wd.ordinal {
                if ord == 0 || !(-53..=53).contains(&ord) {
                    return Err(Error::invalid("BYDAY ordinal out of bounds"));
                }
                if !matches!(self.freq, Frequency::Monthly | Frequency::Yearly) {
                    return Err(Error::invalid(
                        "RFC 5545 allows numeric BYDAY ordinals only for MONTHLY or YEARLY rules",
                    ));
                }
                if self.freq == Frequency::Yearly && !self.by_week_no.is_empty() {
                    return Err(Error::invalid(
                        "RFC 5545 forbids numeric BYDAY ordinals when BYWEEKNO is specified",
                    ));
                }
            }
        }
        if let Some(scale) = &self.rscale
            && !scale.eq_ignore_ascii_case("GREGORIAN")
        {
            return Err(Error::invalid(format!(
                "unsupported RSCALE calendar system: {scale}"
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RDateEntry {
    Instant {
        at_ms: i64,
        tzid: Option<String>,
    },
    CivilDate {
        date: String,
    },
    Period {
        start_ms: i64,
        end_ms: i64,
        tzid: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExDateEntry {
    Instant {
        at_ms: i64,
        tzid: Option<String>,
    },
    CivilDate {
        date: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecurrenceRange {
    #[default]
    Single,
    ThisAndFuture,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecurrenceId {
    pub at_ms: i64,
    pub civil_date: Option<String>,
    pub tzid: Option<String>,
    pub range: RecurrenceRange,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceStatus {
    #[default]
    Confirmed,
    Tentative,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachedInstance {
    pub recurrence_id: RecurrenceId,
    pub status: InstanceStatus,
    pub override_start_ms: Option<i64>,
    pub override_end_ms: Option<i64>,
    pub override_start_date: Option<String>,
    pub override_end_date: Option<String>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub sequence: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecurrenceSchedule {
    pub uid: String,
    pub dtstart_ms: i64,
    pub duration_ms: i64,
    pub all_day: bool,
    pub start_date: Option<String>,
    pub duration_days: i64,
    pub tzid: String,
    pub summary: String,
    pub description: String,
    pub location: Option<String>,
    pub sequence: i64,
    pub rrules: Vec<RRuleSpec>,
    pub exrules: Vec<RRuleSpec>,
    pub rdates: Vec<RDateEntry>,
    pub exdates: Vec<ExDateEntry>,
    pub detached: Vec<DetachedInstance>,
}

impl RecurrenceSchedule {
    pub fn timed(uid: impl Into<String>, dtstart_ms: i64, duration_ms: i64, tzid: impl Into<String>) -> Self {
        Self {
            uid: uid.into(),
            dtstart_ms,
            duration_ms: duration_ms.max(0),
            all_day: false,
            start_date: None,
            duration_days: 0,
            tzid: tzid.into(),
            summary: String::new(),
            description: String::new(),
            location: None,
            sequence: 0,
            rrules: Vec::new(),
            exrules: Vec::new(),
            rdates: Vec::new(),
            exdates: Vec::new(),
            detached: Vec::new(),
        }
    }

    pub fn all_day_series(
        uid: impl Into<String>,
        start_date: Date,
        duration_days: i64,
        dtstart_ms: i64,
        tzid: impl Into<String>,
    ) -> Self {
        Self {
            uid: uid.into(),
            dtstart_ms,
            duration_ms: duration_days.max(1) * 86_400_000,
            all_day: true,
            start_date: Some(start_date.to_string()),
            duration_days: duration_days.max(1),
            tzid: tzid.into(),
            summary: String::new(),
            description: String::new(),
            location: None,
            sequence: 0,
            rrules: Vec::new(),
            exrules: Vec::new(),
            rdates: Vec::new(),
            exdates: Vec::new(),
            detached: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OccurrenceOrigin {
    DtStart,
    RRule,
    RDate,
    DetachedOverride,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpandedOccurrence {
    pub occurrence_key: String,
    pub uid: String,
    pub recurrence_id_ms: i64,
    pub start_at_ms: i64,
    pub end_at_ms: i64,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub status: InstanceStatus,
    pub origin: OccurrenceOrigin,
    pub is_modified: bool,
    pub dst_adjusted: bool,
    pub summary: String,
    pub description: String,
    pub location: Option<String>,
    pub sequence: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ExpansionLimits {
    pub max_instances: usize,
    pub max_iterations: usize,
    pub include_cancelled_overrides: bool,
}

impl Default for ExpansionLimits {
    fn default() -> Self {
        Self {
            max_instances: 5_000,
            max_iterations: 100_000,
            include_cancelled_overrides: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExpansionReport {
    pub occurrences: Vec<ExpandedOccurrence>,
    pub evaluated_candidates: usize,
    pub excluded_count: usize,
    pub overridden_count: usize,
    pub fast_forwarded_periods: usize,
    pub truncated: bool,
}
