use crate::{
    error::{Error, Result},
    recurrence::{
        Frequency, RRuleSpec, SkipStrategy, UntilBound, Weekday, WeekdayNum,
        parser::{format_rrule_spec, parse_byday_token, parse_ics_date, parse_rrule_spec},
    },
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledScheduleRule {
    pub canonical_rrule: String,
    pub english_summary: String,
    pub chinese_summary: String,
    pub is_finite: bool,
}

pub fn describe_schedule_rule(spec: &RRuleSpec) -> CompiledScheduleRule {
    CompiledScheduleRule {
        canonical_rrule: format_rrule_spec(spec),
        english_summary: describe_rule_en(spec),
        chinese_summary: describe_rule_zh(spec),
        is_finite: spec.count.is_some() || spec.until.is_some(),
    }
}

pub fn describe_rule_en(spec: &RRuleSpec) -> String {
    let mut parts = vec![match (spec.freq, spec.interval) {
        (Frequency::Secondly, 1) => "Every second".to_owned(),
        (Frequency::Secondly, n) => format!("Every {n} seconds"),
        (Frequency::Minutely, 1) => "Every minute".to_owned(),
        (Frequency::Minutely, n) => format!("Every {n} minutes"),
        (Frequency::Hourly, 1) => "Hourly".to_owned(),
        (Frequency::Hourly, n) => format!("Every {n} hours"),
        (Frequency::Daily, 1) => "Daily".to_owned(),
        (Frequency::Daily, n) => format!("Every {n} days"),
        (Frequency::Weekly, 1) => "Weekly".to_owned(),
        (Frequency::Weekly, n) => format!("Every {n} weeks"),
        (Frequency::Monthly, 1) => "Monthly".to_owned(),
        (Frequency::Monthly, n) => format!("Every {n} months"),
        (Frequency::Yearly, 1) => "Yearly".to_owned(),
        (Frequency::Yearly, n) => format!("Every {n} years"),
    }];

    if !spec.by_month.is_empty() {
        let months = spec
            .by_month
            .iter()
            .map(|&m| month_short_en(m))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("in {months}"));
    }
    if !spec.by_month_day.is_empty() {
        let days = spec
            .by_month_day
            .iter()
            .map(|&d| {
                if d == -1 {
                    "the last day".to_owned()
                } else if d < 0 {
                    format!("{} days before month end", d.unsigned_abs())
                } else {
                    format!("day {d}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("on {days}"));
    }
    if !spec.by_day.is_empty() {
        let weekdays_only = spec.by_day.len() == 5
            && [Weekday::Mo, Weekday::Tu, Weekday::We, Weekday::Th, Weekday::Fr]
                .iter()
                .all(|w| spec.by_day.contains(&WeekdayNum::plain(*w)));
        if weekdays_only {
            parts.push("on weekdays".to_owned());
        } else {
            let days = spec
                .by_day
                .iter()
                .map(|wd| match wd.ordinal {
                    None => weekday_en(wd.weekday).to_owned(),
                    Some(-1) => format!("the last {}", weekday_en(wd.weekday)),
                    Some(1) => format!("the 1st {}", weekday_en(wd.weekday)),
                    Some(2) => format!("the 2nd {}", weekday_en(wd.weekday)),
                    Some(3) => format!("the 3rd {}", weekday_en(wd.weekday)),
                    Some(n) if n > 0 => format!("the {n}th {}", weekday_en(wd.weekday)),
                    Some(n) => format!("the {n} {}", weekday_en(wd.weekday)),
                })
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!("on {days}"));
        }
    }
    if let Some(count) = spec.count {
        parts.push(format!("({count} occurrences)"));
    } else if let Some(until) = &spec.until {
        parts.push(format!("until {}", format_until_label(until)));
    }
    parts.join(" ")
}

pub fn describe_rule_zh(spec: &RRuleSpec) -> String {
    let mut out = match (spec.freq, spec.interval) {
        (Frequency::Secondly, 1) => "每秒".to_owned(),
        (Frequency::Secondly, n) => format!("每 {n} 秒"),
        (Frequency::Minutely, 1) => "每分钟".to_owned(),
        (Frequency::Minutely, n) => format!("每 {n} 分钟"),
        (Frequency::Hourly, 1) => "每小时".to_owned(),
        (Frequency::Hourly, n) => format!("每 {n} 小时"),
        (Frequency::Daily, 1) => "每天".to_owned(),
        (Frequency::Daily, n) => format!("每 {n} 天"),
        (Frequency::Weekly, 1) => "每周".to_owned(),
        (Frequency::Weekly, n) => format!("每 {n} 周"),
        (Frequency::Monthly, 1) => "每月".to_owned(),
        (Frequency::Monthly, n) => format!("每 {n} 个月"),
        (Frequency::Yearly, 1) => "每年".to_owned(),
        (Frequency::Yearly, n) => format!("每 {n} 年"),
    };
    if !spec.by_month.is_empty() {
        let m = spec
            .by_month
            .iter()
            .map(|v| format!("{v}月"))
            .collect::<Vec<_>>()
            .join("、");
        out.push_str(&format!(" {m}"));
    }
    if !spec.by_month_day.is_empty() {
        let d = spec
            .by_month_day
            .iter()
            .map(|&v| {
                if v == -1 {
                    "最后一天".to_owned()
                } else if v < 0 {
                    format!("倒数第{}天", v.unsigned_abs())
                } else {
                    format!("{v}日")
                }
            })
            .collect::<Vec<_>>()
            .join("、");
        out.push_str(&format!(" {d}"));
    }
    if !spec.by_day.is_empty() {
        let d = spec
            .by_day
            .iter()
            .map(|wd| match wd.ordinal {
                None => weekday_zh(wd.weekday).to_owned(),
                Some(-1) => format!("最后一个{}", weekday_zh(wd.weekday)),
                Some(n) if n > 0 => format!("第{n}个{}", weekday_zh(wd.weekday)),
                Some(n) => format!("倒数第{}个{}", n.unsigned_abs(), weekday_zh(wd.weekday)),
            })
            .collect::<Vec<_>>()
            .join("、");
        out.push_str(&format!(" {d}"));
    }
    if let Some(count) = spec.count {
        out.push_str(&format!("，共 {count} 次"));
    } else if let Some(until) = &spec.until {
        out.push_str(&format!("，截止 {}", format_until_label(until)));
    }
    out
}

fn weekday_en(w: Weekday) -> &'static str {
    ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][w as usize]
}

fn weekday_zh(w: Weekday) -> &'static str {
    ["周一", "周二", "周三", "周四", "周五", "周六", "周日"][w as usize]
}

fn month_short_en(m: u8) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "?",
    }
}

fn format_until_label(until: &UntilBound) -> String {
    match until {
        UntilBound::CivilDate(d) | UntilBound::Floating(d) => d.clone(),
        UntilBound::UtcMs(ms) => Timestamp::from_millisecond(*ms)
            .map(|t| t.strftime("%Y-%m-%d").to_string())
            .unwrap_or_else(|_| ms.to_string()),
    }
}

/// Compile shorthand schedule DSL expressions (e.g. `"every weekday"`, `"every 2 weeks on tue,thu count 8"`,
/// `"quarterly on day 1 until 2028-12-31"`, `"yearly in feb on day 29 skip backward"`) into a validated [`RRuleSpec`].
pub fn compile_schedule_shorthand(expr: &str) -> Result<RRuleSpec> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err(Error::invalid("empty schedule expression"));
    }
    if trimmed.to_ascii_uppercase().contains("FREQ=") {
        return parse_rrule_spec(trimmed);
    }
    let lowered = trimmed.to_ascii_lowercase();
    let tokens: Vec<&str> = lowered.split_whitespace().collect();
    let mut idx;

    let mut spec = if tokens.starts_with(&["every", "weekday"]) || tokens.first() == Some(&"weekdays")
    {
        idx = if tokens[0] == "weekdays" { 1 } else { 2 };
        let mut s = RRuleSpec::new(Frequency::Weekly);
        s.by_day = [Weekday::Mo, Weekday::Tu, Weekday::We, Weekday::Th, Weekday::Fr]
            .into_iter()
            .map(WeekdayNum::plain)
            .collect();
        s
    } else if tokens.starts_with(&["every", "weekend"]) || tokens.first() == Some(&"weekends") {
        idx = if tokens[0] == "weekends" { 1 } else { 2 };
        let mut s = RRuleSpec::new(Frequency::Weekly);
        s.by_day = vec![WeekdayNum::plain(Weekday::Sa), WeekdayNum::plain(Weekday::Su)];
        s
    } else if tokens.first() == Some(&"quarterly") {
        idx = 1;
        let mut s = RRuleSpec::new(Frequency::Monthly);
        s.interval = 3;
        s
    } else if tokens.first() == Some(&"every") {
        idx = 1;
        if idx >= tokens.len() {
            return Err(Error::invalid("incomplete 'every ...' schedule expression"));
        }
        let (interval, unit_tok) = if let Ok(n) = tokens[idx].parse::<u32>() {
            idx += 1;
            let u = *tokens
                .get(idx)
                .ok_or_else(|| Error::invalid("missing frequency unit after interval"))?;
            idx += 1;
            (n, u)
        } else {
            let u = tokens[idx];
            idx += 1;
            (1, u)
        };
        let mut s = RRuleSpec::new(unit_to_freq(unit_tok)?);
        s.interval = interval;
        s
    } else {
        idx = 1;
        RRuleSpec::new(unit_to_freq(tokens[0])?)
    };

    while idx < tokens.len() {
        match tokens[idx] {
            "on" => {
                idx += 1;
                let target = *tokens
                    .get(idx)
                    .ok_or_else(|| Error::invalid("expected day or weekday after 'on'"))?;
                if target == "day" {
                    idx += 1;
                    let nums = *tokens
                        .get(idx)
                        .ok_or_else(|| Error::invalid("expected month day after 'on day'"))?;
                    for item in nums.split(',') {
                        spec.by_month_day.push(
                            item.parse()
                                .map_err(|_| Error::invalid("invalid month day"))?,
                        );
                    }
                    idx += 1;
                } else {
                    for item in target.split(',') {
                        if let Ok(wd) = Weekday::from_ics(item) {
                            spec.by_day.push(WeekdayNum::plain(wd));
                        } else {
                            spec.by_day.push(parse_byday_token(item)?);
                        }
                    }
                    idx += 1;
                }
            }
            "in" => {
                idx += 1;
                let m_str = *tokens
                    .get(idx)
                    .ok_or_else(|| Error::invalid("expected month after 'in'"))?;
                for item in m_str.split(',') {
                    spec.by_month.push(parse_month_name(item)?);
                }
                idx += 1;
            }
            "count" => {
                idx += 1;
                let c_str = *tokens
                    .get(idx)
                    .ok_or_else(|| Error::invalid("expected integer after 'count'"))?;
                spec.count = Some(c_str.parse().map_err(|_| Error::invalid("invalid count"))?);
                idx += 1;
            }
            "until" => {
                idx += 1;
                let u_str = *tokens
                    .get(idx)
                    .ok_or_else(|| Error::invalid("expected date after 'until'"))?;
                spec.until = Some(UntilBound::CivilDate(parse_ics_date(u_str)?.to_string()));
                idx += 1;
            }
            "skip" => {
                idx += 1;
                let s_str = *tokens
                    .get(idx)
                    .ok_or_else(|| Error::invalid("expected strategy after 'skip'"))?;
                spec.skip = SkipStrategy::from_ics(s_str)?;
                idx += 1;
            }
            other => {
                return Err(Error::invalid(format!(
                    "unrecognized schedule DSL token: {other}"
                )));
            }
        }
    }
    spec.validate()?;
    Ok(spec)
}

fn unit_to_freq(token: &str) -> Result<Frequency> {
    match token {
        "second" | "seconds" | "secondly" => Ok(Frequency::Secondly),
        "minute" | "minutes" | "minutely" => Ok(Frequency::Minutely),
        "hour" | "hours" | "hourly" => Ok(Frequency::Hourly),
        "day" | "days" | "daily" => Ok(Frequency::Daily),
        "week" | "weeks" | "weekly" => Ok(Frequency::Weekly),
        "month" | "months" | "monthly" => Ok(Frequency::Monthly),
        "year" | "years" | "yearly" | "annually" => Ok(Frequency::Yearly),
        other => Err(Error::invalid(format!("unknown recurrence unit: {other}"))),
    }
}

fn parse_month_name(token: &str) -> Result<u8> {
    if let Ok(n) = token.parse::<u8>()
        && (1..=12).contains(&n)
    {
        return Ok(n);
    }
    match token {
        "jan" | "january" => Ok(1),
        "feb" | "february" => Ok(2),
        "mar" | "march" => Ok(3),
        "apr" | "april" => Ok(4),
        "may" => Ok(5),
        "jun" | "june" => Ok(6),
        "jul" | "july" => Ok(7),
        "aug" | "august" => Ok(8),
        "sep" | "sept" | "september" => Ok(9),
        "oct" | "october" => Ok(10),
        "nov" | "november" => Ok(11),
        "dec" | "december" => Ok(12),
        other => Err(Error::invalid(format!("invalid month token: {other}"))),
    }
}
