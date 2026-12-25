use super::expander::expand_rrule_in_window;
use super::types::{
    DetachedInstance, ExDateEntry, ExpandedOccurrence, ExpansionLimits, ExpansionReport,
    InstanceStatus, OccurrenceOrigin, RDateEntry, RecurrenceRange, RecurrenceSchedule, UntilBound,
};
use super::vtimezone::TimezoneRegistry;
use crate::{
    error::{Error, Result},
    time,
};
use jiff::civil::Date;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
struct RawSlot {
    recurrence_id_ms: i64,
    start_ms: i64,
    end_ms: i64,
    origin: OccurrenceOrigin,
    dst_adjusted: bool,
}

/// Expand a full [`RecurrenceSchedule`] (`DTSTART` + `RRULE`s + `RDATE`s - `EXRULE`s - `EXDATE`s
/// + `RECURRENCE-ID` single & `RANGE=THISANDFUTURE` overrides) across `[window_from_ms, window_to_ms)`.
pub fn expand_schedule(
    schedule: &RecurrenceSchedule,
    registry: &TimezoneRegistry,
    window_from_ms: i64,
    window_to_ms: i64,
    limits: ExpansionLimits,
) -> Result<ExpansionReport> {
    if window_from_ms >= window_to_ms {
        return Err(Error::invalid("expansion window must have from_ms < to_ms"));
    }
    let all_day_start: Option<Date> = schedule
        .start_date
        .as_deref()
        .map(|s| s.parse().map_err(Error::invalid))
        .transpose()?;

    let mut slots = BTreeMap::<i64, RawSlot>::new();
    let mut evaluated_candidates = 0usize;
    let mut fast_forwarded_periods = 0usize;
    let mut truncated = false;

    // RFC 5545 §3.8.5.3: DTSTART is always the first instance of the recurrence set
    // prior to EXRULE/EXDATE subtraction unless synchronized by RRULE itself.
    let dtstart_end = compute_instance_end(
        schedule,
        registry,
        schedule.dtstart_ms,
        schedule.duration_ms,
    )?;
    if overlaps_window(schedule.dtstart_ms, dtstart_end, window_from_ms, window_to_ms) {
        slots.insert(
            schedule.dtstart_ms,
            RawSlot {
                recurrence_id_ms: schedule.dtstart_ms,
                start_ms: schedule.dtstart_ms,
                end_ms: dtstart_end,
                origin: OccurrenceOrigin::DtStart,
                dst_adjusted: false,
            },
        );
    }

    // Expand all RRULEs.
    for rule in &schedule.rrules {
        let out = expand_rrule_in_window(
            schedule.dtstart_ms,
            all_day_start,
            schedule.duration_ms,
            &schedule.tzid,
            rule,
            registry,
            window_from_ms,
            window_to_ms,
            limits,
        )?;
        evaluated_candidates += out.evaluated_periods;
        fast_forwarded_periods += out.fast_forwarded_periods;
        truncated |= out.truncated;
        for cand in out.candidates {
            let end_ms =
                compute_instance_end(schedule, registry, cand.start_ms, schedule.duration_ms)?;
            let origin = if cand.start_ms == schedule.dtstart_ms {
                OccurrenceOrigin::DtStart
            } else {
                OccurrenceOrigin::RRule
            };
            slots.entry(cand.start_ms).or_insert(RawSlot {
                recurrence_id_ms: cand.start_ms,
                start_ms: cand.start_ms,
                end_ms,
                origin,
                dst_adjusted: cand.dst_adjusted,
            });
        }
    }

    // Merge RDATEs (note: RDATE;VALUE=PERIOD overrides duration even if RRULE also hit start_ms!).
    for rdate in &schedule.rdates {
        match rdate {
            RDateEntry::Instant { at_ms, .. } => {
                let end_ms =
                    compute_instance_end(schedule, registry, *at_ms, schedule.duration_ms)?;
                if overlaps_window(*at_ms, end_ms, window_from_ms, window_to_ms) {
                    slots.entry(*at_ms).or_insert(RawSlot {
                        recurrence_id_ms: *at_ms,
                        start_ms: *at_ms,
                        end_ms,
                        origin: OccurrenceOrigin::RDate,
                        dst_adjusted: false,
                    });
                }
            }
            RDateEntry::CivilDate { date } => {
                let d: Date = date.parse().map_err(Error::invalid)?;
                let start_ms = registry.resolve_local_ms(&schedule.tzid, d.at(0, 0, 0, 0))?;
                let end_ms =
                    compute_instance_end(schedule, registry, start_ms, schedule.duration_ms)?;
                if overlaps_window(start_ms, end_ms, window_from_ms, window_to_ms) {
                    slots.entry(start_ms).or_insert(RawSlot {
                        recurrence_id_ms: start_ms,
                        start_ms,
                        end_ms,
                        origin: OccurrenceOrigin::RDate,
                        dst_adjusted: false,
                    });
                }
            }
            RDateEntry::Period {
                start_ms, end_ms, ..
            } => {
                if overlaps_window(*start_ms, *end_ms, window_from_ms, window_to_ms) {
                    slots.insert(
                        *start_ms,
                        RawSlot {
                            recurrence_id_ms: *start_ms,
                            start_ms: *start_ms,
                            end_ms: *end_ms,
                            origin: OccurrenceOrigin::RDate,
                            dst_adjusted: false,
                        },
                    );
                }
            }
        }
    }

    // Build exclusion set from EXRULEs and EXDATEs.
    let mut excluded_instants = BTreeSet::<i64>::new();
    let mut excluded_dates = BTreeSet::<String>::new();

    for exrule in &schedule.exrules {
        let out = expand_rrule_in_window(
            schedule.dtstart_ms,
            all_day_start,
            schedule.duration_ms,
            &schedule.tzid,
            exrule,
            registry,
            window_from_ms,
            window_to_ms,
            limits,
        )?;
        evaluated_candidates += out.evaluated_periods;
        for cand in out.candidates {
            excluded_instants.insert(cand.start_ms);
        }
    }

    for exdate in &schedule.exdates {
        match exdate {
            ExDateEntry::Instant { at_ms, .. } => {
                excluded_instants.insert(*at_ms);
            }
            ExDateEntry::CivilDate { date } => {
                excluded_dates.insert(date.clone());
                if let Ok(d) = date.parse::<Date>()
                    && let Ok(ms) = registry.resolve_local_ms(&schedule.tzid, d.at(0, 0, 0, 0))
                {
                    excluded_instants.insert(ms);
                }
            }
        }
    }

    let mut excluded_count = 0usize;
    slots.retain(|&key_ms, _| {
        if excluded_instants.contains(&key_ms) {
            excluded_count += 1;
            return false;
        }
        if !excluded_dates.is_empty()
            && let Ok((local_dt, _, _, _)) = registry.utc_to_local(&schedule.tzid, key_ms)
            && excluded_dates.contains(&local_dt.date().to_string())
        {
            excluded_count += 1;
            return false;
        }
        true
    });

    // Sort detached overrides by sequence and RANGE semantics.
    let mut future_overrides: Vec<&DetachedInstance> = schedule
        .detached
        .iter()
        .filter(|d| d.recurrence_id.range == RecurrenceRange::ThisAndFuture)
        .collect();
    future_overrides.sort_by_key(|d| (d.recurrence_id.at_ms, d.sequence));

    let mut single_overrides = BTreeMap::<i64, &DetachedInstance>::new();
    for det in schedule
        .detached
        .iter()
        .filter(|d| d.recurrence_id.range == RecurrenceRange::Single)
    {
        let should_replace = single_overrides
            .get(&det.recurrence_id.at_ms)
            .is_none_or(|prev| det.sequence >= prev.sequence);
        if should_replace {
            single_overrides.insert(det.recurrence_id.at_ms, det);
        }
    }

    let mut occurrences = Vec::<ExpandedOccurrence>::with_capacity(slots.len());
    let mut overridden_count = 0usize;
    let mut consumed_singles = BTreeSet::<i64>::new();

    for (&rec_ms, slot) in &slots {
        if let Some(&single) = single_overrides.get(&rec_ms) {
            consumed_singles.insert(rec_ms);
            overridden_count += 1;
            if single.status == InstanceStatus::Cancelled && !limits.include_cancelled_overrides {
                excluded_count += 1;
                continue;
            }
            let occ = build_overridden_occurrence(schedule, registry, slot, single)?;
            if overlaps_window(occ.start_at_ms, occ.end_at_ms, window_from_ms, window_to_ms) {
                occurrences.push(occ);
            }
            continue;
        }

        if let Some(&future_ov) = future_overrides.iter().rfind(|ov| rec_ms >= ov.recurrence_id.at_ms) {
            overridden_count += 1;
            if future_ov.status == InstanceStatus::Cancelled && !limits.include_cancelled_overrides {
                excluded_count += 1;
                continue;
            }
            let delta_ms = future_ov.override_start_ms.map_or(0, |s| s - future_ov.recurrence_id.at_ms);
            let shifted_start = slot.start_ms.saturating_add(delta_ms);
            let override_dur = match (future_ov.override_start_ms, future_ov.override_end_ms) {
                (Some(s), Some(e)) if e >= s => e - s,
                _ => slot.end_ms.saturating_sub(slot.start_ms),
            };
            let shifted_end = compute_instance_end(schedule, registry, shifted_start, override_dur)?;
            if overlaps_window(shifted_start, shifted_end, window_from_ms, window_to_ms) {
                let (sd, ed) = compute_all_day_dates(schedule, registry, shifted_start, shifted_end)?;
                occurrences.push(make_occurrence(
                    schedule, rec_ms, shifted_start, shifted_end, sd, ed, future_ov.status,
                    OccurrenceOrigin::DetachedOverride, true, slot.dst_adjusted, Some(future_ov),
                ));
            }
            continue;
        }

        if overlaps_window(slot.start_ms, slot.end_ms, window_from_ms, window_to_ms) {
            let (sd, ed) = compute_all_day_dates(schedule, registry, slot.start_ms, slot.end_ms)?;
            occurrences.push(make_occurrence(
                schedule, rec_ms, slot.start_ms, slot.end_ms, sd, ed, InstanceStatus::Confirmed,
                slot.origin, false, slot.dst_adjusted, None,
            ));
        }
    }

    for (&rec_ms, &det) in &single_overrides {
        if consumed_singles.contains(&rec_ms) || excluded_instants.contains(&rec_ms) {
            continue;
        }
        if det.status == InstanceStatus::Cancelled && !limits.include_cancelled_overrides {
            continue;
        }
        let synthetic = RawSlot {
            recurrence_id_ms: rec_ms,
            start_ms: rec_ms,
            end_ms: rec_ms.saturating_add(schedule.duration_ms),
            origin: OccurrenceOrigin::DetachedOverride,
            dst_adjusted: false,
        };
        let occ = build_overridden_occurrence(schedule, registry, &synthetic, det)?;
        if overlaps_window(occ.start_at_ms, occ.end_at_ms, window_from_ms, window_to_ms) {
            overridden_count += 1;
            occurrences.push(occ);
        }
    }

    occurrences.sort_by(|a, b| {
        (a.start_at_ms, a.recurrence_id_ms, &a.occurrence_key).cmp(&(
            b.start_at_ms, b.recurrence_id_ms, &b.occurrence_key,
        ))
    });
    if occurrences.len() > limits.max_instances {
        occurrences.truncate(limits.max_instances);
        truncated = true;
    }

    Ok(ExpansionReport {
        occurrences,
        evaluated_candidates,
        excluded_count,
        overridden_count,
        fast_forwarded_periods,
        truncated,
    })
}

#[allow(clippy::too_many_arguments)]
fn make_occurrence(
    schedule: &RecurrenceSchedule,
    rec_ms: i64,
    start_at_ms: i64,
    end_at_ms: i64,
    start_date: Option<String>,
    end_date: Option<String>,
    status: InstanceStatus,
    origin: OccurrenceOrigin,
    is_modified: bool,
    dst_adjusted: bool,
    ov: Option<&DetachedInstance>,
) -> ExpandedOccurrence {
    ExpandedOccurrence {
        occurrence_key: format!("{}@{}", schedule.uid, rec_ms),
        uid: schedule.uid.clone(),
        recurrence_id_ms: rec_ms,
        start_at_ms,
        end_at_ms,
        start_date,
        end_date,
        status,
        origin,
        is_modified,
        dst_adjusted,
        summary: ov.and_then(|d| d.summary.clone()).unwrap_or_else(|| schedule.summary.clone()),
        description: ov.and_then(|d| d.description.clone()).unwrap_or_else(|| schedule.description.clone()),
        location: ov.and_then(|d| d.location.clone()).or_else(|| schedule.location.clone()),
        sequence: ov.map_or(schedule.sequence, |d| d.sequence),
    }
}

fn overlaps_window(start_ms: i64, end_ms: i64, from_ms: i64, to_ms: i64) -> bool {
    start_ms < to_ms && (end_ms > from_ms || start_ms >= from_ms)
}

fn compute_instance_end(
    schedule: &RecurrenceSchedule,
    registry: &TimezoneRegistry,
    start_ms: i64,
    fallback_duration_ms: i64,
) -> Result<i64> {
    if schedule.all_day {
        let (local_dt, _, _, _) = registry.utc_to_local(&schedule.tzid, start_ms)?;
        let end_date = local_dt
            .date()
            .checked_add(jiff::Span::new().days(schedule.duration_days.max(1)))
            .map_err(Error::invalid)?;
        registry.resolve_local_ms(&schedule.tzid, end_date.at(0, 0, 0, 0))
    } else {
        Ok(start_ms.saturating_add(fallback_duration_ms))
    }
}

fn compute_all_day_dates(
    schedule: &RecurrenceSchedule,
    registry: &TimezoneRegistry,
    start_ms: i64,
    end_ms: i64,
) -> Result<(Option<String>, Option<String>)> {
    if !schedule.all_day {
        return Ok((None, None));
    }
    let (s_dt, _, _, _) = registry.utc_to_local(&schedule.tzid, start_ms)?;
    let (e_dt, _, _, _) = registry.utc_to_local(&schedule.tzid, end_ms)?;
    let end_date = if e_dt.date() <= s_dt.date() {
        s_dt.date()
            .checked_add(jiff::Span::new().days(schedule.duration_days.max(1)))
            .map_err(Error::invalid)?
    } else {
        e_dt.date()
    };
    Ok((Some(s_dt.date().to_string()), Some(end_date.to_string())))
}

fn build_overridden_occurrence(
    schedule: &RecurrenceSchedule,
    registry: &TimezoneRegistry,
    slot: &RawSlot,
    det: &DetachedInstance,
) -> Result<ExpandedOccurrence> {
    let start_ms = det.override_start_ms.unwrap_or(slot.start_ms);
    let end_ms = match det.override_end_ms {
        Some(e) => e,
        None => compute_instance_end(schedule, registry, start_ms, slot.end_ms.saturating_sub(slot.start_ms))?,
    };
    let (sd, ed) = match (schedule.all_day, &det.override_start_date, &det.override_end_date) {
        (true, Some(s), Some(e)) => (Some(s.clone()), Some(e.clone())),
        (true, _, _) => compute_all_day_dates(schedule, registry, start_ms, end_ms)?,
        (false, _, _) => (None, None),
    };
    Ok(make_occurrence(
        schedule, slot.recurrence_id_ms, start_ms, end_ms, sd, ed, det.status,
        OccurrenceOrigin::DetachedOverride, true, slot.dst_adjusted, Some(det),
    ))
}

pub fn split_series_this_and_future(
    master: &RecurrenceSchedule,
    registry: &TimezoneRegistry,
    split_at_ms: i64,
    new_uid: String,
    new_start_ms: Option<i64>,
    new_duration_ms: Option<i64>,
) -> Result<(RecurrenceSchedule, RecurrenceSchedule)> {
    if split_at_ms <= master.dtstart_ms {
        return Err(Error::invalid("split_at_ms must strictly follow master dtstart_ms"));
    }
    time::timestamp(split_at_ms)?;

    let prior_cutoff_ms = split_at_ms - 1_000;
    let mut prior = master.clone();
    prior.sequence += 1;

    let pre_split = expand_schedule(
        master,
        registry,
        master.dtstart_ms,
        split_at_ms,
        ExpansionLimits { max_instances: 50_000, max_iterations: 200_000, include_cancelled_overrides: true },
    )?;
    let prior_emitted = pre_split.occurrences.iter().filter(|o| o.recurrence_id_ms < split_at_ms).count() as u32;

    for rule in prior.rrules.iter_mut().chain(prior.exrules.iter_mut()) {
        rule.count = None;
        rule.until = Some(UntilBound::UtcMs(prior_cutoff_ms));
    }

    let mut future = master.clone();
    future.uid = new_uid;
    future.sequence = 0;
    future.dtstart_ms = new_start_ms.unwrap_or(split_at_ms);
    if let Some(dur) = new_duration_ms {
        future.duration_ms = dur.max(0);
    }
    if future.all_day {
        let (dt, _, _, _) = registry.utc_to_local(&future.tzid, future.dtstart_ms)?;
        future.start_date = Some(dt.date().to_string());
    }
    for rule in &mut future.rrules {
        if let Some(orig_count) = rule.count {
            rule.count = Some(orig_count.saturating_sub(prior_emitted).max(1));
        }
    }

    let civil_ms = |date: &str| -> i64 {
        date.parse::<Date>()
            .ok()
            .and_then(|d| registry.resolve_local_ms(&master.tzid, d.at(0, 0, 0, 0)).ok())
            .unwrap_or(i64::MIN)
    };
    let rdate_at = |entry: &RDateEntry| match entry {
        RDateEntry::Instant { at_ms, .. } => *at_ms,
        RDateEntry::Period { start_ms, .. } => *start_ms,
        RDateEntry::CivilDate { date } => civil_ms(date),
    };
    let exdate_at = |entry: &ExDateEntry| match entry {
        ExDateEntry::Instant { at_ms, .. } => *at_ms,
        ExDateEntry::CivilDate { date } => civil_ms(date),
    };
    prior.rdates.retain(|r| rdate_at(r) < split_at_ms);
    future.rdates.retain(|r| rdate_at(r) >= split_at_ms);
    prior.exdates.retain(|e| exdate_at(e) < split_at_ms);
    future.exdates.retain(|e| exdate_at(e) >= split_at_ms);
    prior.detached.retain(|d| d.recurrence_id.at_ms < split_at_ms);
    future.detached.retain(|d| d.recurrence_id.at_ms > split_at_ms);

    Ok((prior, future))
}
