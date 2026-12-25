use super::availability::AvailabilityLattice;
use super::solver::{SolverOptions, solve_schedule};
use super::types::{
    BlockSourceKind, HabitDefinition, LocalClockRange, SchedulePlan, SchedulableTask, TimeInterval,
};
use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatIfHypothetical {
    /// Hypothetical extra busy commitments (such as accepting a new meeting series).
    #[serde(default)]
    pub extra_busy_intervals: Vec<TimeInterval>,
    /// Hypothetical new tasks to evaluate before committing to them.
    #[serde(default)]
    pub extra_tasks: Vec<SchedulableTask>,
    /// Optional override of daily scheduled capacity cap.
    pub override_max_daily_mins: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeasibilityVerdict {
    FeasibleWithMargin,
    FeasibleTight,
    OverloadedRecoverable,
    InfeasibleHardConflict,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemediationSuggestion {
    pub action_kind: &'static str,
    pub target_id: Option<String>,
    pub description: String,
    pub recovered_mins: u32,
    pub restores_full_feasibility: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct WhatIfSimulationReport {
    pub verdict: FeasibilityVerdict,
    pub baseline_plan: SchedulePlan,
    pub simulated_plan: SchedulePlan,
    pub newly_missed_task_ids: Vec<String>,
    pub slack_erosion_mins: i64,
    pub focus_blocks_delta: i64,
    pub remediation_suggestions: Vec<RemediationSuggestion>,
}

/// Simulate a hypothetical commitment or scope addition against a baseline workload and
/// automatically synthesize minimum-disruption remediation options (such as deferring low-priority
/// backlog tasks, enabling task chunk splitting, or adding bounded evening overtime) when overloaded!
#[allow(clippy::too_many_arguments)]
pub fn simulate_what_if(
    timezone_name: &str,
    from_ms: i64,
    to_ms: i64,
    base_busy: &[TimeInterval],
    workday_notices: &BTreeMap<String, (bool, String)>,
    base_tasks: &[SchedulableTask],
    habits: &[HabitDefinition],
    options: &SolverOptions,
    hypothetical: &WhatIfHypothetical,
) -> Result<WhatIfSimulationReport> {
    let base_lattice = AvailabilityLattice::build(
        timezone_name,
        from_ms,
        to_ms,
        &options.working_hours,
        base_busy,
        workday_notices,
    )?;
    let baseline_plan = solve_schedule(base_lattice, base_tasks, habits, options)?;

    let mut sim_busy = base_busy.to_vec();
    sim_busy.extend(hypothetical.extra_busy_intervals.iter().copied());

    let mut sim_tasks = base_tasks.to_vec();
    sim_tasks.extend(hypothetical.extra_tasks.clone());

    let mut sim_options = options.clone();
    if let Some(cap) = hypothetical.override_max_daily_mins {
        sim_options.working_hours.max_scheduled_mins_per_day = cap;
    }

    let sim_lattice = AvailabilityLattice::build(
        timezone_name,
        from_ms,
        to_ms,
        &sim_options.working_hours,
        &sim_busy,
        workday_notices,
    )?;
    let simulated_plan = solve_schedule(sim_lattice, &sim_tasks, habits, &sim_options)?;

    let base_unsched: std::collections::BTreeSet<&str> = baseline_plan
        .unscheduled
        .iter()
        .filter(|u| u.source_kind == BlockSourceKind::Task)
        .map(|u| u.source_id.as_str())
        .collect();

    let newly_missed_task_ids: Vec<String> = simulated_plan
        .unscheduled
        .iter()
        .filter(|u| u.source_kind == BlockSourceKind::Task)
        .filter(|u| !base_unsched.contains(u.source_id.as_str()))
        .map(|u| u.source_id.clone())
        .collect();

    let base_slack = baseline_plan.metrics.worst_deadline_slack_mins.unwrap_or(240);
    let sim_slack = simulated_plan.metrics.worst_deadline_slack_mins.unwrap_or(240);
    let slack_erosion_mins = (base_slack - sim_slack).max(0);
    let focus_blocks_delta = (simulated_plan.metrics.remaining_focus_blocks_count as i64)
        - (baseline_plan.metrics.remaining_focus_blocks_count as i64);

    let mut suggestions = Vec::<RemediationSuggestion>::new();
    let has_missed_tasks = simulated_plan
        .unscheduled
        .iter()
        .any(|u| u.source_kind == BlockSourceKind::Task);

    if has_missed_tasks {
        // Test Remediation A: Enable chunk splitting (30m..90m) on unsplittable >= 60m tasks!
        let mut split_tasks = sim_tasks.clone();
        let mut changed_split = false;
        for t in &mut split_tasks {
            if !t.splittable && t.duration_mins >= 60 {
                t.splittable = true;
                t.min_chunk_mins = 30;
                t.max_chunk_mins = 90;
                changed_split = true;
            }
        }
        if changed_split {
            let lat = AvailabilityLattice::build(
                timezone_name,
                from_ms,
                to_ms,
                &sim_options.working_hours,
                &sim_busy,
                workday_notices,
            )?;
            if let Ok(plan) = solve_schedule(lat, &split_tasks, habits, &sim_options) {
                let rem_unsched: u32 = plan
                    .unscheduled
                    .iter()
                    .filter(|u| u.source_kind == BlockSourceKind::Task)
                    .map(|u| u.unscheduled_mins)
                    .sum();
                let cur_unsched: u32 = simulated_plan
                    .unscheduled
                    .iter()
                    .filter(|u| u.source_kind == BlockSourceKind::Task)
                    .map(|u| u.unscheduled_mins)
                    .sum();
                if rem_unsched < cur_unsched {
                    suggestions.push(RemediationSuggestion {
                        action_kind: "enable_task_splitting",
                        target_id: None,
                        description: "Split >=60m tasks into 30–90m chunks across fragmented gaps"
                            .into(),
                        recovered_mins: cur_unsched - rem_unsched,
                        restores_full_feasibility: rem_unsched == 0,
                    });
                }
            }
        }

        // Test Remediation B: Defer non-deadline low-priority (P0/P1) backlog tasks!
        let mut deferred_ids = Vec::new();
        let mut deferred_mins = 0u32;
        let filtered_tasks: Vec<SchedulableTask> = sim_tasks
            .iter()
            .filter(|t| {
                let can_defer = t.deadline_ms.is_none() && t.priority <= 1;
                if can_defer {
                    deferred_ids.push(t.id.clone());
                    deferred_mins += t.duration_mins;
                    false
                } else {
                    true
                }
            })
            .cloned()
            .collect();

        if !deferred_ids.is_empty() {
            let lat = AvailabilityLattice::build(
                timezone_name,
                from_ms,
                to_ms,
                &sim_options.working_hours,
                &sim_busy,
                workday_notices,
            )?;
            if let Ok(plan) = solve_schedule(lat, &filtered_tasks, habits, &sim_options) {
                let rem_unsched: u32 = plan
                    .unscheduled
                    .iter()
                    .filter(|u| u.source_kind == BlockSourceKind::Task)
                    .map(|u| u.unscheduled_mins)
                    .sum();
                suggestions.push(RemediationSuggestion {
                    action_kind: "defer_low_priority_backlog",
                    target_id: deferred_ids.first().cloned(),
                    description: format!(
                        "Defer {} low-priority non-deadline task(s) to next horizon",
                        deferred_ids.len()
                    ),
                    recovered_mins: deferred_mins,
                    restores_full_feasibility: rem_unsched == 0,
                });
            }
        }

        // Test Remediation C: Extend weekday working hours by +2h evening block (19:00-21:00) & +90m daily cap!
        let mut overtime_opts = sim_options.clone();
        overtime_opts.working_hours.max_scheduled_mins_per_day = overtime_opts
            .working_hours
            .max_scheduled_mins_per_day
            .saturating_add(120)
            .min(720);
        for day_idx in 0..5 {
            overtime_opts.working_hours.weekday_shifts[day_idx]
                .push(LocalClockRange::hm(19, 0, 21, 0));
        }
        let lat_ot = AvailabilityLattice::build(
            timezone_name,
            from_ms,
            to_ms,
            &overtime_opts.working_hours,
            &sim_busy,
            workday_notices,
        )?;
        if let Ok(plan) = solve_schedule(lat_ot, &sim_tasks, habits, &overtime_opts) {
            let rem_unsched: u32 = plan
                .unscheduled
                .iter()
                .filter(|u| u.source_kind == BlockSourceKind::Task)
                .map(|u| u.unscheduled_mins)
                .sum();
            let cur_unsched: u32 = simulated_plan
                .unscheduled
                .iter()
                .filter(|u| u.source_kind == BlockSourceKind::Task)
                .map(|u| u.unscheduled_mins)
                .sum();
            if rem_unsched < cur_unsched {
                suggestions.push(RemediationSuggestion {
                    action_kind: "bounded_evening_overtime",
                    target_id: None,
                    description:
                        "Add temporary 19:00–21:00 weekday sprint window (+120m daily cap)".into(),
                    recovered_mins: cur_unsched - rem_unsched,
                    restores_full_feasibility: rem_unsched == 0,
                });
            }
        }
    }

    let verdict = if !has_missed_tasks && sim_slack >= 60 {
        FeasibilityVerdict::FeasibleWithMargin
    } else if !has_missed_tasks {
        FeasibilityVerdict::FeasibleTight
    } else if suggestions.iter().any(|s| s.restores_full_feasibility) {
        FeasibilityVerdict::OverloadedRecoverable
    } else {
        FeasibilityVerdict::InfeasibleHardConflict
    };

    Ok(WhatIfSimulationReport {
        verdict,
        baseline_plan,
        simulated_plan,
        newly_missed_task_ids,
        slack_erosion_mins,
        focus_blocks_delta,
        remediation_suggestions: suggestions,
    })
}
