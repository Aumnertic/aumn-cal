use super::types::{
    FocusBlockPolicy, LocalClockRange, TimeInterval, WorkingHoursPolicy, merge_intervals,
    subtract_intervals,
};
use crate::{
    db::Db,
    error::{Error, Result},
    events::{self, EventQuery},
    time,
    workdays,
};
use jiff::{
    civil::{Date, Time, Weekday as JiffWeekday},
    tz::TimeZone,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DayBudget {
    pub date: String,
    pub is_working_day: bool,
    pub official_notice_name: Option<String>,
    pub shift_windows: Vec<TimeInterval>,
    pub remaining_capacity_mins: i64,
}

#[derive(Clone, Debug)]
pub struct AvailabilityLattice {
    pub timezone_name: String,
    pub zone: TimeZone,
    pub horizon: TimeInterval,
    pub free_windows: Vec<TimeInterval>,
    pub busy_windows: Vec<TimeInterval>,
    pub day_budgets: BTreeMap<String, DayBudget>,
    pub buffer_ms: i64,
    pub step_ms: i64,
}

impl AvailabilityLattice {
    /// Build an availability lattice over `[from_ms, to_ms)` from explicit busy intervals
    /// and optional official workday exception notices (`date -> (off_day, name)`).
    pub fn build(
        timezone_name: &str,
        from_ms: i64,
        to_ms: i64,
        work_policy: &WorkingHoursPolicy,
        raw_busy: &[TimeInterval],
        workday_notices: &BTreeMap<String, (bool, String)>,
    ) -> Result<Self> {
        time::window(from_ms, to_ms)?;
        work_policy.validate()?;
        let zone = time::zone(timezone_name)?;
        let horizon = TimeInterval::new(from_ms, to_ms)?;
        let buffer_ms = i64::from(work_policy.buffer_mins) * 60_000;
        let step_ms = i64::from(work_policy.slot_step_mins) * 60_000;

        let first_date = time::day_of(from_ms, &zone)?;
        let last_date = time::day_of(to_ms - 1, &zone)?;

        let mut all_shifts = Vec::<TimeInterval>::new();
        let mut all_breaks = Vec::<TimeInterval>::new();
        let mut day_budgets = BTreeMap::<String, DayBudget>::new();

        let mut cur_date = first_date;
        loop {
            let date_key = cur_date.to_string();
            let wd_idx = weekday_index_monday_zero(cur_date.weekday());

            let (is_working_day, notice_name, active_ranges): (
                bool,
                Option<String>,
                Vec<LocalClockRange>,
            ) = if work_policy.respect_official_workdays
                && let Some((off_day, name)) = workday_notices.get(&date_key)
            {
                if *off_day {
                    (false, Some(name.clone()), Vec::new())
                } else {
                    // Official make-up workday (班) on a weekend: inherit Monday's shift if weekend shift is empty!
                    let ranges = if !work_policy.weekday_shifts[wd_idx].is_empty() {
                        work_policy.weekday_shifts[wd_idx].clone()
                    } else {
                        fallback_weekday_shift(work_policy)
                    };
                    (
                        !ranges.is_empty(),
                        Some(name.clone()),
                        ranges,
                    )
                }
            } else {
                let ranges = work_policy.weekday_shifts[wd_idx].clone();
                (!ranges.is_empty(), None, ranges)
            };

            let mut day_shifts = Vec::new();
            if is_working_day {
                for r in &active_ranges {
                    if let Some(iv) = local_range_to_interval(cur_date, r, &zone, horizon)? {
                        day_shifts.push(iv);
                        all_shifts.push(iv);
                    }
                }
                for br in &work_policy.daily_breaks {
                    if let Some(iv) = local_range_to_interval(cur_date, br, &zone, horizon)? {
                        all_breaks.push(iv);
                    }
                }
            }

            day_budgets.insert(
                date_key.clone(),
                DayBudget {
                    date: date_key,
                    is_working_day,
                    official_notice_name: notice_name,
                    shift_windows: day_shifts,
                    remaining_capacity_mins: if is_working_day {
                        i64::from(work_policy.max_scheduled_mins_per_day)
                    } else {
                        0
                    },
                },
            );

            if cur_date >= last_date {
                break;
            }
            cur_date = cur_date.tomorrow().map_err(Error::invalid)?;
        }

        // Dilate confirmed busy events by `buffer_ms` so placed blocks keep breathing room.
        let mut dilated_busy: Vec<TimeInterval> = raw_busy
            .iter()
            .filter(|b| b.end_ms > b.start_ms)
            .filter_map(|b| b.dilated(buffer_ms, buffer_ms).intersect(horizon))
            .collect();
        dilated_busy.extend(all_breaks);
        let merged_busy = merge_intervals(dilated_busy);
        let free_windows = subtract_intervals(&all_shifts, &merged_busy);

        Ok(Self {
            timezone_name: timezone_name.to_owned(),
            zone,
            horizon,
            free_windows,
            busy_windows: merged_busy,
            day_budgets,
            buffer_ms,
            step_ms,
        })
    }

    /// Load confirmed calendar occurrences and official workday exceptions directly from `cal.db`.
    pub fn from_db(
        db: &Db,
        timezone_name: &str,
        from_ms: i64,
        to_ms: i64,
        work_policy: &WorkingHoursPolicy,
    ) -> Result<Self> {
        time::window(from_ms, to_ms)?;
        let zone = time::zone(timezone_name)?;
        let occurrences = events::range(db, &EventQuery::default(), from_ms, to_ms)?;
        let mut busy = Vec::with_capacity(occurrences.len());
        for occ in occurrences {
            let s = occ.event.fields.start();
            let e = occ.event.fields.end();
            if e > s {
                busy.push(TimeInterval {
                    start_ms: s,
                    end_ms: e,
                });
            }
        }

        let first_date = time::day_of(from_ms, &zone)?;
        let after_last = time::day_of(to_ms - 1, &zone)?
            .tomorrow()
            .map_err(Error::invalid)?;
        let from_str = first_date.to_string();
        let to_str = after_last.to_string();
        let days = db.read(|conn| workdays::range(conn, Some(&from_str), Some(&to_str)))?;
        let mut notices = BTreeMap::new();
        for d in days {
            notices.insert(d.date, (d.off_day, d.name));
        }

        Self::build(timezone_name, from_ms, to_ms, work_policy, &busy, &notices)
    }

    pub fn total_free_mins(&self) -> i64 {
        self.free_windows.iter().map(|w| w.duration_mins()).sum()
    }

    pub fn local_date_key(&self, at_ms: i64) -> String {
        time::day_of(at_ms, &self.zone)
            .map(|d| d.to_string())
            .unwrap_or_default()
    }

    pub fn remaining_day_capacity(&self, at_ms: i64) -> i64 {
        let key = self.local_date_key(at_ms);
        self.day_budgets
            .get(&key)
            .map_or(0, |b| b.remaining_capacity_mins)
    }

    /// Reserve `block` inside the lattice, deducting daily capacity and subtracting
    /// `block.dilated(buffer_ms, buffer_ms)` from `free_windows`.
    pub fn reserve(&mut self, block: TimeInterval) {
        let key = self.local_date_key(block.start_ms);
        if let Some(budget) = self.day_budgets.get_mut(&key) {
            budget.remaining_capacity_mins =
                (budget.remaining_capacity_mins - block.duration_mins()).max(0);
        }
        let guarded = block.dilated(self.buffer_ms, self.buffer_ms);
        self.free_windows = subtract_intervals(&self.free_windows, &[guarded]);
    }

    /// Release a previously reserved `block` (used during preemption & local search),
    /// recomputing `free_windows` from the surviving `placed_blocks` and base `busy_windows`.
    pub fn rebuild_with_placed(&mut self, max_daily_mins: u32, placed_blocks: &[TimeInterval]) {
        let mut all_shifts = Vec::new();
        for budget in self.day_budgets.values_mut() {
            budget.remaining_capacity_mins = if budget.is_working_day {
                i64::from(max_daily_mins)
            } else {
                0
            };
            all_shifts.extend(budget.shift_windows.iter().copied());
        }
        let mut blocked = self.busy_windows.clone();
        for &blk in placed_blocks {
            let key = self.local_date_key(blk.start_ms);
            if let Some(budget) = self.day_budgets.get_mut(&key) {
                budget.remaining_capacity_mins =
                    (budget.remaining_capacity_mins - blk.duration_mins()).max(0);
            }
            blocked.push(blk.dilated(self.buffer_ms, self.buffer_ms));
        }
        self.free_windows = subtract_intervals(&all_shifts, &blocked);
    }

    /// Count remaining contiguous focus blocks (`>= min_deep_work_mins`) and compute
    /// fragmentation ratio (`sliver_mins / total_free_mins`).
    pub fn focus_and_fragmentation_stats(&self, focus: &FocusBlockPolicy) -> (usize, f64) {
        let min_focus = i64::from(focus.min_deep_work_mins);
        let mut focus_blocks = 0usize;
        let mut total_free = 0i64;
        let mut sliver_mins = 0i64;
        for win in &self.free_windows {
            let mins = win.duration_mins();
            total_free += mins;
            if mins >= min_focus {
                focus_blocks += (mins / min_focus) as usize;
            } else if mins < 30 {
                sliver_mins += mins;
            }
        }
        let frag_ratio = if total_free == 0 {
            0.0
        } else {
            (sliver_mins as f64) / (total_free as f64)
        };
        (focus_blocks, frag_ratio)
    }

    /// Align `raw_ms` upward to the next `step_ms` boundary relative to midnight in `self.zone`.
    pub fn align_up_to_step(&self, raw_ms: i64) -> i64 {
        if self.step_ms <= 60_000 {
            return raw_ms;
        }
        let day_midnight = time::day_of(raw_ms, &self.zone)
            .and_then(|d| time::midnight(d, &self.zone))
            .unwrap_or(0);
        let offset = raw_ms - day_midnight;
        let rem = offset.rem_euclid(self.step_ms);
        if rem == 0 {
            raw_ms
        } else {
            raw_ms.saturating_add(self.step_ms - rem)
        }
    }
}

fn weekday_index_monday_zero(wd: JiffWeekday) -> usize {
    match wd {
        JiffWeekday::Monday => 0,
        JiffWeekday::Tuesday => 1,
        JiffWeekday::Wednesday => 2,
        JiffWeekday::Thursday => 3,
        JiffWeekday::Friday => 4,
        JiffWeekday::Saturday => 5,
        JiffWeekday::Sunday => 6,
    }
}

fn fallback_weekday_shift(policy: &WorkingHoursPolicy) -> Vec<LocalClockRange> {
    for idx in 0..5 {
        if !policy.weekday_shifts[idx].is_empty() {
            return policy.weekday_shifts[idx].clone();
        }
    }
    vec![LocalClockRange::hm(9, 0, 18, 0)]
}

fn local_range_to_interval(
    date: Date,
    range: &LocalClockRange,
    zone: &TimeZone,
    horizon: TimeInterval,
) -> Result<Option<TimeInterval>> {
    let s_ms = minute_of_day_to_ms(date, range.start_minute_of_day, zone)?;
    let e_ms = minute_of_day_to_ms(date, range.end_minute_of_day, zone)?;
    if e_ms <= s_ms {
        return Ok(None);
    }
    Ok(TimeInterval {
        start_ms: s_ms,
        end_ms: e_ms,
    }
    .intersect(horizon))
}

pub fn minute_of_day_to_ms(date: Date, minute_of_day: u16, zone: &TimeZone) -> Result<i64> {
    if minute_of_day >= 1_440 {
        let next = date.tomorrow().map_err(Error::invalid)?;
        return time::midnight(next, zone);
    }
    let h = (minute_of_day / 60) as i8;
    let m = (minute_of_day % 60) as i8;
    let t = Time::new(h, m, 0, 0).map_err(Error::invalid)?;
    Ok(zone
        .to_ambiguous_zoned(date.to_datetime(t))
        .compatible()
        .map_err(Error::invalid)?
        .timestamp()
        .as_millisecond())
}
