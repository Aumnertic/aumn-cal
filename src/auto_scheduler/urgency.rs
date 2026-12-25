use super::dag::DagNodeAnalysis;
use super::types::{
    EnergyBand, FocusBlockPolicy, SchedulableTask, TimeInterval,
};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskUrgencyScore {
    pub task_id: String,
    pub total_score: f64,
    pub priority_component: f64,
    pub deadline_component: f64,
    pub slack_component: f64,
    pub dependency_component: f64,
    pub goal_deficit_component: f64,
}

/// Compute a composite continuous urgency score in `[0.0, 100.0+]` for scheduling order
/// and preemption priority.
pub fn score_task_urgency(
    task: &SchedulableTask,
    dag_node: Option<&DagNodeAnalysis>,
    reference_now_ms: i64,
) -> TaskUrgencyScore {
    let eff_prio = dag_node.map_or(task.priority, |n| n.effective_priority);
    let priority_component = match eff_prio {
        0 => 4.0,
        1 => 12.0,
        2 => 26.0,
        _ => 45.0,
    };

    let eff_deadline = dag_node
        .and_then(|n| n.effective_deadline_ms)
        .or(task.deadline_ms);

    let dur_ms = i64::from(task.duration_mins) * 60_000;
    let deadline_component = if let Some(dl_ms) = eff_deadline {
        let remaining_ms = dl_ms - reference_now_ms - dur_ms;
        if remaining_ms <= 0 {
            // At or past latest safe start -> maximum urgency surge proportional to lateness.
            let overdue_hours = ((-remaining_ms) as f64 / 3_600_000.0).min(72.0);
            55.0 + overdue_hours * 0.75
        } else {
            let remaining_hours = remaining_ms as f64 / 3_600_000.0;
            // Smooth exponential decay with 36-hour characteristic horizon.
            50.0 * (-remaining_hours / 36.0).exp()
        }
    } else {
        0.0
    };

    let slack_component = if let Some(node) = dag_node {
        let slack_hours = (node.total_slack_ms as f64 / 3_600_000.0).max(0.0);
        let crit_bonus = if node.is_critical { 8.0 } else { 0.0 };
        crit_bonus + 12.0 / (1.0 + slack_hours / 12.0)
    } else {
        0.0
    };

    let dependency_component = dag_node
        .map(|n| (n.transitive_dependent_count as f64 * 4.5).min(22.5))
        .unwrap_or(0.0);

    let goal_deficit_component = task.goal_deficit_boost.clamp(0.0, 1.0) * 14.0;

    let total_score = priority_component
        + deadline_component
        + slack_component
        + dependency_component
        + goal_deficit_component;

    TaskUrgencyScore {
        task_id: task.id.clone(),
        total_score,
        priority_component,
        deadline_component,
        slack_component,
        dependency_component,
        goal_deficit_component,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SlotContext<'a> {
    pub free_window: TimeInterval,
    pub candidate_block: TimeInterval,
    pub horizon_from_ms: i64,
    pub horizon_to_ms: i64,
    pub prev_block_category: Option<&'a str>,
    pub next_block_category: Option<&'a str>,
}

/// Evaluate placement utility for assigning a block with `energy_demand` & `category` into
/// `ctx.candidate_block` inside `ctx.free_window`, balancing:
/// 1. Circadian focus curve matching (`Peak` tasks want high focus hours, `Low` admin tasks prefer troughs)
/// 2. Defragmentation & boundary packing (avoiding `< 30m` orphan slivers and preserving contiguous focus blocks)
/// 3. Category batching affinity (reducing context-switch overhead)
/// 4. Deadline margin safety & gentle earliness bias
pub fn evaluate_slot_utility(
    energy_demand: EnergyBand,
    category: &str,
    effective_deadline_ms: Option<i64>,
    is_critical: bool,
    ctx: SlotContext<'_>,
    focus_policy: &FocusBlockPolicy,
    zone: &TimeZone,
) -> f64 {
    let avg_focus = average_focus_over_block(ctx.candidate_block, focus_policy, zone);
    let circadian_score = match energy_demand {
        EnergyBand::Peak => avg_focus * 25.0,
        EnergyBand::Steady => (1.0 - (avg_focus - 0.70).abs()) * 16.0,
        // Low-energy tasks actively prefer post-lunch / late-afternoon troughs to save peak hours!
        EnergyBand::Low => (1.0 - avg_focus) * 18.0,
    };

    // Fragmentation analysis on leftover gaps before and after `candidate_block` inside `free_window`.
    let left_gap_mins = (ctx.candidate_block.start_ms - ctx.free_window.start_ms) / 60_000;
    let right_gap_mins = (ctx.free_window.end_ms - ctx.candidate_block.end_ms) / 60_000;
    let min_focus = i64::from(focus_policy.min_deep_work_mins);

    let mut packing_delta = 0.0;
    for gap in [left_gap_mins, right_gap_mins] {
        if gap == 0 {
            // Flush boundary packing bonus!
            packing_delta += 6.0 * focus_policy.adjacency_packing_weight;
        } else if gap < 25 {
            // Unusable micro-sliver penalty.
            packing_delta -= 9.0 * focus_policy.fragmentation_penalty_weight;
        } else if gap < min_focus {
            // Sub-focus-block medium fragment penalty.
            packing_delta -= 3.0 * focus_policy.fragmentation_penalty_weight;
        } else {
            // Preserves a full deep-work focus block!
            packing_delta += 2.5;
        }
    }

    // If a Low/Steady task breaks open a pristine focus window when it wasn't flush, penalize slightly.
    if energy_demand == EnergyBand::Low
        && ctx.free_window.duration_mins() >= min_focus * 2
        && left_gap_mins > 0
        && right_gap_mins > 0
    {
        packing_delta -= 5.0 * focus_policy.fragmentation_penalty_weight;
    }

    // Category affinity bonus (reduces cognitive context switching when adjacent blocks share a category).
    let mut affinity_bonus = 0.0;
    if left_gap_mins <= 15 && ctx.prev_block_category == Some(category) {
        affinity_bonus += 4.0;
    }
    if right_gap_mins <= 15 && ctx.next_block_category == Some(category) {
        affinity_bonus += 4.0;
    }

    // Earliness & deadline safety margin.
    let span = (ctx.horizon_to_ms - ctx.horizon_from_ms).max(60_000) as f64;
    let progress = (ctx.candidate_block.start_ms - ctx.horizon_from_ms).max(0) as f64 / span;
    let earliness_weight = if is_critical { 12.0 } else { 6.0 };
    let earliness_score = (1.0 - progress.clamp(0.0, 1.0)) * earliness_weight;

    let deadline_penalty = if let Some(dl) = effective_deadline_ms {
        if ctx.candidate_block.end_ms > dl {
            let late_hours = (ctx.candidate_block.end_ms - dl) as f64 / 3_600_000.0;
            -(200.0 + late_hours * 25.0)
        } else {
            let cushion_hours = (dl - ctx.candidate_block.end_ms) as f64 / 3_600_000.0;
            (cushion_hours.min(48.0) / 48.0) * 5.0
        }
    } else {
        0.0
    };

    circadian_score + packing_delta + affinity_bonus + earliness_score + deadline_penalty
}

pub fn average_focus_over_block(
    block: TimeInterval,
    focus_policy: &FocusBlockPolicy,
    zone: &TimeZone,
) -> f64 {
    let step_ms = 15 * 60_000i64;
    let mut t = block.start_ms;
    let mut sum = 0.0;
    let mut samples = 0usize;
    while t < block.end_ms {
        let mid = (t + (step_ms / 2)).min(block.end_ms - 1).max(block.start_ms);
        if let Ok(ts) = jiff::Timestamp::from_millisecond(mid) {
            let hour = ts.to_zoned(zone.clone()).hour().clamp(0, 23) as usize;
            sum += focus_policy.hourly_focus_curve[hour].clamp(0.0, 1.0);
            samples += 1;
        }
        t = t.saturating_add(step_ms);
    }
    if samples == 0 {
        0.5
    } else {
        sum / (samples as f64)
    }
}
