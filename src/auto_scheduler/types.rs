use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TimeInterval {
    pub start_ms: i64,
    pub end_ms: i64,
}

impl TimeInterval {
    pub fn new(start_ms: i64, end_ms: i64) -> Result<Self> {
        if end_ms <= start_ms {
            return Err(Error::invalid("TimeInterval requires end_ms > start_ms"));
        }
        Ok(Self { start_ms, end_ms })
    }

    pub fn duration_ms(self) -> i64 {
        (self.end_ms - self.start_ms).max(0)
    }

    pub fn duration_mins(self) -> i64 {
        self.duration_ms() / 60_000
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.start_ms < other.end_ms && other.start_ms < self.end_ms
    }

    pub fn contains(self, other: Self) -> bool {
        self.start_ms <= other.start_ms && other.end_ms <= self.end_ms
    }

    pub fn dilated(self, pad_before_ms: i64, pad_after_ms: i64) -> Self {
        Self {
            start_ms: self.start_ms.saturating_sub(pad_before_ms.max(0)),
            end_ms: self.end_ms.saturating_add(pad_after_ms.max(0)),
        }
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let s = self.start_ms.max(other.start_ms);
        let e = self.end_ms.min(other.end_ms);
        (e > s).then_some(Self {
            start_ms: s,
            end_ms: e,
        })
    }
}

/// Merge overlapping or adjacent intervals into sorted maximal disjoint spans.
pub fn merge_intervals(mut intervals: Vec<TimeInterval>) -> Vec<TimeInterval> {
    intervals.retain(|iv| iv.end_ms > iv.start_ms);
    if intervals.len() <= 1 {
        return intervals;
    }
    intervals.sort_unstable();
    let mut merged = Vec::with_capacity(intervals.len());
    let mut cur = intervals[0];
    for next in intervals.into_iter().skip(1) {
        if next.start_ms <= cur.end_ms {
            cur.end_ms = cur.end_ms.max(next.end_ms);
        } else {
            merged.push(cur);
            cur = next;
        }
    }
    merged.push(cur);
    merged
}

/// Subtract `busy` spans from `available` spans, returning sorted disjoint free intervals.
pub fn subtract_intervals(
    available: &[TimeInterval],
    busy: &[TimeInterval],
) -> Vec<TimeInterval> {
    let avail = merge_intervals(available.to_vec());
    let blocked = merge_intervals(busy.to_vec());
    if blocked.is_empty() {
        return avail;
    }
    let mut out = Vec::new();
    for slot in avail {
        let mut cursor = slot.start_ms;
        for b in &blocked {
            if b.end_ms <= cursor {
                continue;
            }
            if b.start_ms >= slot.end_ms {
                break;
            }
            if b.start_ms > cursor {
                out.push(TimeInterval {
                    start_ms: cursor,
                    end_ms: b.start_ms.min(slot.end_ms),
                });
            }
            cursor = cursor.max(b.end_ms);
            if cursor >= slot.end_ms {
                break;
            }
        }
        if cursor < slot.end_ms {
            out.push(TimeInterval {
                start_ms: cursor,
                end_ms: slot.end_ms,
            });
        }
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnergyBand {
    Peak,
    #[default]
    Steady,
    Low,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalClockRange {
    pub start_minute_of_day: u16,
    pub end_minute_of_day: u16,
}

impl LocalClockRange {
    pub fn hm(sh: u16, sm: u16, eh: u16, em: u16) -> Self {
        Self {
            start_minute_of_day: sh * 60 + sm,
            end_minute_of_day: eh * 60 + em,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.end_minute_of_day > 1_440 || self.start_minute_of_day >= self.end_minute_of_day {
            return Err(Error::invalid(
                "LocalClockRange requires 0 <= start < end <= 1440",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkingHoursPolicy {
    /// Allowed work shifts indexed by Monday=0..Sunday=6.
    pub weekday_shifts: [Vec<LocalClockRange>; 7],
    /// Daily break/lunch blackouts subtracted from shifts.
    pub daily_breaks: Vec<LocalClockRange>,
    /// Consult `workdays` table for public holidays (休) and make-up weekend workdays (班).
    pub respect_official_workdays: bool,
    /// Maximum auto-scheduled task + habit minutes per civil day.
    pub max_scheduled_mins_per_day: u32,
    /// Breathing buffer inserted before/after existing confirmed meetings and placed blocks.
    pub buffer_mins: u32,
    /// Granularity step for placement start times (e.g. 15 minutes).
    pub slot_step_mins: u32,
}

impl Default for WorkingHoursPolicy {
    fn default() -> Self {
        let std_shift = vec![LocalClockRange::hm(9, 0, 18, 0)];
        Self {
            weekday_shifts: [
                std_shift.clone(),
                std_shift.clone(),
                std_shift.clone(),
                std_shift.clone(),
                std_shift,
                Vec::new(),
                Vec::new(),
            ],
            daily_breaks: vec![LocalClockRange::hm(12, 0, 13, 0)],
            respect_official_workdays: true,
            max_scheduled_mins_per_day: 360,
            buffer_mins: 10,
            slot_step_mins: 15,
        }
    }
}

impl WorkingHoursPolicy {
    pub fn validate(&self) -> Result<()> {
        for day in &self.weekday_shifts {
            for r in day {
                r.validate()?;
            }
        }
        for br in &self.daily_breaks {
            br.validate()?;
        }
        if self.max_scheduled_mins_per_day == 0 || self.max_scheduled_mins_per_day > 1_440 {
            return Err(Error::invalid("max_scheduled_mins_per_day must be 1..=1440"));
        }
        if self.buffer_mins > 120 {
            return Err(Error::invalid("buffer_mins must be at most 120"));
        }
        if !matches!(self.slot_step_mins, 5 | 10 | 15 | 20 | 30 | 60) {
            return Err(Error::invalid(
                "slot_step_mins must be one of 5, 10, 15, 20, 30, or 60",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FocusBlockPolicy {
    /// Minimum contiguous duration to qualify as a deep-work focus block.
    pub min_deep_work_mins: u32,
    /// Target deep-work minutes per working day.
    pub target_daily_focus_mins: u32,
    /// Hourly circadian energy curve in local time (`0..24`), values in `0.0..=1.0`.
    pub hourly_focus_curve: [f64; 24],
    /// Weight penalizing creation of unusable `< 30m` calendar slivers (`0.0..=5.0`).
    pub fragmentation_penalty_weight: f64,
    /// Bonus for packing blocks flush against existing boundaries (`0.0..=5.0`).
    pub adjacency_packing_weight: f64,
}

impl Default for FocusBlockPolicy {
    fn default() -> Self {
        Self {
            min_deep_work_mins: 60,
            target_daily_focus_mins: 180,
            hourly_focus_curve: [
                0.15, 0.10, 0.10, 0.10, 0.15, 0.25, 0.45, 0.65, 0.85, 0.98, 1.00, 0.90, 0.45, 0.55,
                0.75, 0.88, 0.92, 0.80, 0.60, 0.65, 0.70, 0.55, 0.35, 0.20,
            ],
            fragmentation_penalty_weight: 1.5,
            adjacency_packing_weight: 1.2,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SchedulableTask {
    pub id: String,
    pub todo_id: Option<String>,
    pub goal_id: Option<String>,
    pub title: String,
    #[serde(default = "default_general")]
    pub category: String,
    pub duration_mins: u32,
    #[serde(default)]
    pub splittable: bool,
    #[serde(default = "default_min_chunk")]
    pub min_chunk_mins: u32,
    #[serde(default = "default_max_chunk")]
    pub max_chunk_mins: u32,
    pub earliest_start_ms: Option<i64>,
    pub deadline_ms: Option<i64>,
    #[serde(default = "default_priority")]
    pub priority: u8,
    #[serde(default)]
    pub energy_demand: EnergyBand,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub dependency_lag_mins: u32,
    /// Optional goal deficit factor in `0.0..=1.0` computed from linked Goal progress.
    #[serde(default)]
    pub goal_deficit_boost: f64,
}

fn default_general() -> String {
    "general".into()
}
fn default_min_chunk() -> u32 {
    30
}
fn default_max_chunk() -> u32 {
    120
}
fn default_priority() -> u8 {
    2
}

impl SchedulableTask {
    pub fn validate(&self) -> Result<()> {
        if self.id.trim().is_empty() || self.title.trim().is_empty() {
            return Err(Error::invalid("SchedulableTask requires nonempty id and title"));
        }
        if self.duration_mins == 0 || self.duration_mins > 2_880 {
            return Err(Error::invalid("task duration_mins must be 1..=2880"));
        }
        if self.priority > 3 {
            return Err(Error::invalid("task priority must be 0..=3"));
        }
        if self.splittable {
            if self.min_chunk_mins < 10 || self.min_chunk_mins > self.max_chunk_mins {
                return Err(Error::invalid(
                    "splittable task requires 10 <= min_chunk_mins <= max_chunk_mins",
                ));
            }
        }
        if let (Some(es), Some(dl)) = (self.earliest_start_ms, self.deadline_ms)
            && dl <= es
        {
            return Err(Error::invalid(format!(
                "task `{}` deadline_ms must follow earliest_start_ms",
                self.id
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HabitCadence {
    Daily,
    Weekdays,
    SpecificDays {
        /// Monday=0..Sunday=6
        weekdays: Vec<u8>,
    },
    TimesPerWeek {
        target_count: u8,
        min_spacing_hours: u16,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HabitDefinition {
    pub id: String,
    pub title: String,
    #[serde(default = "default_personal")]
    pub category: String,
    pub cadence: HabitCadence,
    pub duration_mins: u32,
    pub preferred_window: LocalClockRange,
    #[serde(default = "default_flex_mins")]
    pub flexibility_mins: u32,
    #[serde(default = "default_habit_priority")]
    pub priority: u8,
    #[serde(default)]
    pub energy_demand: EnergyBand,
    #[serde(default)]
    pub current_streak: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_personal() -> String {
    "personal".into()
}
fn default_flex_mins() -> u32 {
    120
}
fn default_habit_priority() -> u8 {
    1
}
fn default_true() -> bool {
    true
}

impl HabitDefinition {
    pub fn validate(&self) -> Result<()> {
        if self.title.trim().is_empty() {
            return Err(Error::invalid("habit title is required"));
        }
        if self.duration_mins < 5 || self.duration_mins > 480 {
            return Err(Error::invalid("habit duration_mins must be 5..=480"));
        }
        if self.priority > 3 {
            return Err(Error::invalid("habit priority must be 0..=3"));
        }
        self.preferred_window.validate()?;
        match &self.cadence {
            HabitCadence::SpecificDays { weekdays } => {
                if weekdays.is_empty() || weekdays.iter().any(|&d| d > 6) {
                    return Err(Error::invalid("SpecificDays weekdays must be nonempty in 0..=6"));
                }
            }
            HabitCadence::TimesPerWeek {
                target_count,
                min_spacing_hours,
            } => {
                if !(1..=7).contains(target_count) || *min_spacing_hours > 168 {
                    return Err(Error::invalid(
                        "TimesPerWeek requires target_count in 1..=7 and min_spacing_hours <= 168",
                    ));
                }
            }
            HabitCadence::Daily | HabitCadence::Weekdays => {}
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockSourceKind {
    Task,
    Habit,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScheduledBlock {
    pub block_id: String,
    pub source_kind: BlockSourceKind,
    pub source_id: String,
    pub todo_id: Option<String>,
    pub goal_id: Option<String>,
    pub title: String,
    pub category: String,
    pub chunk_index: u32,
    pub chunk_total: u32,
    pub start_at_ms: i64,
    pub end_at_ms: i64,
    pub local_date: String,
    pub priority: u8,
    pub urgency_score: f64,
    pub slot_utility: f64,
    pub is_critical_path: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnscheduledItem {
    pub source_kind: BlockSourceKind,
    pub source_id: String,
    pub title: String,
    pub unscheduled_mins: u32,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SchedulePlanMetrics {
    pub horizon_from_ms: i64,
    pub horizon_to_ms: i64,
    pub total_available_work_mins: i64,
    pub total_scheduled_mins: i64,
    pub utilization_pct: f64,
    pub deep_work_scheduled_mins: i64,
    pub remaining_focus_blocks_count: usize,
    pub fragmentation_ratio: f64,
    pub worst_deadline_slack_mins: Option<i64>,
    pub on_time_task_count: usize,
    pub late_or_unscheduled_count: usize,
    pub local_search_improvements: usize,
    pub objective_score: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SchedulePlan {
    pub timezone: String,
    pub blocks: Vec<ScheduledBlock>,
    pub unscheduled: Vec<UnscheduledItem>,
    pub critical_path_task_ids: Vec<String>,
    pub metrics: SchedulePlanMetrics,
}
