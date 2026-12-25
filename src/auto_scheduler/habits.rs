use super::availability::{AvailabilityLattice, minute_of_day_to_ms};
use super::types::{
    BlockSourceKind, EnergyBand, FocusBlockPolicy, HabitCadence, HabitDefinition, LocalClockRange,
    ScheduledBlock, TimeInterval, UnscheduledItem,
};
use super::urgency::{SlotContext, evaluate_slot_utility};
use crate::{
    db::{self, Db},
    error::{Error, Result},
    time,
};
use jiff::civil::{Date, Weekday as JiffWeekday};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const HABITS_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS scheduler_habits (
    id                  TEXT PRIMARY KEY,
    title               TEXT NOT NULL,
    category            TEXT NOT NULL DEFAULT 'personal',
    cadence_json        TEXT NOT NULL,
    duration_mins       INTEGER NOT NULL,
    pref_start_min      INTEGER NOT NULL,
    pref_end_min        INTEGER NOT NULL,
    flexibility_mins    INTEGER NOT NULL DEFAULT 120,
    priority            INTEGER NOT NULL DEFAULT 1,
    energy_demand       TEXT NOT NULL DEFAULT 'steady',
    current_streak      INTEGER NOT NULL DEFAULT 0,
    enabled             INTEGER NOT NULL DEFAULT 1,
    created_at_ms       INTEGER NOT NULL,
    updated_at_ms       INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS scheduler_habit_logs (
    id                  TEXT PRIMARY KEY,
    habit_id            TEXT NOT NULL REFERENCES scheduler_habits(id) ON DELETE CASCADE,
    local_date          TEXT NOT NULL,
    completed_at_ms     INTEGER NOT NULL,
    duration_mins       INTEGER NOT NULL,
    note                TEXT NOT NULL DEFAULT '',
    UNIQUE(habit_id, local_date)
);
";

pub fn ensure_habit_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(HABITS_SCHEMA_SQL)?;
    Ok(())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewHabitRequest {
    pub title: String,
    #[serde(default = "default_personal")]
    pub category: String,
    /// Either a structured `HabitCadence` or parsed via `cadence_shorthand`.
    pub cadence: Option<HabitCadence>,
    pub cadence_shorthand: Option<String>,
    pub duration_mins: u32,
    pub preferred_window: LocalClockRange,
    #[serde(default = "default_flex")]
    pub flexibility_mins: u32,
    #[serde(default = "default_prio")]
    pub priority: u8,
    #[serde(default)]
    pub energy_demand: EnergyBand,
}

fn default_personal() -> String {
    "personal".into()
}
fn default_flex() -> u32 {
    120
}
fn default_prio() -> u8 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HabitAnalytics {
    pub habit: HabitDefinition,
    pub current_streak: u32,
    pub longest_streak: u32,
    pub completions_last_30d: usize,
    pub target_last_30d: usize,
    pub adherence_rate_pct: u8,
}

fn energy_to_str(e: EnergyBand) -> &'static str {
    match e {
        EnergyBand::Peak => "peak",
        EnergyBand::Steady => "steady",
        EnergyBand::Low => "low",
    }
}

fn energy_from_str(s: &str) -> EnergyBand {
    match s {
        "peak" => EnergyBand::Peak,
        "low" => EnergyBand::Low,
        _ => EnergyBand::Steady,
    }
}

fn habit_row(row: &Row<'_>) -> rusqlite::Result<HabitDefinition> {
    let cadence_raw: String = row.get("cadence_json")?;
    let col_idx = row.as_ref().column_index("cadence_json")?;
    let energy_raw: String = row.get("energy_demand")?;
    Ok(HabitDefinition {
        id: row.get("id")?,
        title: row.get("title")?,
        category: row.get("category")?,
        cadence: db::decode(cadence_raw, col_idx)?,
        duration_mins: row.get::<_, i64>("duration_mins")?.max(5) as u32,
        preferred_window: LocalClockRange {
            start_minute_of_day: row.get::<_, i64>("pref_start_min")?.clamp(0, 1440) as u16,
            end_minute_of_day: row.get::<_, i64>("pref_end_min")?.clamp(1, 1440) as u16,
        },
        flexibility_mins: row.get::<_, i64>("flexibility_mins")?.max(0) as u32,
        priority: row.get::<_, i64>("priority")?.clamp(0, 3) as u8,
        energy_demand: energy_from_str(&energy_raw),
        current_streak: row.get::<_, i64>("current_streak")?.max(0) as u32,
        enabled: row.get::<_, i64>("enabled")? != 0,
    })
}

/// Parse ergonomic shorthand habit cadences such as:
/// - `"daily"` / `"every day"`
/// - `"weekdays"` / `"every weekday"`
/// - `"mon,wed,fri"` / `"tue,thu"`
/// - `"3x/week"` / `"4 times per week spacing 24h"`
pub fn parse_habit_cadence_shorthand(expr: &str) -> Result<HabitCadence> {
    let cleaned = expr.trim().to_ascii_lowercase();
    if cleaned.is_empty() {
        return Err(Error::invalid("empty habit cadence shorthand"));
    }
    if matches!(cleaned.as_str(), "daily" | "every day" | "everyday") {
        return Ok(HabitCadence::Daily);
    }
    if matches!(cleaned.as_str(), "weekdays" | "every weekday" | "workdays") {
        return Ok(HabitCadence::Weekdays);
    }
    if matches!(cleaned.as_str(), "weekends" | "every weekend") {
        return Ok(HabitCadence::SpecificDays {
            weekdays: vec![5, 6],
        });
    }

    if let Some(num_part) = cleaned
        .strip_suffix("x/week")
        .or_else(|| cleaned.strip_suffix("x per week"))
    {
        let count: u8 = num_part
            .trim()
            .parse()
            .map_err(|_| Error::invalid("invalid weekly habit frequency"))?;
        if !(1..=7).contains(&count) {
            return Err(Error::invalid("weekly habit count must be 1..=7"));
        }
        let default_spacing = if count <= 3 { 36 } else { 18 };
        return Ok(HabitCadence::TimesPerWeek {
            target_count: count,
            min_spacing_hours: default_spacing,
        });
    }

    let tokens: Vec<&str> = cleaned.split_whitespace().collect();
    if tokens.len() >= 3 && (tokens[1] == "times" || tokens[1] == "days") {
        let count: u8 = tokens[0]
            .parse()
            .map_err(|_| Error::invalid("invalid weekly habit count"))?;
        let mut spacing = if count <= 3 { 36u16 } else { 18u16 };
        if let Some(pos) = tokens.iter().position(|&t| t == "spacing")
            && let Some(val_tok) = tokens.get(pos + 1)
        {
            let digits = val_tok.trim_end_matches('h');
            spacing = digits
                .parse()
                .map_err(|_| Error::invalid("invalid spacing hours"))?;
        }
        if !(1..=7).contains(&count) || spacing > 168 {
            return Err(Error::invalid("weekly habit count/spacing out of range"));
        }
        return Ok(HabitCadence::TimesPerWeek {
            target_count: count,
            min_spacing_hours: spacing,
        });
    }

    let mut weekdays = Vec::new();
    for part in cleaned.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let idx = match part {
            "mo" | "mon" | "monday" => 0,
            "tu" | "tue" | "tuesday" => 1,
            "we" | "wed" | "wednesday" => 2,
            "th" | "thu" | "thursday" => 3,
            "fr" | "fri" | "friday" => 4,
            "sa" | "sat" | "saturday" => 5,
            "su" | "sun" | "sunday" => 6,
            other => {
                return Err(Error::invalid(format!(
                    "unrecognized habit cadence token: {other}"
                )));
            }
        };
        if !weekdays.contains(&idx) {
            weekdays.push(idx);
        }
    }
    weekdays.sort_unstable();
    if weekdays.is_empty() {
        return Err(Error::invalid("no weekdays specified in habit cadence"));
    }
    Ok(HabitCadence::SpecificDays { weekdays })
}

pub fn create_habit(db: &Db, req: NewHabitRequest) -> Result<HabitDefinition> {
    let cadence = match (req.cadence, req.cadence_shorthand.as_deref()) {
        (Some(c), _) => c,
        (None, Some(expr)) => parse_habit_cadence_shorthand(expr)?,
        (None, None) => {
            return Err(Error::invalid(
                "specify either `cadence` or `cadence_shorthand`",
            ));
        }
    };
    let habit = HabitDefinition {
        id: db::new_id(),
        title: req.title.trim().to_owned(),
        category: req.category.trim().to_owned(),
        cadence,
        duration_mins: req.duration_mins,
        preferred_window: req.preferred_window,
        flexibility_mins: req.flexibility_mins,
        priority: req.priority,
        energy_demand: req.energy_demand,
        current_streak: 0,
        enabled: true,
    };
    habit.validate()?;

    db.write(|tx| {
        ensure_habit_tables(tx)?;
        let now = db::now_ms();
        tx.execute(
            "INSERT INTO scheduler_habits(
                id,title,category,cadence_json,duration_mins,pref_start_min,pref_end_min,
                flexibility_mins,priority,energy_demand,current_streak,enabled,created_at_ms,updated_at_ms
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,0,1,?11,?11)",
            params![
                habit.id,
                habit.title,
                habit.category,
                db::encode(&habit.cadence)?,
                i64::from(habit.duration_mins),
                i64::from(habit.preferred_window.start_minute_of_day),
                i64::from(habit.preferred_window.end_minute_of_day),
                i64::from(habit.flexibility_mins),
                i64::from(habit.priority),
                energy_to_str(habit.energy_demand),
                now
            ],
        )?;
        Ok(habit)
    })
}

pub fn list_habits(db: &Db, only_enabled: bool) -> Result<Vec<HabitDefinition>> {
    db.read(|conn| {
        ensure_habit_tables(conn)?;
        let sql = if only_enabled {
            "SELECT * FROM scheduler_habits WHERE enabled=1 ORDER BY priority DESC, created_at_ms, id"
        } else {
            "SELECT * FROM scheduler_habits ORDER BY enabled DESC, priority DESC, created_at_ms, id"
        };
        Ok(conn
            .prepare_cached(sql)?
            .query_map([], habit_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

pub fn delete_habit(db: &Db, habit_id: &str) -> Result<()> {
    db.write(|tx| {
        ensure_habit_tables(tx)?;
        let affected = tx.execute("DELETE FROM scheduler_habits WHERE id=?1", [habit_id])?;
        if affected == 0 {
            return Err(Error::NotFound("habit"));
        }
        Ok(())
    })
}

pub fn record_habit_completion(
    db: &Db,
    habit_id: &str,
    local_date: &str,
    duration_mins: Option<u32>,
    note: Option<&str>,
) -> Result<HabitAnalytics> {
    let parsed_date = time::date(local_date)?;
    db.write(|tx| {
        ensure_habit_tables(tx)?;
        let habit: HabitDefinition = tx
            .query_row(
                "SELECT * FROM scheduler_habits WHERE id=?1",
                [habit_id],
                habit_row,
            )
            .optional()?
            .ok_or(Error::NotFound("habit"))?;
        let now = db::now_ms();
        let dur = duration_mins.unwrap_or(habit.duration_mins);
        tx.execute(
            "INSERT INTO scheduler_habit_logs(id,habit_id,local_date,completed_at_ms,duration_mins,note)
             VALUES (?1,?2,?3,?4,?5,?6)
             ON CONFLICT(habit_id, local_date) DO UPDATE SET
               completed_at_ms=excluded.completed_at_ms,
               duration_mins=excluded.duration_mins,
               note=excluded.note",
            params![
                db::new_id(),
                habit_id,
                parsed_date.to_string(),
                now,
                i64::from(dur),
                note.unwrap_or("")
            ],
        )?;
        let analytics = compute_habit_analytics_conn(tx, &habit, parsed_date)?;
        tx.execute(
            "UPDATE scheduler_habits SET current_streak=?2, updated_at_ms=?3 WHERE id=?1",
            params![habit_id, i64::from(analytics.current_streak), now],
        )?;
        Ok(analytics)
    })
}

fn compute_habit_analytics_conn(
    conn: &Connection,
    habit: &HabitDefinition,
    reference_date: Date,
) -> Result<HabitAnalytics> {
    let dates: Vec<String> = conn
        .prepare_cached(
            "SELECT local_date FROM scheduler_habit_logs WHERE habit_id=?1 ORDER BY local_date ASC",
        )?
        .query_map([&habit.id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let completed_set: std::collections::BTreeSet<&str> =
        dates.iter().map(String::as_str).collect();

    // Compute current & longest streak across scheduled target days up to `reference_date`.
    let window_start = reference_date
        .checked_sub(jiff::Span::new().days(180))
        .unwrap_or(reference_date);
    let mut cur = window_start;
    let mut running_streak = 0u32;
    let mut longest_streak = 0u32;

    let d30_start = reference_date
        .checked_sub(jiff::Span::new().days(29))
        .unwrap_or(reference_date);
    let mut completions_30d = 0usize;
    let mut target_30d = 0usize;

    loop {
        let d_str = cur.to_string();
        let did_complete = completed_set.contains(d_str.as_str());
        let is_required = date_matches_fixed_cadence(cur, &habit.cadence);

        if cur >= d30_start {
            if did_complete {
                completions_30d += 1;
            }
            if is_required {
                target_30d += 1;
            }
        }

        if did_complete {
            running_streak += 1;
            longest_streak = longest_streak.max(running_streak);
        } else if is_required {
            running_streak = 0;
        }

        if cur >= reference_date {
            break;
        }
        match cur.tomorrow() {
            Ok(next) => cur = next,
            Err(_) => break,
        }
    }

    if let HabitCadence::TimesPerWeek { target_count, .. } = habit.cadence {
        // 30 days is ~4.28 weeks.
        target_30d = ((usize::from(target_count) * 30) + 6) / 7;
    }

    let adherence_rate_pct = if target_30d == 0 {
        100
    } else {
        ((completions_30d.saturating_mul(100) + target_30d / 2) / target_30d).min(100) as u8
    };

    let mut updated_habit = habit.clone();
    updated_habit.current_streak = running_streak;

    Ok(HabitAnalytics {
        habit: updated_habit,
        current_streak: running_streak,
        longest_streak,
        completions_last_30d: completions_30d,
        target_last_30d: target_30d,
        adherence_rate_pct,
    })
}

fn date_matches_fixed_cadence(date: Date, cadence: &HabitCadence) -> bool {
    let wd = weekday_u8(date.weekday());
    match cadence {
        HabitCadence::Daily => true,
        HabitCadence::Weekdays => wd < 5,
        HabitCadence::SpecificDays { weekdays } => weekdays.contains(&wd),
        HabitCadence::TimesPerWeek { .. } => false,
    }
}

fn weekday_u8(wd: JiffWeekday) -> u8 {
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

/// Place adaptive habit occurrences into `lattice` over `[horizon.start_ms, horizon.end_ms)`,
/// sliding within `preferred_window ± flexibility_mins` and respecting `min_spacing_hours`
/// for `TimesPerWeek` habits!
pub fn schedule_habits_into_lattice(
    habits: &[HabitDefinition],
    lattice: &mut AvailabilityLattice,
    focus_policy: &FocusBlockPolicy,
) -> Result<(Vec<ScheduledBlock>, Vec<UnscheduledItem>)> {
    let mut ordered: Vec<&HabitDefinition> = habits.iter().filter(|h| h.enabled).collect();
    // Higher priority & active streak habits get first pick of their preferred daily windows.
    ordered.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| b.current_streak.cmp(&a.current_streak))
            .then_with(|| a.id.cmp(&b.id))
    });

    let first_date = time::day_of(lattice.horizon.start_ms, &lattice.zone)?;
    let last_date = time::day_of(lattice.horizon.end_ms - 1, &lattice.zone)?;

    let mut placed_blocks = Vec::<ScheduledBlock>::new();
    let mut unscheduled = Vec::<UnscheduledItem>::new();

    for habit in ordered {
        habit.validate()?;
        match &habit.cadence {
            HabitCadence::Daily
            | HabitCadence::Weekdays
            | HabitCadence::SpecificDays { .. } => {
                let mut cur = first_date;
                let mut occ_idx = 0u32;
                loop {
                    if date_matches_fixed_cadence(cur, &habit.cadence) {
                        occ_idx += 1;
                        if let Some(blk) = try_place_habit_on_date(
                            habit,
                            cur,
                            occ_idx,
                            lattice,
                            focus_policy,
                        )? {
                            lattice.reserve(TimeInterval {
                                start_ms: blk.start_at_ms,
                                end_ms: blk.end_at_ms,
                            });
                            placed_blocks.push(blk);
                        } else {
                            unscheduled.push(UnscheduledItem {
                                source_kind: BlockSourceKind::Habit,
                                source_id: habit.id.clone(),
                                title: format!("{} ({cur})", habit.title),
                                unscheduled_mins: habit.duration_mins,
                                reason: format!(
                                    "no conflict-free {}m slot within preferred window ±{}m on {cur}",
                                    habit.duration_mins, habit.flexibility_mins
                                ),
                            });
                        }
                    }
                    if cur >= last_date {
                        break;
                    }
                    cur = cur.tomorrow().map_err(Error::invalid)?;
                }
            }
            HabitCadence::TimesPerWeek {
                target_count,
                min_spacing_hours,
            } => {
                place_weekly_quota_habit(
                    habit,
                    *target_count,
                    *min_spacing_hours,
                    first_date,
                    last_date,
                    lattice,
                    focus_policy,
                    &mut placed_blocks,
                    &mut unscheduled,
                )?;
            }
        }
    }

    Ok((placed_blocks, unscheduled))
}

#[allow(clippy::too_many_arguments)]
fn place_weekly_quota_habit(
    habit: &HabitDefinition,
    target_count: u8,
    min_spacing_hours: u16,
    first_date: Date,
    last_date: Date,
    lattice: &mut AvailabilityLattice,
    focus_policy: &FocusBlockPolicy,
    placed_blocks: &mut Vec<ScheduledBlock>,
    unscheduled: &mut Vec<UnscheduledItem>,
) -> Result<()> {
    // Group horizon dates by ISO week starting Monday.
    let mut weeks = BTreeMap::<String, Vec<Date>>::new();
    let mut cur = first_date;
    loop {
        let back = i64::from(weekday_u8(cur.weekday()));
        let week_monday = cur
            .checked_sub(jiff::Span::new().days(back))
            .unwrap_or(cur);
        weeks.entry(week_monday.to_string()).or_default().push(cur);
        if cur >= last_date {
            break;
        }
        cur = cur.tomorrow().map_err(Error::invalid)?;
    }

    let min_gap_ms = i64::from(min_spacing_hours) * 3_600_000;
    let mut last_placed_end_ms: Option<i64> = None;
    let mut global_idx = 0u32;

    for (week_key, days_in_week) in weeks {
        // Scale target proportionally if the horizon covers only a partial week.
        let scaled_target =
            ((usize::from(target_count) * days_in_week.len()) + 6) / 7;
        let quota = scaled_target.max(1).min(days_in_week.len());

        // Evaluate best candidate slot on each day of this week, then greedily pick top slots
        // respecting `min_gap_ms` spacing!
        let mut placed_this_week = 0usize;
        for &day in &days_in_week {
            if placed_this_week >= quota {
                break;
            }
            let Some(candidate) =
                try_place_habit_on_date(habit, day, global_idx + 1, lattice, focus_policy)?
            else {
                continue;
            };
            if let Some(prev_end) = last_placed_end_ms
                && candidate.start_at_ms - prev_end < min_gap_ms
            {
                continue;
            }
            global_idx += 1;
            placed_this_week += 1;
            last_placed_end_ms = Some(candidate.end_at_ms);
            lattice.reserve(TimeInterval {
                start_ms: candidate.start_at_ms,
                end_ms: candidate.end_at_ms,
            });
            placed_blocks.push(candidate);
        }

        if placed_this_week < quota {
            let missing = (quota - placed_this_week) as u32;
            unscheduled.push(UnscheduledItem {
                source_kind: BlockSourceKind::Habit,
                source_id: habit.id.clone(),
                title: format!("{} (week of {week_key})", habit.title),
                unscheduled_mins: missing * habit.duration_mins,
                reason: format!(
                    "placed {placed_this_week}/{quota} occurrences for week of {week_key} under {min_spacing_hours}h spacing"
                ),
            });
        }
    }
    Ok(())
}

pub fn try_place_habit_on_date(
    habit: &HabitDefinition,
    date: Date,
    occ_idx: u32,
    lattice: &AvailabilityLattice,
    focus_policy: &FocusBlockPolicy,
) -> Result<Option<ScheduledBlock>> {
    let dur_ms = i64::from(habit.duration_mins) * 60_000;
    let date_key = date.to_string();
    let rem_cap = lattice
        .day_budgets
        .get(&date_key)
        .map_or(0, |b| b.remaining_capacity_mins);
    if rem_cap < i64::from(habit.duration_mins) {
        return Ok(None);
    }

    let pref_start_ms =
        minute_of_day_to_ms(date, habit.preferred_window.start_minute_of_day, &lattice.zone)?;
    let pref_end_ms =
        minute_of_day_to_ms(date, habit.preferred_window.end_minute_of_day, &lattice.zone)?;
    let flex_ms = i64::from(habit.flexibility_mins) * 60_000;

    let allowed_window = TimeInterval {
        start_ms: pref_start_ms.saturating_sub(flex_ms),
        end_ms: pref_end_ms.saturating_add(flex_ms),
    };
    let Some(clamped_allowed) = allowed_window.intersect(lattice.horizon) else {
        return Ok(None);
    };

    let pref_center = pref_start_ms + (pref_end_ms - pref_start_ms) / 2;
    let urgency = 8.0 + f64::from(habit.priority) * 6.0 + (habit.current_streak.min(14) as f64 * 0.5);

    let mut best: Option<(f64, TimeInterval)> = None;

    for &free_win in &lattice.free_windows {
        let Some(usable) = free_win.intersect(clamped_allowed) else {
            continue;
        };
        if usable.duration_ms() < dur_ms {
            continue;
        }
        let mut t = lattice.align_up_to_step(usable.start_ms);
        if usable.start_ms + dur_ms <= usable.end_ms && t + dur_ms > usable.end_ms {
            t = usable.start_ms;
        }
        while t + dur_ms <= usable.end_ms {
            let cand = TimeInterval {
                start_ms: t,
                end_ms: t + dur_ms,
            };
            let base_util = evaluate_slot_utility(
                habit.energy_demand,
                &habit.category,
                None,
                false,
                SlotContext {
                    free_window: free_win,
                    candidate_block: cand,
                    horizon_from_ms: lattice.horizon.start_ms,
                    horizon_to_ms: lattice.horizon.end_ms,
                    prev_block_category: None,
                    next_block_category: None,
                },
                focus_policy,
                &lattice.zone,
            );
            // Reward staying inside the exact preferred window and close to its center.
            let cand_center = t + dur_ms / 2;
            let drift_mins = (cand_center - pref_center).abs() as f64 / 60_000.0;
            let inside_pref_bonus = if t >= pref_start_ms && t + dur_ms <= pref_end_ms {
                10.0
            } else {
                0.0
            };
            let score = base_util + inside_pref_bonus - drift_mins * 0.08;
            if best.is_none_or(|(best_s, _)| score > best_s) {
                best = Some((score, cand));
            }
            t = t.saturating_add(lattice.step_ms);
        }
    }

    Ok(best.map(|(utility, iv)| ScheduledBlock {
        block_id: format!("habit:{}:{date_key}", habit.id),
        source_kind: BlockSourceKind::Habit,
        source_id: habit.id.clone(),
        todo_id: None,
        goal_id: None,
        title: habit.title.clone(),
        category: habit.category.clone(),
        chunk_index: occ_idx,
        chunk_total: occ_idx,
        start_at_ms: iv.start_ms,
        end_at_ms: iv.end_ms,
        local_date: date_key,
        priority: habit.priority,
        urgency_score: urgency,
        slot_utility: utility,
        is_critical_path: false,
    }))
}
