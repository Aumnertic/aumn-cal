pub mod availability;
pub mod dag;
pub mod habits;
pub mod schedule_dsl;
pub mod solver;
pub mod types;
pub mod urgency;
pub mod what_if;

use crate::{
    auth::Actor,
    db::Db,
    error::Result,
    goals::{self, GoalQuery},
    time,
    todos::{self, TodoQuery},
};
pub use availability::{AvailabilityLattice, DayBudget};
pub use dag::{DagAnalysis, DagNodeAnalysis, analyze_task_dag};
pub use habits::{
    HabitAnalytics, NewHabitRequest, create_habit, delete_habit, list_habits,
    parse_habit_cadence_shorthand, record_habit_completion, schedule_habits_into_lattice,
};
pub use schedule_dsl::{CompiledScheduleRule, compile_schedule_shorthand, describe_schedule_rule};
use serde::Deserialize;
pub use solver::{CommitPlanResult, SolverOptions, commit_plan_to_db, solve_schedule};
use std::collections::BTreeMap;
pub use types::{
    BlockSourceKind, EnergyBand, FocusBlockPolicy, HabitCadence, HabitDefinition, LocalClockRange,
    SchedulableTask, SchedulePlan, SchedulePlanMetrics, ScheduledBlock, TimeInterval,
    UnscheduledItem, WorkingHoursPolicy, merge_intervals, subtract_intervals,
};
pub use urgency::{SlotContext, TaskUrgencyScore, evaluate_slot_utility, score_task_urgency};
pub use what_if::{
    FeasibilityVerdict, RemediationSuggestion, WhatIfHypothetical, WhatIfSimulationReport,
    simulate_what_if,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanScheduleRequest {
    pub from_ms: i64,
    pub to_ms: i64,
    /// When true (default), automatically include unscheduled active `todos` from `cal.db`.
    #[serde(default = "default_true")]
    pub include_unscheduled_todos: bool,
    /// Default estimated minutes for `todos` lacking an explicit `[est:NNm]` tag in notes.
    #[serde(default = "default_todo_mins")]
    pub default_todo_duration_mins: u32,
    #[serde(default = "default_true")]
    pub include_stored_habits: bool,
    #[serde(default)]
    pub extra_tasks: Vec<SchedulableTask>,
    #[serde(default)]
    pub extra_habits: Vec<HabitDefinition>,
    #[serde(default)]
    pub options: SolverOptions,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitScheduleRequest {
    pub plan: PlanScheduleRequest,
    /// When true (default), commit blocks as `tentative` proposals; when false, commit `confirmed`.
    #[serde(default = "default_true")]
    pub as_proposals: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatIfRequest {
    pub from_ms: i64,
    pub to_ms: i64,
    #[serde(default = "default_true")]
    pub include_unscheduled_todos: bool,
    #[serde(default = "default_todo_mins")]
    pub default_todo_duration_mins: u32,
    #[serde(default = "default_true")]
    pub include_stored_habits: bool,
    #[serde(default)]
    pub base_tasks: Vec<SchedulableTask>,
    #[serde(default)]
    pub options: SolverOptions,
    pub hypothetical: WhatIfHypothetical,
}

fn default_true() -> bool {
    true
}
fn default_todo_mins() -> u32 {
    45
}

/// Build a [`SchedulePlan`] directly from `cal.db` (combining confirmed `events`, `workdays`,
/// unscheduled active `todos`, linked `goals` deficit weights, `scheduler_habits`, and ad-hoc `extra_tasks`).
pub fn build_plan_from_db(
    db: &Db,
    req: PlanScheduleRequest,
    default_timezone: &str,
) -> Result<SchedulePlan> {
    let lattice = AvailabilityLattice::from_db(
        db,
        default_timezone,
        req.from_ms,
        req.to_ms,
        &req.options.working_hours,
    )?;

    let mut tasks = req.extra_tasks;
    if req.include_unscheduled_todos {
        tasks.extend(load_unscheduled_todos_as_tasks(
            db,
            default_timezone,
            req.default_todo_duration_mins,
        )?);
    }

    let mut habits = req.extra_habits;
    if req.include_stored_habits {
        habits.extend(list_habits(db, true)?);
    }

    solve_schedule(lattice, &tasks, &habits, &req.options)
}

pub fn build_and_commit_from_db(
    db: &Db,
    req: CommitScheduleRequest,
    actor: Actor,
    default_timezone: &str,
) -> Result<(SchedulePlan, CommitPlanResult)> {
    let plan = build_plan_from_db(db, req.plan, default_timezone)?;
    let committed = commit_plan_to_db(db, &plan, actor, req.as_proposals, default_timezone)?;
    Ok((plan, committed))
}

pub fn run_what_if_from_db(
    db: &Db,
    req: WhatIfRequest,
    default_timezone: &str,
) -> Result<WhatIfSimulationReport> {
    let lattice = AvailabilityLattice::from_db(
        db,
        default_timezone,
        req.from_ms,
        req.to_ms,
        &req.options.working_hours,
    )?;
    let mut tasks = req.base_tasks;
    if req.include_unscheduled_todos {
        tasks.extend(load_unscheduled_todos_as_tasks(
            db,
            default_timezone,
            req.default_todo_duration_mins,
        )?);
    }
    let habits = if req.include_stored_habits {
        list_habits(db, true)?
    } else {
        Vec::new()
    };
    let mut notices = BTreeMap::new();
    for (d, b) in &lattice.day_budgets {
        if let Some(name) = &b.official_notice_name {
            notices.insert(d.clone(), (!b.is_working_day, name.clone()));
        }
    }
    simulate_what_if(
        default_timezone,
        req.from_ms,
        req.to_ms,
        &lattice.busy_windows,
        &notices,
        &tasks,
        &habits,
        &req.options,
        &req.hypothetical,
    )
}

fn load_unscheduled_todos_as_tasks(
    db: &Db,
    timezone_name: &str,
    default_duration_mins: u32,
) -> Result<Vec<SchedulableTask>> {
    let zone = time::zone(timezone_name)?;
    db.read(|conn| {
        let active_goals = goals::list(
            conn,
            &GoalQuery {
                status: Some("active".into()),
                ..Default::default()
            },
        )?;
        let mut goal_meta = BTreeMap::<String, (String, f64)>::new();
        for g in active_goals {
            let deficit = (100u8.saturating_sub(g.stats.computed_progress_pct) as f64) / 100.0;
            goal_meta.insert(g.id, (g.fields.category, deficit));
        }

        let open_todos = todos::list(
            conn,
            &TodoQuery {
                status: Some("todo".into()),
                ..Default::default()
            },
        )?;
        let open_ids: std::collections::BTreeSet<&str> =
            open_todos.iter().map(|t| t.id.as_str()).collect();

        let mut tasks = Vec::new();
        for td in &open_todos {
            if td.fields.scheduled_event_id.is_some() {
                continue;
            }
            let est_mins = parse_note_duration_tag(&td.fields.notes)
                .unwrap_or(default_duration_mins)
                .clamp(10, 480);
            let deadline_ms = if let Some(at) = td.fields.due_at_ms {
                Some(at)
            } else if let Some(d_str) = &td.fields.due_date {
                let d = time::date(d_str)?;
                let next_d = d.tomorrow().unwrap_or(d);
                time::midnight(next_d, &zone).ok()
            } else {
                None
            };
            let (cat, deficit) = td
                .fields
                .goal_id
                .as_ref()
                .and_then(|gid| goal_meta.get(gid))
                .cloned()
                .unwrap_or_else(|| ("general".into(), 0.0));
            let mut depends_on = Vec::new();
            // If this todo has unscheduled active child sub-todos, schedule children before parent!
            for other in &open_todos {
                if other.fields.parent_id.as_deref() == Some(td.id.as_str())
                    && other.fields.scheduled_event_id.is_none()
                    && open_ids.contains(other.id.as_str())
                {
                    depends_on.push(format!("todo:{}", other.id));
                }
            }
            let energy = if td.fields.priority >= 3 || est_mins >= 90 {
                EnergyBand::Peak
            } else if td.fields.priority <= 1 && est_mins <= 30 {
                EnergyBand::Low
            } else {
                EnergyBand::Steady
            };

            tasks.push(SchedulableTask {
                id: format!("todo:{}", td.id),
                todo_id: Some(td.id.clone()),
                goal_id: td.fields.goal_id.clone(),
                title: td.fields.title.clone(),
                category: cat,
                duration_mins: est_mins,
                splittable: est_mins >= 90,
                min_chunk_mins: 30,
                max_chunk_mins: 90,
                earliest_start_ms: None,
                deadline_ms,
                priority: td.fields.priority,
                energy_demand: energy,
                depends_on,
                dependency_lag_mins: 0,
                goal_deficit_boost: deficit,
            });
        }
        Ok(tasks)
    })
}

/// Extract optional inline duration tags like `[est:60m]` or `[90m]` from todo notes.
fn parse_note_duration_tag(notes: &str) -> Option<u32> {
    for raw_tok in notes.split(['[', ']']) {
        let tok = raw_tok.trim().to_ascii_lowercase();
        let num_str = tok
            .strip_prefix("est:")
            .unwrap_or(&tok)
            .strip_suffix("min")
            .or_else(|| tok.strip_prefix("est:").unwrap_or(&tok).strip_suffix('m'))?;
        if let Ok(mins) = num_str.trim().parse::<u32>()
            && (5..=1440).contains(&mins)
        {
            return Some(mins);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Actor,
        db::Db,
        todos::{self, NewTodo, TodoFields},
        workdays::{self, Day},
    };

    #[test]
    fn dag_rejects_cycles_and_propagates_critical_deadlines_and_priorities() {
        let mk = |id: &str, dur: u32, prio: u8, dl: Option<i64>, deps: Vec<&str>| SchedulableTask {
            id: id.into(),
            todo_id: None,
            goal_id: None,
            title: id.into(),
            category: "infra".into(),
            duration_mins: dur,
            splittable: false,
            min_chunk_mins: 30,
            max_chunk_mins: 120,
            earliest_start_ms: None,
            deadline_ms: dl,
            priority: prio,
            energy_demand: EnergyBand::Peak,
            depends_on: deps.into_iter().map(str::to_owned).collect(),
            dependency_lag_mins: 0,
            goal_deficit_boost: 0.0,
        };

        let cyclic = vec![
            mk("A", 30, 1, None, vec!["C"]),
            mk("B", 30, 1, None, vec!["A"]),
            mk("C", 30, 1, None, vec!["B"]),
        ];
        let err = analyze_task_dag(&cyclic, 0, 86_400_000).unwrap_err();
        assert!(err.to_string().contains("cyclic task dependency"));

        // Linear chain: low-priority `schema` blocks P3 urgent `deploy` due at t=4h
        let tasks = vec![
            mk("schema", 60, 1, None, vec![]),
            mk("migration", 60, 1, None, vec!["schema"]),
            mk("deploy", 60, 3, Some(4 * 3_600_000), vec!["migration"]),
        ];
        let dag = analyze_task_dag(&tasks, 0, 8 * 3_600_000).unwrap();
        assert_eq!(dag.topological_order, vec!["schema", "migration", "deploy"]);
        assert_eq!(dag.nodes["schema"].effective_priority, 3);
        assert_eq!(
            dag.nodes["schema"].effective_deadline_ms,
            Some(2 * 3_600_000)
        );
        assert_eq!(dag.nodes["schema"].transitive_dependent_count, 2);
    }

    #[test]
    fn solver_honors_workday_notices_splits_chunks_rescues_deadlines_and_commits_todos() {
        let db = Db::open(":memory:".as_ref()).unwrap();
        let tz = "Asia/Shanghai";
        let zone = time::zone(tz).unwrap();

        // Friday 2027-05-07 is marked an official holiday (休), while Saturday 2027-05-08 is a make-up workday (班)!
        workdays::replace(
            &db,
            2027,
            &[
                Day {
                    date: "2027-05-07".into(),
                    off_day: true,
                    name: "劳动节调休".into(),
                },
                Day {
                    date: "2027-05-08".into(),
                    off_day: false,
                    name: "劳动节补班".into(),
                },
            ],
        )
        .unwrap();

        // Add an unscheduled Todo with `[est:120m]` tag and due_date 2027-05-08
        let configured_lists = BTreeMap::from([(String::from("inbox"), String::from("@default"))]);
        let td = todos::create(
            &db,
            NewTodo {
                source_ref: None,
                external_id: None,
                fields: TodoFields {
                    list_slug: "inbox".into(),
                    parent_id: None,
                    title: "Write distributed consensus spec".into(),
                    notes: "Core design doc [est:120m]".into(),
                    due_date: Some("2027-05-08".into()),
                    due_at_ms: None,
                    scheduled_event_id: None,
                    goal_id: None,
                    tracked_item_id: None,
                    priority: 3,
                },
            },
            Actor::Human,
            false,
            &configured_lists,
        )
        .unwrap();

        // Register a 3x/week habit via shorthand DSL
        let habit = create_habit(
            &db,
            NewHabitRequest {
                title: "Evening Run".into(),
                category: "personal".into(),
                cadence: None,
                cadence_shorthand: Some("weekdays".into()),
                duration_mins: 45,
                preferred_window: LocalClockRange::hm(16, 30, 17, 45),
                flexibility_mins: 60,
                priority: 2,
                energy_demand: EnergyBand::Steady,
            },
        )
        .unwrap();
        let analytics = record_habit_completion(&db, &habit.id, "2027-05-06", Some(45), None).unwrap();
        assert_eq!(analytics.current_streak, 1);

        let from_ms = time::parse_in("2027-05-07T00:00:00", &zone).unwrap();
        let to_ms = time::parse_in("2027-05-10T00:00:00", &zone).unwrap();

        // Schedule across May 7 (Fri holiday) .. May 9 (Sun): only May 8 (Sat make-up workday) should have working shifts!
        let (plan, committed) = build_and_commit_from_db(
            &db,
            CommitScheduleRequest {
                plan: PlanScheduleRequest {
                    from_ms,
                    to_ms,
                    include_unscheduled_todos: true,
                    default_todo_duration_mins: 45,
                    include_stored_habits: false,
                    extra_tasks: vec![],
                    extra_habits: vec![],
                    options: SolverOptions::default(),
                },
                as_proposals: true,
            },
            Actor::Agent,
            tz,
        )
        .unwrap();

        assert!(plan.unscheduled.is_empty(), "{:?}", plan.unscheduled);
        assert!(!plan.blocks.is_empty());
        for blk in &plan.blocks {
            assert_eq!(
                blk.local_date, "2027-05-08",
                "holiday Fri May 7 and Sun May 9 must be skipped"
            );
        }
        assert_eq!(committed.linked_todo_ids, vec![td.id.clone()]);
        let refreshed_todo = db.read(|c| todos::Todo::get(c, &td.id)).unwrap();
        assert!(refreshed_todo.fields.scheduled_event_id.is_some());

        // Test What-If overload simulator & schedule DSL compiler
        let rule = compile_schedule_shorthand("every 2 weeks on tue,thu count 6").unwrap();
        let summary = describe_schedule_rule(&rule);
        assert!(summary.english_summary.contains("Every 2 weeks"));
        assert!(summary.chinese_summary.contains("每 2 周"));

        let what_if = run_what_if_from_db(
            &db,
            WhatIfRequest {
                from_ms,
                to_ms,
                include_unscheduled_todos: false,
                default_todo_duration_mins: 45,
                include_stored_habits: false,
                base_tasks: vec![SchedulableTask {
                    id: "backlog-1".into(),
                    todo_id: None,
                    goal_id: None,
                    title: "Refactor CSS".into(),
                    category: "general".into(),
                    duration_mins: 240,
                    splittable: false,
                    min_chunk_mins: 30,
                    max_chunk_mins: 120,
                    earliest_start_ms: None,
                    deadline_ms: None,
                    priority: 1,
                    energy_demand: EnergyBand::Low,
                    depends_on: vec![],
                    dependency_lag_mins: 0,
                    goal_deficit_boost: 0.0,
                }],
                options: SolverOptions::default(),
                hypothetical: WhatIfHypothetical {
                    extra_busy_intervals: vec![],
                    extra_tasks: vec![SchedulableTask {
                        id: "urgent-incident".into(),
                        todo_id: None,
                        goal_id: None,
                        title: "Hotfix Production DB".into(),
                        category: "infra".into(),
                        duration_mins: 240,
                        splittable: false,
                        min_chunk_mins: 30,
                        max_chunk_mins: 120,
                        earliest_start_ms: None,
                        deadline_ms: Some(time::parse_in("2027-05-08T18:00:00", &zone).unwrap()),
                        priority: 3,
                        energy_demand: EnergyBand::Peak,
                        depends_on: vec![],
                        dependency_lag_mins: 0,
                        goal_deficit_boost: 0.5,
                    }],
                    override_max_daily_mins: Some(300),
                },
            },
            tz,
        )
        .unwrap();

        assert_eq!(what_if.verdict, FeasibilityVerdict::OverloadedRecoverable);
        assert!(!what_if.remediation_suggestions.is_empty());
    }
}
