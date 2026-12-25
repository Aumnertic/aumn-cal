use super::types::{
    ExpansionLimits, Frequency, RRuleSpec, SkipStrategy, UntilBound, Weekday, WeekdayNum,
};
use super::vtimezone::{FoldPolicy, GapPolicy, TimezoneRegistry};
use crate::error::{Error, Result};
use jiff::civil::{Date, DateTime, Time};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CandidateInstant {
    pub local: DateTime,
    pub start_ms: i64,
    pub dst_adjusted: bool,
}

#[derive(Clone, Debug)]
pub struct RuleExpansionOutcome {
    pub candidates: Vec<CandidateInstant>,
    pub evaluated_periods: usize,
    pub fast_forwarded_periods: usize,
    pub truncated: bool,
}

pub fn is_leap_year(year: i16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

pub fn days_in_month(year: i16, month: i8) -> i8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 30,
    }
}

pub fn days_in_year(year: i16) -> i16 {
    if is_leap_year(year) { 366 } else { 365 }
}

/// Resolve `(year, month, day)` respecting RFC 7529 `SKIP` when `day` exceeds `days_in_month`.
pub fn resolve_month_day_with_skip(
    year: i16,
    month: i8,
    day: i8,
    skip: SkipStrategy,
) -> Option<Date> {
    if !(1..=12).contains(&month) || day == 0 {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day < 0 {
        let target = max_day + 1 + day;
        if (1..=max_day).contains(&target) {
            return Date::new(year, month, target).ok();
        }
        return None;
    }
    if day <= max_day {
        return Date::new(year, month, day).ok();
    }
    match skip {
        SkipStrategy::Omit => None,
        SkipStrategy::Backward => Date::new(year, month, max_day).ok(),
        SkipStrategy::Forward => {
            let last = Date::new(year, month, max_day).ok()?;
            last.tomorrow().ok()
        }
    }
}

/// Compute all dates in `year` belonging to `week_no` according to RFC 5545 `WKST`
/// (a week belongs to the year containing at least 4 of its 7 days).
pub fn dates_in_year_week(year: i16, week_no: i8, wkst: Weekday) -> Vec<Date> {
    if week_no == 0 || !(-53..=53).contains(&week_no) {
        return Vec::new();
    }
    let Some(week1_start) = first_week_start_of_year(year, wkst) else {
        return Vec::new();
    };
    let Some(next_year_week1_start) = first_week_start_of_year(year + 1, wkst) else {
        return Vec::new();
    };
    let total_days = week1_start
        .until((jiff::Unit::Day, next_year_week1_start))
        .map(|sp| sp.get_days())
        .unwrap_or(364);
    let total_weeks = (total_days / 7) as i8;
    let resolved_week = if week_no > 0 {
        if week_no > total_weeks {
            return Vec::new();
        }
        week_no
    } else {
        let target = total_weeks + 1 + week_no;
        if target < 1 {
            return Vec::new();
        }
        target
    };
    let offset_days = i64::from(resolved_week - 1) * 7;
    let Some(start) = week1_start
        .checked_add(jiff::Span::new().days(offset_days))
        .ok()
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(7);
    for d in 0..7i64 {
        if let Ok(dt) = start.checked_add(jiff::Span::new().days(d))
            && dt.year() == year
        {
            out.push(dt);
        }
    }
    out
}

fn first_week_start_of_year(year: i16, wkst: Weekday) -> Option<Date> {
    let jan4 = Date::new(year, 1, 4).ok()?;
    let jan4_wd = Weekday::from_jiff(jan4.weekday());
    let back = (jan4_wd.index_monday_zero() - wkst.index_monday_zero()).rem_euclid(7);
    jan4.checked_sub(jiff::Span::new().days(i64::from(back))).ok()
}

fn expand_weekdays_in_range(start: Date, end_inclusive: Date, spec: &[WeekdayNum]) -> Vec<Date> {
    let mut all_days = Vec::new();
    let mut cur = start;
    while cur <= end_inclusive {
        all_days.push(cur);
        match cur.tomorrow() {
            Ok(next) if next > cur => cur = next,
            _ => break,
        }
    }
    let mut selected = Vec::new();
    for item in spec {
        let matching: Vec<Date> = all_days
            .iter()
            .copied()
            .filter(|d| Weekday::from_jiff(d.weekday()) == item.weekday)
            .collect();
        match item.ordinal {
            None => selected.extend(matching),
            Some(ord) if ord > 0 => {
                if let Some(&d) = matching.get((ord as usize) - 1) {
                    selected.push(d);
                }
            }
            Some(ord) => {
                let rev_idx = ord.unsigned_abs() as usize;
                if rev_idx > 0 && rev_idx <= matching.len() {
                    selected.push(matching[matching.len() - rev_idx]);
                }
            }
        }
    }
    selected.sort();
    selected.dedup();
    selected
}

/// Expand local `DateTime` occurrences for `VTIMEZONE` observance compilation across `[min_year, max_year]`.
pub fn expand_local_datetimes(
    dtstart: DateTime,
    rule: &RRuleSpec,
    min_year: i16,
    max_year: i16,
    max_results: usize,
) -> Result<Vec<DateTime>> {
    rule.validate()?;
    let until_local = match &rule.until {
        Some(UntilBound::UtcMs(ms)) => {
            let ts = jiff::Timestamp::from_millisecond(*ms).map_err(Error::invalid)?;
            Some(jiff::tz::Offset::UTC.to_datetime(ts))
        }
        Some(UntilBound::CivilDate(d)) => {
            let date: Date = d.parse().map_err(Error::invalid)?;
            Some(date.at(23, 59, 59, 0))
        }
        Some(UntilBound::Floating(dt)) => Some(dt.parse().map_err(Error::invalid)?),
        None => None,
    };

    let mut results = Vec::new();
    let mut total_emitted = 0u32;
    let mut period_idx = 0u32;

    loop {
        if results.len() >= max_results || period_idx > 10_000 {
            break;
        }
        if let Some(max_count) = rule.count
            && total_emitted >= max_count
        {
            break;
        }
        let Some(period_candidates) = generate_period_candidates(dtstart, rule, period_idx) else {
            break;
        };
        period_idx += 1;
        if let Some(&first_in_period) = period_candidates.first()
            && first_in_period.year() > max_year
        {
            break;
        }

        let mut hit_until = false;
        for cand in period_candidates {
            if cand < dtstart {
                continue;
            }
            if let Some(until) = until_local
                && cand > until
            {
                hit_until = true;
                break;
            }
            total_emitted += 1;
            if cand.year() >= min_year && cand.year() <= max_year {
                results.push(cand);
                if results.len() >= max_results {
                    break;
                }
            }
            if let Some(max_count) = rule.count
                && total_emitted >= max_count
            {
                break;
            }
        }
        if hit_until {
            break;
        }
        // Guard if period yielded empty candidates after passing max_year.
        if approx_period_year(dtstart, rule, period_idx) > max_year + 1 {
            break;
        }
    }

    Ok(results)
}

fn approx_period_year(dtstart: DateTime, rule: &RRuleSpec, period_idx: u32) -> i16 {
    let steps = i64::from(period_idx) * i64::from(rule.interval);
    let add_years = match rule.freq {
        Frequency::Yearly => steps,
        Frequency::Monthly => steps / 12,
        Frequency::Weekly => (steps * 7) / 365,
        Frequency::Daily => steps / 365,
        Frequency::Hourly => steps / (365 * 24),
        Frequency::Minutely => steps / (365 * 24 * 60),
        Frequency::Secondly => steps / (365 * 24 * 3_600),
    };
    dtstart.year().saturating_add(add_years.clamp(-10_000, 10_000) as i16)
}

/// Expand a single `RRuleSpec` in `tzid` within `[window_from_ms, window_to_ms)` (accounting for
/// `duration_ms` so occurrences starting before `window_from_ms` that still overlap the window are kept).
pub fn expand_rrule_in_window(
    dtstart_ms: i64,
    all_day_start: Option<Date>,
    duration_ms: i64,
    tzid: &str,
    rule: &RRuleSpec,
    registry: &TimezoneRegistry,
    window_from_ms: i64,
    window_to_ms: i64,
    limits: ExpansionLimits,
) -> Result<RuleExpansionOutcome> {
    rule.validate()?;
    let dtstart_local = if let Some(d) = all_day_start {
        d.at(0, 0, 0, 0)
    } else {
        let (dt, _, _, _) = registry.utc_to_local(tzid, dtstart_ms)?;
        dt
    };

    let until_ms = match &rule.until {
        Some(UntilBound::UtcMs(ms)) => Some(*ms),
        Some(UntilBound::CivilDate(d)) => {
            let date: Date = d.parse().map_err(Error::invalid)?;
            Some(registry.resolve_local_ms(tzid, date.at(23, 59, 59, 0))? + 999)
        }
        Some(UntilBound::Floating(dt_str)) => {
            let dt: DateTime = dt_str.parse().map_err(Error::invalid)?;
            Some(registry.resolve_local_ms(tzid, dt)?)
        }
        None => None,
    };

    if let Some(u_ms) = until_ms
        && u_ms.saturating_add(duration_ms.max(86_400_000)) < window_from_ms
    {
        return Ok(RuleExpansionOutcome {
            candidates: Vec::new(),
            evaluated_periods: 0,
            fast_forwarded_periods: 0,
            truncated: false,
        });
    }

    let earliest_needed_start = window_from_ms
        .saturating_sub(duration_ms.max(0))
        .saturating_sub(2 * 86_400_000);

    // Safe O(1) period jump when COUNT is not specified and DTSTART is far in the past.
    let start_period_idx = if rule.count.is_none() && dtstart_ms < earliest_needed_start {
        compute_fast_forward_periods(dtstart_ms, earliest_needed_start, rule)
    } else {
        0
    };

    let mut candidates = Vec::new();
    let mut emitted_count = 0u32;
    let mut period_idx = start_period_idx;
    let mut evaluated_periods = 0usize;
    let mut truncated = false;

    while evaluated_periods < limits.max_iterations {
        if let Some(max_c) = rule.count
            && emitted_count >= max_c
        {
            break;
        }
        let Some(local_list) = generate_period_candidates(dtstart_local, rule, period_idx) else {
            break;
        };
        period_idx = period_idx.saturating_add(1);
        evaluated_periods += 1;

        let mut past_window = false;
        let mut hit_until = false;

        for local_dt in local_list {
            if local_dt < dtstart_local {
                continue;
            }
            let (cand_ms, dst_adjusted) = registry.resolve_local_with_policy(
                tzid,
                local_dt,
                GapPolicy::ShiftForward,
                FoldPolicy::Earlier,
            )?;
            if cand_ms < dtstart_ms && all_day_start.is_none() {
                continue;
            }
            if let Some(u_ms) = until_ms
                && cand_ms > u_ms
            {
                hit_until = true;
                break;
            }
            emitted_count = emitted_count.saturating_add(1);
            if cand_ms >= window_to_ms {
                past_window = true;
            } else {
                let end_ms = cand_ms.saturating_add(duration_ms);
                let overlaps = cand_ms < window_to_ms && (end_ms > window_from_ms || cand_ms >= window_from_ms);
                if overlaps {
                    if candidates.len() >= limits.max_instances {
                        truncated = true;
                        break;
                    }
                    candidates.push(CandidateInstant {
                        local: local_dt,
                        start_ms: cand_ms,
                        dst_adjusted,
                    });
                }
            }
            if let Some(max_c) = rule.count
                && emitted_count >= max_c
            {
                break;
            }
        }

        if truncated || hit_until || past_window {
            break;
        }
        if period_anchor_exceeds_window(dtstart_local, rule, period_idx, tzid, registry, window_to_ms)
        {
            break;
        }
    }

    if evaluated_periods >= limits.max_iterations {
        truncated = true;
    }

    Ok(RuleExpansionOutcome {
        candidates,
        evaluated_periods,
        fast_forwarded_periods: start_period_idx as usize,
        truncated,
    })
}

fn compute_fast_forward_periods(dtstart_ms: i64, target_ms: i64, rule: &RRuleSpec) -> u32 {
    let delta_ms = target_ms.saturating_sub(dtstart_ms);
    if delta_ms <= 0 {
        return 0;
    }
    // Conservative upper-bound duration of one interval period so we never overshoot target_ms.
    let max_unit_ms: i64 = match rule.freq {
        Frequency::Yearly => 367 * 86_400_000,
        Frequency::Monthly => 32 * 86_400_000,
        Frequency::Weekly => 8 * 86_400_000,
        Frequency::Daily => 25 * 3_600_000,
        Frequency::Hourly => 3_600_000,
        Frequency::Minutely => 60_000,
        Frequency::Secondly => 1_000,
    };
    let period_span_ms = max_unit_ms.saturating_mul(i64::from(rule.interval));
    if period_span_ms <= 0 {
        return 0;
    }
    let jumps = (delta_ms / period_span_ms).saturating_sub(2).max(0);
    u32::try_from(jumps).unwrap_or(u32::MAX / 2)
}

fn period_anchor_exceeds_window(
    dtstart: DateTime,
    rule: &RRuleSpec,
    period_idx: u32,
    tzid: &str,
    registry: &TimezoneRegistry,
    window_to_ms: i64,
) -> bool {
    let Some(anchor) = advance_period_anchor(dtstart, rule, period_idx) else {
        return true;
    };
    // Subtract 14 days safety margin for BYWEEKNO / WKST cross-boundary weeks.
    let Ok(safe_date) = anchor.date().checked_sub(jiff::Span::new().days(14)) else {
        return true;
    };
    registry
        .resolve_local_ms(tzid, safe_date.at(0, 0, 0, 0))
        .is_ok_and(|ms| ms > window_to_ms)
}

fn advance_period_anchor(dtstart: DateTime, rule: &RRuleSpec, period_idx: u32) -> Option<DateTime> {
    let steps = i64::from(period_idx).checked_mul(i64::from(rule.interval))?;
    if steps == 0 {
        return Some(dtstart);
    }
    let base_date = dtstart.date();
    let base_time = dtstart.time();
    match rule.freq {
        Frequency::Yearly => {
            let year = i64::from(base_date.year()).checked_add(steps)?;
            if !(1..=9998).contains(&year) {
                return None;
            }
            let d = Date::new(year as i16, 1, 1).ok()?;
            Some(d.to_datetime(base_time))
        }
        Frequency::Monthly => {
            let total_months = (i64::from(base_date.year()) * 12 + i64::from(base_date.month() - 1))
                .checked_add(steps)?;
            let year = total_months.div_euclid(12);
            let month = (total_months.rem_euclid(12) + 1) as i8;
            if !(1..=9998).contains(&year) {
                return None;
            }
            let d = Date::new(year as i16, month, 1).ok()?;
            Some(d.to_datetime(base_time))
        }
        Frequency::Weekly => {
            let d = base_date
                .checked_add(jiff::Span::new().days(steps.checked_mul(7)?))
                .ok()?;
            Some(d.to_datetime(base_time))
        }
        Frequency::Daily => {
            let d = base_date.checked_add(jiff::Span::new().days(steps)).ok()?;
            Some(d.to_datetime(base_time))
        }
        Frequency::Hourly => add_civil_seconds(dtstart, steps.checked_mul(3_600)?),
        Frequency::Minutely => add_civil_seconds(dtstart, steps.checked_mul(60)?),
        Frequency::Secondly => add_civil_seconds(dtstart, steps),
    }
}

fn add_civil_seconds(dt: DateTime, delta_secs: i64) -> Option<DateTime> {
    let cur_sec_of_day = i64::from(dt.hour()) * 3_600
        + i64::from(dt.minute()) * 60
        + i64::from(dt.second());
    let total = cur_sec_of_day.checked_add(delta_secs)?;
    let day_shift = total.div_euclid(86_400);
    let rem_secs = total.rem_euclid(86_400);
    let new_date = dt.date().checked_add(jiff::Span::new().days(day_shift)).ok()?;
    let h = (rem_secs / 3_600) as i8;
    let m = ((rem_secs / 60) % 60) as i8;
    let s = (rem_secs % 60) as i8;
    let new_time = Time::new(h, m, s, dt.subsec_nanosecond()).ok()?;
    Some(new_date.to_datetime(new_time))
}

/// Generate sorted civil `DateTime` candidates for one recurrence interval period according
/// to the RFC 5545 §3.3.10 BYxxx Expand/Limit matrix and `BYSETPOS`.
pub fn generate_period_candidates(
    dtstart: DateTime,
    rule: &RRuleSpec,
    period_idx: u32,
) -> Option<Vec<DateTime>> {
    let anchor = advance_period_anchor(dtstart, rule, period_idx)?;
    let base_date = dtstart.date();
    let dates = match rule.freq {
        Frequency::Yearly => generate_yearly_dates(anchor.year(), base_date, rule),
        Frequency::Monthly => generate_monthly_dates(anchor.year(), anchor.month(), base_date, rule),
        Frequency::Weekly => generate_weekly_dates(anchor.date(), rule),
        Frequency::Daily => generate_daily_dates(anchor.date(), rule),
        Frequency::Hourly | Frequency::Minutely | Frequency::Secondly => {
            if filter_subdaily_date(anchor.date(), rule) {
                vec![anchor.date()]
            } else {
                Vec::new()
            }
        }
    };

    if dates.is_empty() {
        return Some(Vec::new());
    }

    let expand_hours = matches!(
        rule.freq,
        Frequency::Yearly | Frequency::Monthly | Frequency::Weekly | Frequency::Daily
    );
    let expand_minutes = expand_hours || rule.freq == Frequency::Hourly;
    let expand_seconds = rule.freq != Frequency::Secondly;

    let hours = select_clock_axis(expand_hours, &rule.by_hour, dtstart.hour(), anchor.hour(), 23)?;
    let minutes = select_clock_axis(expand_minutes, &rule.by_minute, dtstart.minute(), anchor.minute(), 59)?;
    let seconds = select_clock_axis(expand_seconds, &rule.by_second, dtstart.second(), anchor.second(), 59)?;

    let mut datetimes = Vec::with_capacity(dates.len() * hours.len() * minutes.len() * seconds.len());
    for d in dates {
        for &h in &hours {
            for &m in &minutes {
                for &s in &seconds {
                    if let Ok(t) = Time::new(h, m, s, 0) {
                        datetimes.push(d.to_datetime(t));
                    }
                }
            }
        }
    }
    datetimes.sort();
    datetimes.dedup();
    if !rule.by_set_pos.is_empty() {
        datetimes = apply_bysetpos(&datetimes, &rule.by_set_pos);
    }
    Some(datetimes)
}

fn select_clock_axis(expand: bool, by_list: &[u8], dtstart_val: i8, anchor_val: i8, cap: u8) -> Option<Vec<i8>> {
    if expand {
        if by_list.is_empty() {
            Some(vec![dtstart_val.min(cap as i8)])
        } else {
            Some(by_list.iter().map(|&v| v.min(cap) as i8).collect())
        }
    } else if by_list.is_empty() || by_list.contains(&(anchor_val as u8)) {
        Some(vec![anchor_val.min(cap as i8)])
    } else {
        None
    }
}

fn generate_yearly_dates(year: i16, dtstart_date: Date, rule: &RRuleSpec) -> Vec<Date> {
    let has_bymonth = !rule.by_month.is_empty();
    let has_byweekno = !rule.by_week_no.is_empty();
    let has_byyearday = !rule.by_year_day.is_empty();
    let has_bymonthday = !rule.by_month_day.is_empty();
    let has_byday = !rule.by_day.is_empty();

    let mut dates = Vec::<Date>::new();

    if has_byyearday {
        let total = days_in_year(year);
        let Some(jan1) = Date::new(year, 1, 1).ok() else {
            return Vec::new();
        };
        for &yd in &rule.by_year_day {
            let resolved = if yd > 0 { yd } else { total + 1 + yd };
            if (1..=total).contains(&resolved)
                && let Ok(d) = jan1.checked_add(jiff::Span::new().days(i64::from(resolved - 1)))
            {
                dates.push(d);
            }
        }
        if has_bymonth {
            dates.retain(|d| rule.by_month.contains(&(d.month() as u8)));
        }
        if has_byweekno {
            let valid_week_days: Vec<Date> = rule
                .by_week_no
                .iter()
                .flat_map(|&w| dates_in_year_week(year, w, rule.wkst))
                .collect();
            dates.retain(|d| valid_week_days.contains(d));
        }
        if has_bymonthday {
            dates.retain(|d| matches_bymonthday(*d, &rule.by_month_day));
        }
        if has_byday {
            dates = filter_or_ordinal_byday_yearly(year, dates, rule);
        }
    } else if has_byweekno {
        for &wn in &rule.by_week_no {
            dates.extend(dates_in_year_week(year, wn, rule.wkst));
        }
        if has_bymonth {
            dates.retain(|d| rule.by_month.contains(&(d.month() as u8)));
        }
        if has_bymonthday {
            dates.retain(|d| matches_bymonthday(*d, &rule.by_month_day));
        }
        if has_byday {
            dates.retain(|d| {
                let wd = Weekday::from_jiff(d.weekday());
                rule.by_day.iter().any(|b| b.weekday == wd)
            });
        }
    } else {
        let months: Vec<i8> = if has_bymonth {
            rule.by_month.iter().map(|&m| m as i8).collect()
        } else if has_bymonthday || has_byday {
            if has_bymonthday && !has_byday {
                vec![dtstart_date.month()]
            } else {
                (1..=12).collect()
            }
        } else {
            vec![dtstart_date.month()]
        };

        if has_bymonthday {
            for m in months {
                for &md in &rule.by_month_day {
                    if let Some(d) = resolve_month_day_with_skip(year, m, md, rule.skip) {
                        dates.push(d);
                    }
                }
            }
            if has_byday {
                dates.retain(|d| {
                    let wd = Weekday::from_jiff(d.weekday());
                    rule.by_day.iter().any(|b| b.weekday == wd)
                });
            }
        } else if has_byday {
            if has_bymonth {
                for m in months {
                    let max_d = days_in_month(year, m);
                    if let (Ok(s), Ok(e)) = (Date::new(year, m, 1), Date::new(year, m, max_d)) {
                        dates.extend(expand_weekdays_in_range(s, e, &rule.by_day));
                    }
                }
            } else if let (Ok(s), Ok(e)) = (Date::new(year, 1, 1), Date::new(year, 12, 31)) {
                dates.extend(expand_weekdays_in_range(s, e, &rule.by_day));
            }
        } else {
            for m in months {
                if let Some(d) = resolve_month_day_with_skip(year, m, dtstart_date.day(), rule.skip)
                {
                    dates.push(d);
                }
            }
        }
    }

    dates.sort();
    dates.dedup();
    dates
}

fn filter_or_ordinal_byday_yearly(year: i16, candidates: Vec<Date>, rule: &RRuleSpec) -> Vec<Date> {
    if rule.by_day.iter().all(|b| b.ordinal.is_none()) {
        return candidates
            .into_iter()
            .filter(|d| {
                let wd = Weekday::from_jiff(d.weekday());
                rule.by_day.iter().any(|b| b.weekday == wd)
            })
            .collect();
    }
    let (Ok(s), Ok(e)) = (Date::new(year, 1, 1), Date::new(year, 12, 31)) else {
        return Vec::new();
    };
    let valid = expand_weekdays_in_range(s, e, &rule.by_day);
    candidates.into_iter().filter(|d| valid.contains(d)).collect()
}

fn generate_monthly_dates(year: i16, month: i8, dtstart_date: Date, rule: &RRuleSpec) -> Vec<Date> {
    if !rule.by_month.is_empty() && !rule.by_month.contains(&(month as u8)) {
        return Vec::new();
    }
    let mut dates = Vec::new();
    if !rule.by_month_day.is_empty() {
        for &md in &rule.by_month_day {
            if let Some(d) = resolve_month_day_with_skip(year, month, md, rule.skip) {
                dates.push(d);
            }
        }
        if !rule.by_day.is_empty() {
            let max_d = days_in_month(year, month);
            if let (Ok(s), Ok(e)) = (Date::new(year, month, 1), Date::new(year, month, max_d)) {
                let valid = expand_weekdays_in_range(s, e, &rule.by_day);
                dates.retain(|d| valid.contains(d));
            }
        }
    } else if !rule.by_day.is_empty() {
        let max_d = days_in_month(year, month);
        if let (Ok(s), Ok(e)) = (Date::new(year, month, 1), Date::new(year, month, max_d)) {
            dates.extend(expand_weekdays_in_range(s, e, &rule.by_day));
        }
    } else if let Some(d) = resolve_month_day_with_skip(year, month, dtstart_date.day(), rule.skip)
    {
        dates.push(d);
    }
    dates.sort();
    dates.dedup();
    dates
}

fn generate_weekly_dates(anchor_date: Date, rule: &RRuleSpec) -> Vec<Date> {
    let anchor_wd = Weekday::from_jiff(anchor_date.weekday());
    let back = (anchor_wd.index_monday_zero() - rule.wkst.index_monday_zero()).rem_euclid(7);
    let Ok(week_start) = anchor_date.checked_sub(jiff::Span::new().days(i64::from(back))) else {
        return Vec::new();
    };
    let mut dates = Vec::with_capacity(7);
    let target_days: Vec<Weekday> = if rule.by_day.is_empty() {
        vec![anchor_wd]
    } else {
        rule.by_day.iter().map(|b| b.weekday).collect()
    };
    for offset in 0..7i64 {
        let Ok(d) = week_start.checked_add(jiff::Span::new().days(offset)) else {
            continue;
        };
        if !rule.by_month.is_empty() && !rule.by_month.contains(&(d.month() as u8)) {
            continue;
        }
        let wd = Weekday::from_jiff(d.weekday());
        if target_days.contains(&wd) {
            dates.push(d);
        }
    }
    dates.sort();
    dates.dedup();
    dates
}

fn generate_daily_dates(date: Date, rule: &RRuleSpec) -> Vec<Date> {
    if !filter_subdaily_date(date, rule) {
        return Vec::new();
    }
    vec![date]
}

fn filter_subdaily_date(date: Date, rule: &RRuleSpec) -> bool {
    if !rule.by_month.is_empty() && !rule.by_month.contains(&(date.month() as u8)) {
        return false;
    }
    if !rule.by_year_day.is_empty() && !matches_byyearday(date, &rule.by_year_day) {
        return false;
    }
    if !rule.by_month_day.is_empty() && !matches_bymonthday(date, &rule.by_month_day) {
        return false;
    }
    if !rule.by_day.is_empty() {
        let wd = Weekday::from_jiff(date.weekday());
        if !rule.by_day.iter().any(|b| b.weekday == wd) {
            return false;
        }
    }
    true
}

fn matches_bymonthday(date: Date, by_month_day: &[i8]) -> bool {
    let max_d = days_in_month(date.year(), date.month());
    let day = date.day();
    by_month_day.iter().any(|&md| {
        if md > 0 {
            day == md
        } else {
            day == max_d + 1 + md
        }
    })
}

fn matches_byyearday(date: Date, by_year_day: &[i16]) -> bool {
    let doy = date.day_of_year();
    let total = days_in_year(date.year());
    by_year_day.iter().any(|&yd| {
        if yd > 0 {
            doy == yd
        } else {
            doy == total + 1 + yd
        }
    })
}

fn apply_bysetpos(items: &[DateTime], positions: &[i16]) -> Vec<DateTime> {
    let len = items.len();
    if len == 0 {
        return Vec::new();
    }
    let mut selected = Vec::new();
    for &pos in positions {
        let idx = if pos > 0 {
            let p = pos as usize;
            if p >= 1 && p <= len {
                Some(p - 1)
            } else {
                None
            }
        } else {
            let p = pos.unsigned_abs() as usize;
            if p >= 1 && p <= len {
                Some(len - p)
            } else {
                None
            }
        };
        if let Some(i) = idx {
            selected.push(items[i]);
        }
    }
    selected.sort();
    selected.dedup();
    selected
}
