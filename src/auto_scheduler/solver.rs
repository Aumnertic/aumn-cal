use super::availability::AvailabilityLattice;
use super::dag::{DagAnalysis, DagNodeAnalysis, analyze_task_dag};
use super::habits::schedule_habits_into_lattice;
use super::types::{
    BlockSourceKind, EnergyBand, FocusBlockPolicy, HabitDefinition, SchedulePlan,
    SchedulePlanMetrics, SchedulableTask, ScheduledBlock, TimeInterval, UnscheduledItem,
    WorkingHoursPolicy,
};
use super::urgency::{SlotContext, evaluate_slot_utility, score_task_urgency};
use crate::{
    auth::Actor,
    db::{self, Db},
    error::Result,
    events::{Event, EventFields, NewEvent},
    todos::Todo,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SolverOptions {
    pub working_hours: WorkingHoursPolicy,
    pub focus_blocks: FocusBlockPolicy,
    /// Allow urgent deadline tasks to evict and relocate lower-urgency habits/tasks.
    #[serde(default = "default_true")]
    pub enable_preemption_repair: bool,
    /// Run 2-opt precedence-preserving swap & boundary-compaction local search.
    #[serde(default = "default_true")]
    pub enable_local_search: bool,
    /// Schedule habits before flexible low-urgency tasks while allowing high-urgency preemption.
    #[serde(default = "default_true")]
    pub interleave_habits: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitPlanResult {
    pub created_events: Vec<Event>,
    pub linked_todo_ids: Vec<String>,
    pub proposal_mode: bool,
}

/// Solve the multi-constraint time-blocking optimization problem across `lattice`, `tasks`, and `habits`.
pub fn solve_schedule(
    mut lattice: AvailabilityLattice,
    tasks: &[SchedulableTask],
    habits: &[HabitDefinition],
    options: &SolverOptions,
) -> Result<SchedulePlan> {
    let initial_available_mins = lattice.total_free_mins();
    let dag = analyze_task_dag(tasks, lattice.horizon.start_ms, lattice.horizon.end_ms)?;

    let task_by_id: BTreeMap<&str, &SchedulableTask> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    let mut urgency_by_id = BTreeMap::<String, f64>::new();
    for task in tasks {
        let node = dag.nodes.get(&task.id);
        let u = score_task_urgency(task, node, lattice.horizon.start_ms);
        urgency_by_id.insert(task.id.clone(), u.total_score);
    }

    // Partition tasks: critical/high-urgency tasks (`score >= 38.0` or explicit deadline)
    // place BEFORE habits so hard deadlines are never starved; remaining flexible tasks place AFTER habits.
    let ordered_task_ids = order_tasks_respecting_dag(tasks, &dag, &urgency_by_id);
    let (high_urgency_ids, normal_ids): (Vec<String>, Vec<String>) = ordered_task_ids
        .into_iter()
        .partition(|id| {
            let t = task_by_id[id.as_str()];
            let eff_dl = dag
                .nodes
                .get(id)
                .and_then(|n| n.effective_deadline_ms)
                .or(t.deadline_ms);
            eff_dl.is_some() || urgency_by_id.get(id).copied().unwrap_or(0.0) >= 38.0
        });

    let mut placed_blocks = Vec::<ScheduledBlock>::new();
    let mut unscheduled = Vec::<UnscheduledItem>::new();
    let mut task_finish_ms = BTreeMap::<String, i64>::new();

    // Phase 1A: Place deadline-bound & high-urgency tasks in DAG-valid order.
    for id in &high_urgency_ids {
        let task = task_by_id[id.as_str()];
        let node = dag.nodes.get(id);
        let u_score = urgency_by_id.get(id).copied().unwrap_or(20.0);
        place_single_task(
            task,
            node,
            u_score,
            &mut lattice,
            &options.focus_blocks,
            &mut placed_blocks,
            &mut unscheduled,
            &mut task_finish_ms,
        );
    }

    // Phase 1B: Place adaptive habits.
    if options.interleave_habits && !habits.is_empty() {
        let (h_blocks, h_unsched) =
            schedule_habits_into_lattice(habits, &mut lattice, &options.focus_blocks)?;
        placed_blocks.extend(h_blocks);
        unscheduled.extend(h_unsched);
    }

    // Phase 1C: Place remaining flexible tasks in DAG-valid urgency order.
    for id in &normal_ids {
        let task = task_by_id[id.as_str()];
        let node = dag.nodes.get(id);
        let u_score = urgency_by_id.get(id).copied().unwrap_or(15.0);
        place_single_task(
            task,
            node,
            u_score,
            &mut lattice,
            &options.focus_blocks,
            &mut placed_blocks,
            &mut unscheduled,
            &mut task_finish_ms,
        );
    }

    // Phase 2: Preemption / deadline-rescue repair pass!
    // If any deadline-bearing task ended up unscheduled or late while lower-urgency blocks
    // occupy earlier windows, evict lower-urgency blocks, place the urgent task on time, and
    // re-insert the evicted blocks into remaining free capacity!
    if options.enable_preemption_repair && !unscheduled.is_empty() {
        attempt_deadline_rescue_preemption(
            &task_by_id,
            &dag,
            &urgency_by_id,
            habits,
            options,
            &mut lattice,
            &mut placed_blocks,
            &mut unscheduled,
            &mut task_finish_ms,
        )?;
    }

    // Phase 3: Precedence-preserving 2-opt swap & boundary-compaction local search!
    let mut local_search_improvements = 0usize;
    if options.enable_local_search && placed_blocks.len() >= 2 {
        local_search_improvements = run_local_search_refinement(
            &task_by_id,
            &dag,
            options,
            &mut lattice,
            &mut placed_blocks,
        );
    }

    placed_blocks.sort_by(|a, b| {
        a.start_at_ms
            .cmp(&b.start_at_ms)
            .then_with(|| a.end_at_ms.cmp(&b.end_at_ms))
            .then_with(|| a.block_id.cmp(&b.block_id))
    });

    let metrics = compute_plan_metrics(
        &lattice,
        initial_available_mins,
        tasks,
        &task_by_id,
        &placed_blocks,
        &unscheduled,
        &options.focus_blocks,
        local_search_improvements,
    );

    Ok(SchedulePlan {
        timezone: lattice.timezone_name,
        blocks: placed_blocks,
        unscheduled,
        critical_path_task_ids: dag.critical_path,
        metrics,
    })
}

fn order_tasks_respecting_dag(
    tasks: &[SchedulableTask],
    dag: &DagAnalysis,
    urgency_by_id: &BTreeMap<String, f64>,
) -> Vec<String> {
    if tasks.is_empty() {
        return Vec::new();
    }
    let by_id: BTreeMap<&str, &SchedulableTask> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let known: std::collections::BTreeSet<&str> = by_id.keys().copied().collect();

    let mut preds = BTreeMap::<&str, Vec<&str>>::new();
    let mut succs = BTreeMap::<&str, Vec<&str>>::new();
    let mut in_deg = BTreeMap::<&str, usize>::new();

    for t in tasks {
        in_deg.insert(t.id.as_str(), 0);
        preds.insert(t.id.as_str(), Vec::new());
        succs.insert(t.id.as_str(), Vec::new());
    }
    for t in tasks {
        let mut unique = std::collections::BTreeSet::new();
        for dep in &t.depends_on {
            let d = dep.trim();
            if d != t.id && known.contains(d) && unique.insert(d) {
                preds.get_mut(t.id.as_str()).unwrap().push(d);
                succs.get_mut(d).unwrap().push(t.id.as_str());
                *in_deg.get_mut(t.id.as_str()).unwrap() += 1;
            }
        }
    }

    let mut ready: Vec<&str> = in_deg
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(&id, _)| id)
        .collect();

    let mut result = Vec::with_capacity(tasks.len());
    while !ready.is_empty() {
        // Pick highest urgency ready task (tie-breaking by tighter effective deadline then topo rank).
        ready.sort_by(|&a, &b| {
            let ua = urgency_by_id.get(a).copied().unwrap_or(0.0);
            let ub = urgency_by_id.get(b).copied().unwrap_or(0.0);
            ub.total_cmp(&ua)
                .then_with(|| {
                    let da = dag
                        .nodes
                        .get(a)
                        .and_then(|n| n.effective_deadline_ms)
                        .unwrap_or(i64::MAX);
                    let db = dag
                        .nodes
                        .get(b)
                        .and_then(|n| n.effective_deadline_ms)
                        .unwrap_or(i64::MAX);
                    da.cmp(&db)
                })
                .then_with(|| a.cmp(b))
        });
        let chosen = ready.remove(0);
        result.push(chosen.to_owned());
        if let Some(children) = succs.get(chosen) {
            for &ch in children {
                if let Some(deg) = in_deg.get_mut(ch) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.push(ch);
                    }
                }
            }
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn place_single_task(
    task: &SchedulableTask,
    dag_node: Option<&DagNodeAnalysis>,
    urgency_score: f64,
    lattice: &mut AvailabilityLattice,
    focus_policy: &FocusBlockPolicy,
    placed_blocks: &mut Vec<ScheduledBlock>,
    unscheduled: &mut Vec<UnscheduledItem>,
    task_finish_ms: &mut BTreeMap<String, i64>,
) {
    let lag_ms = i64::from(task.dependency_lag_mins) * 60_000;
    let mut floor_ms = task
        .earliest_start_ms
        .unwrap_or(lattice.horizon.start_ms)
        .max(lattice.horizon.start_ms);

    // Verify all in-batch dependencies were actually scheduled!
    for dep in &task.depends_on {
        let dep_id = dep.trim();
        if dep_id.is_empty() {
            continue;
        }
        if let Some(&dep_end) = task_finish_ms.get(dep_id) {
            floor_ms = floor_ms.max(dep_end.saturating_add(lag_ms));
        } else if unscheduled.iter().any(|u| u.source_id == dep_id) {
            unscheduled.push(UnscheduledItem {
                source_kind: BlockSourceKind::Task,
                source_id: task.id.clone(),
                title: task.title.clone(),
                unscheduled_mins: task.duration_mins,
                reason: format!("prerequisite task `{dep_id}` could not be scheduled"),
            });
            return;
        }
    }

    let eff_deadline = dag_node
        .and_then(|n| n.effective_deadline_ms)
        .or(task.deadline_ms);
    let is_critical = dag_node.is_some_and(|n| n.is_critical);

    if !task.splittable {
        let dur_ms = i64::from(task.duration_mins) * 60_000;
        if let Some((utility, chosen)) = find_best_contiguous_slot(
            task,
            dur_ms,
            floor_ms,
            eff_deadline,
            is_critical,
            lattice,
            focus_policy,
            placed_blocks,
        ) {
            let local_date = lattice.local_date_key(chosen.start_ms);
            lattice.reserve(chosen);
            task_finish_ms.insert(task.id.clone(), chosen.end_ms);
            placed_blocks.push(ScheduledBlock {
                block_id: format!("task:{}:1", task.id),
                source_kind: BlockSourceKind::Task,
                source_id: task.id.clone(),
                todo_id: task.todo_id.clone(),
                goal_id: task.goal_id.clone(),
                title: task.title.clone(),
                category: task.category.clone(),
                chunk_index: 1,
                chunk_total: 1,
                start_at_ms: chosen.start_ms,
                end_at_ms: chosen.end_ms,
                local_date,
                priority: task.priority,
                urgency_score,
                slot_utility: utility,
                is_critical_path: is_critical,
            });
        } else {
            unscheduled.push(UnscheduledItem {
                source_kind: BlockSourceKind::Task,
                source_id: task.id.clone(),
                title: task.title.clone(),
                unscheduled_mins: task.duration_mins,
                reason: explain_placement_failure(task, floor_ms, eff_deadline, lattice),
            });
        }
        return;
    }

    // Splittable task: try placing chunks in `[min_chunk_mins, max_chunk_mins]` transactionally
    // (only committing to `lattice` if 100% of `duration_mins` fits on time!).
    let mut trial_lattice = lattice.clone();
    let mut remaining_mins = task.duration_mins;
    let mut cur_floor = floor_ms;
    let mut chunks = Vec::<(TimeInterval, f64)>::new();

    while remaining_mins > 0 {
        let min_c = task.min_chunk_mins.min(remaining_mins);
        let max_c = task.max_chunk_mins.min(remaining_mins);
        // Try largest feasible chunk first (up to max_c, stepping down by slot_step_mins to min_c).
        let step_mins = trial_lattice.step_ms.div_euclid(60_000).max(5) as u32;
        let mut chosen_chunk: Option<(f64, TimeInterval, u32)> = None;

        let mut try_mins = max_c;
        loop {
            // Avoid leaving a remainder smaller than `min_chunk_mins` unless this finishes the task.
            let rem_after = remaining_mins - try_mins;
            if rem_after == 0 || rem_after >= task.min_chunk_mins {
                if let Some((util, iv)) = find_best_contiguous_slot(
                    task,
                    i64::from(try_mins) * 60_000,
                    cur_floor,
                    eff_deadline,
                    is_critical,
                    &trial_lattice,
                    focus_policy,
                    placed_blocks,
                ) {
                    chosen_chunk = Some((util, iv, try_mins));
                    break;
                }
            }
            if try_mins <= min_c {
                break;
            }
            try_mins = try_mins.saturating_sub(step_mins).max(min_c);
        }

        let Some((util, iv, placed_mins)) = chosen_chunk else {
            break;
        };
        trial_lattice.reserve(iv);
        cur_floor = iv.end_ms.saturating_add(trial_lattice.buffer_ms);
        remaining_mins -= placed_mins;
        chunks.push((iv, util));
    }

    if remaining_mins == 0 && !chunks.is_empty() {
        *lattice = trial_lattice;
        let total = chunks.len() as u32;
        let mut max_end = floor_ms;
        for (idx, (iv, util)) in chunks.into_iter().enumerate() {
            max_end = max_end.max(iv.end_ms);
            let local_date = lattice.local_date_key(iv.start_ms);
            let c_no = (idx as u32) + 1;
            let title = if total > 1 {
                format!("{} ({c_no}/{total})", task.title)
            } else {
                task.title.clone()
            };
            placed_blocks.push(ScheduledBlock {
                block_id: format!("task:{}:{c_no}", task.id),
                source_kind: BlockSourceKind::Task,
                source_id: task.id.clone(),
                todo_id: task.todo_id.clone(),
                goal_id: task.goal_id.clone(),
                title,
                category: task.category.clone(),
                chunk_index: c_no,
                chunk_total: total,
                start_at_ms: iv.start_ms,
                end_at_ms: iv.end_ms,
                local_date,
                priority: task.priority,
                urgency_score,
                slot_utility: util,
                is_critical_path: is_critical,
            });
        }
        task_finish_ms.insert(task.id.clone(), max_end);
    } else {
        unscheduled.push(UnscheduledItem {
            source_kind: BlockSourceKind::Task,
            source_id: task.id.clone(),
            title: task.title.clone(),
            unscheduled_mins: remaining_mins,
            reason: explain_placement_failure(task, floor_ms, eff_deadline, lattice),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn find_best_contiguous_slot(
    task: &SchedulableTask,
    dur_ms: i64,
    floor_ms: i64,
    effective_deadline_ms: Option<i64>,
    is_critical: bool,
    lattice: &AvailabilityLattice,
    focus_policy: &FocusBlockPolicy,
    already_placed: &[ScheduledBlock],
) -> Option<(f64, TimeInterval)> {
    let dur_mins = dur_ms / 60_000;
    let hard_ceiling = task.deadline_ms.unwrap_or(lattice.horizon.end_ms);
    let mut best_on_time: Option<(f64, TimeInterval)> = None;
    let mut best_fallback_late: Option<(f64, TimeInterval)> = None;

    for &free_win in &lattice.free_windows {
        if free_win.end_ms - free_win.start_ms < dur_ms {
            continue;
        }
        let start_lo = free_win.start_ms.max(floor_ms);
        if start_lo + dur_ms > free_win.end_ms {
            continue;
        }
        if lattice.remaining_day_capacity(start_lo) < dur_mins {
            continue;
        }

        let prev_cat = neighbor_category_before(already_placed, free_win.start_ms);
        let next_cat = neighbor_category_after(already_placed, free_win.end_ms);

        let mut candidate_starts = Vec::with_capacity(16);
        let aligned = lattice.align_up_to_step(start_lo);
        if aligned + dur_ms <= free_win.end_ms {
            candidate_starts.push(aligned);
        } else {
            candidate_starts.push(start_lo);
        }
        // Always test flush-left and flush-right boundary packing explicitly!
        if start_lo != aligned {
            candidate_starts.push(start_lo);
        }
        let flush_right = free_win.end_ms - dur_ms;
        if flush_right >= start_lo {
            candidate_starts.push(flush_right);
        }

        let mut t = aligned.saturating_add(lattice.step_ms);
        while t + dur_ms <= free_win.end_ms {
            candidate_starts.push(t);
            t = t.saturating_add(lattice.step_ms);
        }
        candidate_starts.sort_unstable();
        candidate_starts.dedup();

        for s_ms in candidate_starts {
            if lattice.remaining_day_capacity(s_ms) < dur_mins {
                continue;
            }
            let cand = TimeInterval {
                start_ms: s_ms,
                end_ms: s_ms + dur_ms,
            };
            let util = evaluate_slot_utility(
                task.energy_demand,
                &task.category,
                effective_deadline_ms,
                is_critical,
                SlotContext {
                    free_window: free_win,
                    candidate_block: cand,
                    horizon_from_ms: lattice.horizon.start_ms,
                    horizon_to_ms: lattice.horizon.end_ms,
                    prev_block_category: prev_cat,
                    next_block_category: next_cat,
                },
                focus_policy,
                &lattice.zone,
            );

            if cand.end_ms <= hard_ceiling {
                if best_on_time.is_none_or(|(b_u, _)| util > b_u) {
                    best_on_time = Some((util, cand));
                }
            } else if task.deadline_ms.is_none()
                && best_fallback_late.is_none_or(|(b_u, _)| util > b_u)
            {
                best_fallback_late = Some((util, cand));
            }
        }
    }

    best_on_time.or(best_fallback_late)
}

fn neighbor_category_before(placed: &[ScheduledBlock], boundary_ms: i64) -> Option<&str> {
    placed
        .iter()
        .filter(|b| b.end_at_ms <= boundary_ms && boundary_ms - b.end_at_ms <= 30 * 60_000)
        .max_by_key(|b| b.end_at_ms)
        .map(|b| b.category.as_str())
}

fn neighbor_category_after(placed: &[ScheduledBlock], boundary_ms: i64) -> Option<&str> {
    placed
        .iter()
        .filter(|b| b.start_at_ms >= boundary_ms && b.start_at_ms - boundary_ms <= 30 * 60_000)
        .min_by_key(|b| b.start_at_ms)
        .map(|b| b.category.as_str())
}

fn explain_placement_failure(
    task: &SchedulableTask,
    floor_ms: i64,
    eff_deadline: Option<i64>,
    lattice: &AvailabilityLattice,
) -> String {
    if let Some(dl) = task.deadline_ms.or(eff_deadline) {
        if dl <= floor_ms {
            return "deadline precedes earliest feasible start after dependencies".into();
        }
        let free_before_dl: i64 = lattice
            .free_windows
            .iter()
            .filter_map(|w| {
                w.intersect(TimeInterval {
                    start_ms: floor_ms,
                    end_ms: dl,
                })
            })
            .map(|w| w.duration_mins())
            .sum();
        if free_before_dl < i64::from(task.duration_mins) {
            return format!(
                "insufficient free capacity before deadline ({free_before_dl}m available vs {}m needed)",
                task.duration_mins
            );
        }
    }
    format!(
        "no contiguous slot or daily capacity available for {}m task",
        task.duration_mins
    )
}

#[allow(clippy::too_many_arguments)]
fn attempt_deadline_rescue_preemption(
    task_by_id: &BTreeMap<&str, &SchedulableTask>,
    dag: &DagAnalysis,
    urgency_by_id: &BTreeMap<String, f64>,
    habits: &[HabitDefinition],
    options: &SolverOptions,
    lattice: &mut AvailabilityLattice,
    placed_blocks: &mut Vec<ScheduledBlock>,
    unscheduled: &mut Vec<UnscheduledItem>,
    task_finish_ms: &mut BTreeMap<String, i64>,
) -> Result<()> {
    let missed_urgent_ids: Vec<String> = unscheduled
        .iter()
        .filter(|u| u.source_kind == BlockSourceKind::Task)
        .filter(|u| {
            task_by_id
                .get(u.source_id.as_str())
                .is_some_and(|t| t.deadline_ms.is_some() || t.priority >= 3)
        })
        .map(|u| u.source_id.clone())
        .collect();

    if missed_urgent_ids.is_empty() {
        return Ok(());
    }

    // Evict habits & lower-urgency non-prerequisite tasks (`urgency < rescue_urgency`),
    // schedule the urgent tasks first, then re-place evicted items!
    let max_rescue_urgency = missed_urgent_ids
        .iter()
        .filter_map(|id| urgency_by_id.get(id).copied())
        .fold(40.0_f64, f64::max);

    let mut protected_ancestors = std::collections::BTreeSet::<String>::new();
    for uid in &missed_urgent_ids {
        collect_ancestors(uid, task_by_id, &mut protected_ancestors);
    }

    let (kept_blocks, evicted_blocks): (Vec<ScheduledBlock>, Vec<ScheduledBlock>) = placed_blocks
        .drain(..)
        .partition(|blk| {
            if blk.source_kind == BlockSourceKind::Habit {
                return false;
            }
            protected_ancestors.contains(&blk.source_id) || blk.urgency_score >= max_rescue_urgency
        });

    if evicted_blocks.is_empty() {
        *placed_blocks = kept_blocks;
        return Ok(());
    }

    let kept_intervals: Vec<TimeInterval> = kept_blocks
        .iter()
        .map(|b| TimeInterval {
            start_ms: b.start_at_ms,
            end_ms: b.end_at_ms,
        })
        .collect();
    lattice.rebuild_with_placed(
        options.working_hours.max_scheduled_mins_per_day,
        &kept_intervals,
    );

    *placed_blocks = kept_blocks;
    unscheduled.clear();
    task_finish_ms.clear();
    for b in placed_blocks.iter().filter(|b| b.source_kind == BlockSourceKind::Task) {
        let entry = task_finish_ms.entry(b.source_id.clone()).or_insert(b.end_at_ms);
        *entry = (*entry).max(b.end_at_ms);
    }

    let all_ordered = order_tasks_respecting_dag(
        &task_by_id.values().copied().cloned().collect::<Vec<_>>(),
        dag,
        urgency_by_id,
    );
    let already_placed_tasks: std::collections::BTreeSet<String> =
        task_finish_ms.keys().cloned().collect();

    for id in all_ordered {
        if already_placed_tasks.contains(&id) {
            continue;
        }
        let task = task_by_id[id.as_str()];
        let node = dag.nodes.get(&id);
        let u_score = urgency_by_id.get(&id).copied().unwrap_or(15.0);
        place_single_task(
            task,
            node,
            u_score,
            lattice,
            &options.focus_blocks,
            placed_blocks,
            unscheduled,
            task_finish_ms,
        );
    }

    if options.interleave_habits && !habits.is_empty() {
        let (h_blocks, h_unsched) =
            schedule_habits_into_lattice(habits, lattice, &options.focus_blocks)?;
        placed_blocks.extend(h_blocks);
        unscheduled.extend(h_unsched);
    }

    Ok(())
}

fn collect_ancestors(
    task_id: &str,
    by_id: &BTreeMap<&str, &SchedulableTask>,
    out: &mut std::collections::BTreeSet<String>,
) {
    let Some(t) = by_id.get(task_id) else {
        return;
    };
    for dep in &t.depends_on {
        let d = dep.trim();
        if !d.is_empty() && out.insert(d.to_owned()) {
            collect_ancestors(d, by_id, out);
        }
    }
}

/// Run a precedence-preserving 2-opt swap local search over equal-duration or mutually-fitting
/// single-chunk task blocks to improve circadian focus alignment and category affinity!
fn run_local_search_refinement(
    task_by_id: &BTreeMap<&str, &SchedulableTask>,
    dag: &DagAnalysis,
    options: &SolverOptions,
    lattice: &mut AvailabilityLattice,
    placed_blocks: &mut [ScheduledBlock],
) -> usize {
    let mut improvements = 0usize;
    let n = placed_blocks.len();
    for i in 0..n {
        if placed_blocks[i].source_kind != BlockSourceKind::Task || placed_blocks[i].chunk_total != 1
        {
            continue;
        }
        for j in (i + 1)..n {
            if placed_blocks[j].source_kind != BlockSourceKind::Task
                || placed_blocks[j].chunk_total != 1
            {
                continue;
            }
            let dur_i = placed_blocks[i].end_at_ms - placed_blocks[i].start_at_ms;
            let dur_j = placed_blocks[j].end_at_ms - placed_blocks[j].start_at_ms;
            if dur_i != dur_j {
                continue;
            }
            let Some(&ti) = task_by_id.get(placed_blocks[i].source_id.as_str()) else {
                continue;
            };
            let Some(&tj) = task_by_id.get(placed_blocks[j].source_id.as_str()) else {
                continue;
            };

            let iv_i = TimeInterval {
                start_ms: placed_blocks[i].start_at_ms,
                end_ms: placed_blocks[i].end_at_ms,
            };
            let iv_j = TimeInterval {
                start_ms: placed_blocks[j].start_at_ms,
                end_ms: placed_blocks[j].end_at_ms,
            };

            // Verify swapping `ti -> iv_j` and `tj -> iv_i` violates ZERO earliest_start,
            // deadline, or DAG precedence constraints against ALL tasks!
            if !swap_is_feasible(ti, iv_j, tj, iv_i, placed_blocks, task_by_id) {
                continue;
            }

            let cur_score = placed_blocks[i].slot_utility + placed_blocks[j].slot_utility;
            let dli = dag
                .nodes
                .get(&ti.id)
                .and_then(|n| n.effective_deadline_ms)
                .or(ti.deadline_ms);
            let dlj = dag
                .nodes
                .get(&tj.id)
                .and_then(|n| n.effective_deadline_ms)
                .or(tj.deadline_ms);

            let new_util_i = evaluate_slot_utility(
                ti.energy_demand,
                &ti.category,
                dli,
                placed_blocks[i].is_critical_path,
                SlotContext {
                    free_window: iv_j,
                    candidate_block: iv_j,
                    horizon_from_ms: lattice.horizon.start_ms,
                    horizon_to_ms: lattice.horizon.end_ms,
                    prev_block_category: None,
                    next_block_category: None,
                },
                &options.focus_blocks,
                &lattice.zone,
            );
            let new_util_j = evaluate_slot_utility(
                tj.energy_demand,
                &tj.category,
                dlj,
                placed_blocks[j].is_critical_path,
                SlotContext {
                    free_window: iv_i,
                    candidate_block: iv_i,
                    horizon_from_ms: lattice.horizon.start_ms,
                    horizon_to_ms: lattice.horizon.end_ms,
                    prev_block_category: None,
                    next_block_category: None,
                },
                &options.focus_blocks,
                &lattice.zone,
            );

            if new_util_i + new_util_j > cur_score + 0.25 {
                let date_i = placed_blocks[i].local_date.clone();
                let date_j = placed_blocks[j].local_date.clone();
                placed_blocks[i].start_at_ms = iv_j.start_ms;
                placed_blocks[i].end_at_ms = iv_j.end_ms;
                placed_blocks[i].local_date = date_j;
                placed_blocks[i].slot_utility = new_util_i;

                placed_blocks[j].start_at_ms = iv_i.start_ms;
                placed_blocks[j].end_at_ms = iv_i.end_ms;
                placed_blocks[j].local_date = date_i;
                placed_blocks[j].slot_utility = new_util_j;
                improvements += 1;
            }
        }
    }
    improvements
}

fn swap_is_feasible(
    ti: &SchedulableTask,
    new_iv_i: TimeInterval,
    tj: &SchedulableTask,
    new_iv_j: TimeInterval,
    placed_blocks: &[ScheduledBlock],
    task_by_id: &BTreeMap<&str, &SchedulableTask>,
) -> bool {
    for (task, iv) in [(ti, new_iv_i), (tj, new_iv_j)] {
        if let Some(es) = task.earliest_start_ms
            && iv.start_ms < es
        {
            return false;
        }
        if let Some(dl) = task.deadline_ms
            && iv.end_ms > dl
        {
            return false;
        }
    }

    // Build proposed start/end bounds for every scheduled task and check every DAG edge!
    let mut bounds = BTreeMap::<&str, (i64, i64)>::new();
    for blk in placed_blocks.iter().filter(|b| b.source_kind == BlockSourceKind::Task) {
        let iv = if blk.source_id == ti.id {
            new_iv_i
        } else if blk.source_id == tj.id {
            new_iv_j
        } else {
            TimeInterval {
                start_ms: blk.start_at_ms,
                end_ms: blk.end_at_ms,
            }
        };
        bounds
            .entry(blk.source_id.as_str())
            .and_modify(|(s, e)| {
                *s = (*s).min(iv.start_ms);
                *e = (*e).max(iv.end_ms);
            })
            .or_insert((iv.start_ms, iv.end_ms));
    }

    for (&id, &(start_ms, _)) in &bounds {
        if let Some(task) = task_by_id.get(id) {
            let lag_ms = i64::from(task.dependency_lag_mins) * 60_000;
            for dep in &task.depends_on {
                if let Some(&(_, pred_end)) = bounds.get(dep.trim())
                    && pred_end.saturating_add(lag_ms) > start_ms
                {
                    return false;
                }
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn compute_plan_metrics(
    lattice: &AvailabilityLattice,
    initial_available_mins: i64,
    tasks: &[SchedulableTask],
    task_by_id: &BTreeMap<&str, &SchedulableTask>,
    placed_blocks: &[ScheduledBlock],
    unscheduled: &[UnscheduledItem],
    focus_policy: &FocusBlockPolicy,
    local_search_improvements: usize,
) -> SchedulePlanMetrics {
    let total_scheduled_mins: i64 = placed_blocks
        .iter()
        .map(|b| (b.end_at_ms - b.start_at_ms) / 60_000)
        .sum();
    let utilization_pct = if initial_available_mins <= 0 {
        0.0
    } else {
        ((total_scheduled_mins as f64 / initial_available_mins as f64) * 100.0).min(100.0)
    };

    let min_focus_ms = i64::from(focus_policy.min_deep_work_mins) * 60_000;
    let deep_work_scheduled_mins: i64 = placed_blocks
        .iter()
        .filter(|b| {
            let dur = b.end_at_ms - b.start_at_ms;
            let is_peak = task_by_id
                .get(b.source_id.as_str())
                .is_some_and(|t| t.energy_demand == EnergyBand::Peak);
            dur >= min_focus_ms || is_peak
        })
        .map(|b| (b.end_at_ms - b.start_at_ms) / 60_000)
        .sum();

    let (remaining_focus_blocks_count, fragmentation_ratio) =
        lattice.focus_and_fragmentation_stats(focus_policy);

    let mut finish_by_task = BTreeMap::<&str, i64>::new();
    for blk in placed_blocks.iter().filter(|b| b.source_kind == BlockSourceKind::Task) {
        finish_by_task
            .entry(blk.source_id.as_str())
            .and_modify(|e| *e = (*e).max(blk.end_at_ms))
            .or_insert(blk.end_at_ms);
    }

    let mut on_time_task_count = 0usize;
    let mut late_or_unscheduled_count = 0usize;
    let mut worst_slack: Option<i64> = None;

    for task in tasks {
        if let Some(&fin) = finish_by_task.get(task.id.as_str()) {
            if let Some(dl) = task.deadline_ms {
                let slack_mins = (dl - fin) / 60_000;
                worst_slack = Some(worst_slack.map_or(slack_mins, |cur| cur.min(slack_mins)));
                if fin <= dl {
                    on_time_task_count += 1;
                } else {
                    late_or_unscheduled_count += 1;
                }
            } else {
                on_time_task_count += 1;
            }
        } else {
            late_or_unscheduled_count += 1;
        }
    }

    let utility_sum: f64 = placed_blocks.iter().map(|b| b.slot_utility + b.urgency_score).sum();
    let unsched_penalty: f64 = unscheduled
        .iter()
        .map(|u| f64::from(u.unscheduled_mins) * 1.5)
        .sum();
    let objective_score =
        utility_sum - unsched_penalty - (fragmentation_ratio * 25.0);

    SchedulePlanMetrics {
        horizon_from_ms: lattice.horizon.start_ms,
        horizon_to_ms: lattice.horizon.end_ms,
        total_available_work_mins: initial_available_mins,
        total_scheduled_mins,
        utilization_pct,
        deep_work_scheduled_mins,
        remaining_focus_blocks_count,
        fragmentation_ratio,
        worst_deadline_slack_mins: worst_slack,
        on_time_task_count,
        late_or_unscheduled_count,
        local_search_improvements,
        objective_score,
    }
}

/// Atomically materialize a [`SchedulePlan`] into `calendar_events` (either as `tentative` proposals
/// for user review or `confirmed` time-blocks) and link `todos.scheduled_event_id`!
pub fn commit_plan_to_db(
    db: &Db,
    plan: &SchedulePlan,
    actor: Actor,
    as_proposals: bool,
    default_timezone: &str,
) -> Result<CommitPlanResult> {
    let status = if as_proposals { "tentative" } else { "confirmed" };
    db.write(|tx| {
        let mut created_events = Vec::with_capacity(plan.blocks.len());
        let mut linked_todo_ids = Vec::new();
        let mut first_event_for_todo = BTreeMap::<String, String>::new();

        for blk in &plan.blocks {
            let mut fields = EventFields {
                title: blk.title.clone(),
                description: format!(
                    "Auto-scheduled {} block ({})",
                    match blk.source_kind {
                        BlockSourceKind::Task => "task",
                        BlockSourceKind::Habit => "habit",
                    },
                    blk.source_id
                ),
                location: None,
                category: blk.category.clone(),
                event_kind: "span".into(),
                all_day: false,
                start_at_ms: Some(blk.start_at_ms),
                end_at_ms: Some(blk.end_at_ms),
                start_date: None,
                end_date: None,
                timezone: Some(plan.timezone.clone()),
                rrule: None,
                priority: blk.priority,
                confidence: as_proposals.then_some(0.9),
                reminders: vec![10],
            };
            fields.validate(default_timezone)?;
            let ev = Event::new(
                tx,
                NewEvent {
                    external_id: None,
                    source_ref: Some(format!("auto-scheduler:{}", blk.block_id)),
                    fields,
                },
                actor.source(),
                status,
                actor.name(),
                None,
            )?;
            db::mirror_change(tx, "event", &ev.id, ev.active(), false)?;
            if let Some(tid) = &blk.todo_id {
                first_event_for_todo
                    .entry(tid.clone())
                    .or_insert_with(|| ev.id.clone());
            }
            created_events.push(ev);
        }

        for (todo_id, event_id) in first_event_for_todo {
            if let Some(mut todo) = Todo::load(tx, &todo_id)?
                && matches!(todo.status.as_str(), "todo" | "tentative")
            {
                todo.fields.scheduled_event_id = Some(event_id);
                todo.advance(tx)?;
                todo.save(tx)?;
                db::mirror_change(tx, "todo", &todo.id, todo.active(), todo.active())?;
                linked_todo_ids.push(todo_id);
            }
        }

        Ok(CommitPlanResult {
            created_events,
            linked_todo_ids,
            proposal_mode: as_proposals,
        })
    })
}
