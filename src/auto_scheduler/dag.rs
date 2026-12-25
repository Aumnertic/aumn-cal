use super::types::SchedulableTask;
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DagNodeAnalysis {
    pub task_id: String,
    pub topo_rank: usize,
    /// Earliest possible start offset in milliseconds relative to `horizon_from_ms`.
    pub earliest_start_ms: i64,
    pub earliest_finish_ms: i64,
    /// Latest allowable start/finish before violating either own or downstream deadlines.
    pub latest_start_ms: i64,
    pub latest_finish_ms: i64,
    pub total_slack_ms: i64,
    pub free_slack_ms: i64,
    pub is_critical: bool,
    /// Maximum priority among self and all transitive dependents.
    pub effective_priority: u8,
    /// Tightest implied deadline propagated backward from downstream dependents.
    pub effective_deadline_ms: Option<i64>,
    pub transitive_dependent_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DagAnalysis {
    pub topological_order: Vec<String>,
    pub critical_path: Vec<String>,
    pub nodes: BTreeMap<String, DagNodeAnalysis>,
    pub makespan_ms: i64,
}

/// Validate a task dependency graph (detecting unknown dependencies or cycles with exact
/// cycle path diagnostics) and run Critical-Path Method (CPM) forward/backward passes plus
/// transitive priority and deadline propagation.
pub fn analyze_task_dag(
    tasks: &[SchedulableTask],
    horizon_from_ms: i64,
    horizon_to_ms: i64,
) -> Result<DagAnalysis> {
    if tasks.is_empty() {
        return Ok(DagAnalysis {
            topological_order: Vec::new(),
            critical_path: Vec::new(),
            nodes: BTreeMap::new(),
            makespan_ms: 0,
        });
    }

    let mut by_id = BTreeMap::<String, &SchedulableTask>::new();
    for task in tasks {
        task.validate()?;
        if by_id.insert(task.id.clone(), task).is_some() {
            return Err(Error::invalid(format!(
                "duplicate task id `{}` in scheduler input",
                task.id
            )));
        }
    }

    let mut in_degree = BTreeMap::<String, usize>::new();
    let mut dependents = BTreeMap::<String, Vec<String>>::new();
    let mut clean_preds = BTreeMap::<String, Vec<String>>::new();

    for task in tasks {
        in_degree.entry(task.id.clone()).or_insert(0);
        dependents.entry(task.id.clone()).or_default();
        let mut seen = BTreeSet::new();
        let mut preds = Vec::new();
        for dep in &task.depends_on {
            let dep_id = dep.trim();
            if dep_id.is_empty() {
                continue;
            }
            if dep_id == task.id {
                return Err(Error::invalid(format!(
                    "task `{}` cannot depend on itself",
                    task.id
                )));
            }
            // Ignore external/already-completed dependency IDs not in the active batch,
            // or enforce if present in by_id.
            if !by_id.contains_key(dep_id) {
                continue;
            }
            if seen.insert(dep_id.to_owned()) {
                preds.push(dep_id.to_owned());
                *in_degree.entry(task.id.clone()).or_insert(0) += 1;
                dependents
                    .entry(dep_id.to_owned())
                    .or_default()
                    .push(task.id.clone());
            }
        }
        clean_preds.insert(task.id.clone(), preds);
    }

    // Deterministic Kahn topological sort (tie-breaking by earliest deadline then higher priority).
    let mut ready = Vec::<String>::new();
    for (id, &deg) in &in_degree {
        if deg == 0 {
            ready.push(id.clone());
        }
    }
    let sort_ready = |queue: &mut Vec<String>| {
        queue.sort_by(|a, b| {
            let ta = by_id[a];
            let tb = by_id[b];
            let da = ta.deadline_ms.unwrap_or(i64::MAX);
            let db = tb.deadline_ms.unwrap_or(i64::MAX);
            da.cmp(&db)
                .then_with(|| tb.priority.cmp(&ta.priority))
                .then_with(|| a.cmp(b))
        });
    };
    sort_ready(&mut ready);

    let mut topo = Vec::with_capacity(tasks.len());
    let mut working_deg = in_degree.clone();
    let mut queue = VecDeque::from(ready);

    while let Some(curr) = queue.pop_front() {
        topo.push(curr.clone());
        let mut newly_ready = Vec::new();
        if let Some(succs) = dependents.get(&curr) {
            for succ in succs {
                if let Some(deg) = working_deg.get_mut(succ) {
                    *deg -= 1;
                    if *deg == 0 {
                        newly_ready.push(succ.clone());
                    }
                }
            }
        }
        if !newly_ready.is_empty() {
            let mut combined: Vec<String> = queue.drain(..).collect();
            combined.extend(newly_ready);
            sort_ready(&mut combined);
            queue = VecDeque::from(combined);
        }
    }

    if topo.len() != tasks.len() {
        let cycle_path = trace_cycle(&by_id, &clean_preds, &working_deg);
        return Err(Error::invalid(format!(
            "cyclic task dependency detected: {}",
            cycle_path.join(" -> ")
        )));
    }

    // Forward pass: compute Earliest Start (ES) and Earliest Finish (EF).
    let mut es_map = BTreeMap::<String, i64>::new();
    let mut ef_map = BTreeMap::<String, i64>::new();

    for id in &topo {
        let task = by_id[id];
        let own_floor = task
            .earliest_start_ms
            .unwrap_or(horizon_from_ms)
            .max(horizon_from_ms);
        let lag_ms = i64::from(task.dependency_lag_mins) * 60_000;
        let pred_floor = clean_preds[id]
            .iter()
            .filter_map(|p| ef_map.get(p).copied())
            .map(|ef| ef.saturating_add(lag_ms))
            .max()
            .unwrap_or(horizon_from_ms);
        let es = own_floor.max(pred_floor);
        let dur_ms = i64::from(task.duration_mins) * 60_000;
        let ef = es.saturating_add(dur_ms);
        es_map.insert(id.clone(), es);
        ef_map.insert(id.clone(), ef);
    }

    let project_end_ms = ef_map
        .values()
        .copied()
        .max()
        .unwrap_or(horizon_from_ms)
        .max(horizon_to_ms);

    // Backward pass: compute Latest Finish (LF), Latest Start (LS), propagated deadlines,
    // effective priorities, and transitive dependent counts.
    let mut lf_map = BTreeMap::<String, i64>::new();
    let mut ls_map = BTreeMap::<String, i64>::new();
    let mut eff_prio = BTreeMap::<String, u8>::new();
    let mut eff_deadline = BTreeMap::<String, Option<i64>>::new();
    let mut desc_sets = BTreeMap::<String, BTreeSet<String>>::new();

    for id in topo.iter().rev() {
        let task = by_id[id];
        let dur_ms = i64::from(task.duration_mins) * 60_000;
        let succs = &dependents[id];

        let mut lf = task.deadline_ms.unwrap_or(project_end_ms);
        let mut prop_dl = task.deadline_ms;
        let mut max_p = task.priority;
        let mut all_desc = BTreeSet::<String>::new();

        for succ_id in succs {
            let succ_task = by_id[succ_id];
            let succ_lag = i64::from(succ_task.dependency_lag_mins) * 60_000;
            let succ_ls = ls_map[succ_id].saturating_sub(succ_lag);
            lf = lf.min(succ_ls);

            if let Some(succ_dl) = eff_deadline[succ_id] {
                let succ_dur = i64::from(succ_task.duration_mins) * 60_000;
                let implied = succ_dl.saturating_sub(succ_dur).saturating_sub(succ_lag);
                prop_dl = Some(prop_dl.map_or(implied, |cur| cur.min(implied)));
            }
            max_p = max_p.max(eff_prio[succ_id]);
            all_desc.insert(succ_id.clone());
            if let Some(sub) = desc_sets.get(succ_id) {
                all_desc.extend(sub.iter().cloned());
            }
        }

        let ls = lf.saturating_sub(dur_ms);
        lf_map.insert(id.clone(), lf);
        ls_map.insert(id.clone(), ls);
        eff_prio.insert(id.clone(), max_p);
        eff_deadline.insert(id.clone(), prop_dl);
        desc_sets.insert(id.clone(), all_desc);
    }

    let min_slack = topo
        .iter()
        .map(|id| ls_map[id] - es_map[id])
        .min()
        .unwrap_or(0);
    let critical_threshold = min_slack.max(0);

    let mut nodes = BTreeMap::new();
    let mut critical_path = Vec::new();

    for (rank, id) in topo.iter().enumerate() {
        let es = es_map[id];
        let ef = ef_map[id];
        let ls = ls_map[id];
        let lf = lf_map[id];
        let total_slack = ls - es;
        let free_slack = dependents[id]
            .iter()
            .map(|succ_id| {
                let lag = i64::from(by_id[succ_id].dependency_lag_mins) * 60_000;
                es_map[succ_id].saturating_sub(lag) - ef
            })
            .min()
            .unwrap_or(total_slack)
            .max(0);
        let is_critical = total_slack <= critical_threshold;
        if is_critical {
            critical_path.push(id.clone());
        }
        nodes.insert(
            id.clone(),
            DagNodeAnalysis {
                task_id: id.clone(),
                topo_rank: rank,
                earliest_start_ms: es,
                earliest_finish_ms: ef,
                latest_start_ms: ls,
                latest_finish_ms: lf,
                total_slack_ms: total_slack,
                free_slack_ms: free_slack,
                is_critical,
                effective_priority: eff_prio[id],
                effective_deadline_ms: eff_deadline[id],
                transitive_dependent_count: desc_sets[id].len(),
            },
        );
    }

    let makespan_ms = ef_map
        .values()
        .copied()
        .max()
        .unwrap_or(horizon_from_ms)
        .saturating_sub(horizon_from_ms);

    Ok(DagAnalysis {
        topological_order: topo,
        critical_path,
        nodes,
        makespan_ms,
    })
}

fn trace_cycle(
    by_id: &BTreeMap<String, &SchedulableTask>,
    preds: &BTreeMap<String, Vec<String>>,
    remaining_deg: &BTreeMap<String, usize>,
) -> Vec<String> {
    let blocked: BTreeSet<&str> = remaining_deg
        .iter()
        .filter(|(_, deg)| **deg > 0)
        .map(|(k, _)| k.as_str())
        .collect();
    let Some(&start) = blocked.iter().next() else {
        return vec!["unknown".into()];
    };

    // Walk backward through blocked predecessors until a vertex repeats, then reverse!
    let mut visited_index = BTreeMap::<&str, usize>::new();
    let mut chain = Vec::<&str>::new();
    let mut cur = start;
    loop {
        if let Some(&idx) = visited_index.get(cur) {
            let mut cycle: Vec<String> = chain[idx..]
                .iter()
                .rev()
                .map(|s| (*s).to_owned())
                .collect();
            cycle.push(cur.to_owned());
            let _ = by_id;
            return cycle;
        }
        visited_index.insert(cur, chain.len());
        chain.push(cur);
        match preds
            .get(cur)
            .and_then(|ps| ps.iter().find(|p| blocked.contains(p.as_str())))
        {
            Some(prev) => cur = prev.as_str(),
            None => {
                return chain.into_iter().map(str::to_owned).collect();
            }
        }
    }
}
