use super::contracts::{
    AgentWakeupEnvelope, WakeupSeverity, WakeupTriggerKind,
};
use super::outbox::enqueue_wakeup;
use crate::{
    db::{self, Db},
    error::Result,
    events::{self, EventQuery},
    goals::{self, GoalQuery},
    time,
    todos::{self, TodoQuery},
    tracking::{self, TrackingQuery},
    views::{self, FreeSlotsQuery},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadlineTier {
    Overdue,
    Critical1h,
    Urgent4h,
    CapacityCheck24h,
    HeadsUp72h,
}

impl DeadlineTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Overdue => "overdue",
            Self::Critical1h => "t_minus_1h",
            Self::Urgent4h => "t_minus_4h",
            Self::CapacityCheck24h => "t_minus_24h",
            Self::HeadsUp72h => "t_minus_72h",
        }
    }

    pub fn severity(self, capacity_shortfall: bool) -> WakeupSeverity {
        match self {
            Self::Overdue | Self::Critical1h => WakeupSeverity::Critical,
            Self::Urgent4h => WakeupSeverity::Urgent,
            Self::CapacityCheck24h if capacity_shortfall => WakeupSeverity::Urgent,
            Self::CapacityCheck24h => WakeupSeverity::Notice,
            Self::HeadsUp72h => WakeupSeverity::Info,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchdogScanOptions {
    /// Horizon in hours for upcoming deadline detection (default: 72).
    pub horizon_hours: Option<u32>,
    /// Days without updates before an active `TrackedItem` triggers a check-in alert (default: 5).
    pub stalled_tracking_days: Option<u32>,
    /// Enqueue generated alerts into `agent_wakeup_outbox` (default: true).
    #[serde(default = "default_true")]
    pub enqueue_outbox: bool,
    /// Optional reference timestamp override in epoch milliseconds (useful for deterministic evaluations).
    pub now_ms: Option<i64>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize)]
pub struct DeadlineAlert {
    pub entity_kind: &'static str,
    pub entity_id: String,
    pub title: String,
    pub tier: DeadlineTier,
    pub due_at_ms: i64,
    pub remaining_mins: i64,
    pub priority: u8,
    pub scheduled: bool,
    pub free_mins_before_due: Option<i64>,
    pub capacity_shortfall: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScheduleConflictAlert {
    pub first_id: String,
    pub first_title: String,
    pub second_id: String,
    pub second_title: String,
    pub overlap_start_ms: i64,
    pub overlap_mins: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GoalDriftAlert {
    pub goal_id: String,
    pub title: String,
    pub target_date: String,
    pub days_remaining: i64,
    pub computed_progress_pct: u8,
    pub expected_pace_pct: u8,
    pub deficit_pct: u8,
}

#[derive(Clone, Debug, Serialize)]
pub struct StalledTrackingAlert {
    pub item_id: String,
    pub title: String,
    pub current_state: String,
    pub days_since_update: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct WatchdogScanReport {
    pub evaluated_at_ms: i64,
    pub deadline_alerts: Vec<DeadlineAlert>,
    pub conflict_alerts: Vec<ScheduleConflictAlert>,
    pub goal_drift_alerts: Vec<GoalDriftAlert>,
    pub stalled_tracking_alerts: Vec<StalledTrackingAlert>,
    pub newly_enqueued_wakeups: usize,
}

/// Run a full proactive watchdog pass across upcoming/overdue deadlines (both `todos` and
/// `deadline`-kind `calendar_events`), 48-hour schedule overlaps, behind-pace `goals`, and
/// stalled `tracked_items`, optionally enqueuing deduplicated wakeups for `aumn-agent`!
pub fn run_watchdog_scan(
    db: &Db,
    opts: WatchdogScanOptions,
    timezone_name: &str,
) -> Result<WatchdogScanReport> {
    let now_ms = opts.now_ms.unwrap_or_else(db::now_ms);
    let zone = time::zone(timezone_name)?;
    let horizon_hours = opts.horizon_hours.unwrap_or(72).clamp(1, 336);
    let horizon_end_ms = now_ms.saturating_add(i64::from(horizon_hours) * 3_600_000);
    let stalled_days = opts.stalled_tracking_days.unwrap_or(5).clamp(1, 90);

    let mut report = WatchdogScanReport {
        evaluated_at_ms: now_ms,
        ..Default::default()
    };

    // 1. Scan open `todos` with `due_at_ms` or `due_date`.
    let open_todos = db.read(|conn| {
        todos::list(
            conn,
            &TodoQuery {
                status: Some("todo".into()),
                ..Default::default()
            },
        )
    })?;

    for td in open_todos {
        let Some(due_ms) = resolve_todo_due_ms(&td, &zone) else {
            continue;
        };
        if due_ms > horizon_end_ms {
            continue;
        }
        let rem_mins = (due_ms - now_ms) / 60_000;
        let Some(tier) = classify_deadline_tier(rem_mins) else {
            continue;
        };
        let is_scheduled = td.fields.scheduled_event_id.is_some();

        // For unscheduled todos due within 24h (not yet overdue), check actual free calendar capacity!
        let (free_before, shortfall) = if !is_scheduled && due_ms > now_ms + 15 * 60_000 && rem_mins <= 1_440 {
            let slots = views::free_slots(
                db,
                FreeSlotsQuery {
                    from_ms: now_ms,
                    to_ms: due_ms,
                    min_mins: 25,
                },
                timezone_name,
            )
            .map(|r| r.slots)
            .unwrap_or_default();
            let free_m: i64 = slots.iter().map(|s| (s.end_at_ms - s.start_at_ms) / 60_000).sum();
            (Some(free_m), free_m < 45)
        } else {
            (None, false)
        };

        report.deadline_alerts.push(DeadlineAlert {
            entity_kind: "todo",
            entity_id: td.id,
            title: td.fields.title,
            tier,
            due_at_ms: due_ms,
            remaining_mins: rem_mins,
            priority: td.fields.priority,
            scheduled: is_scheduled,
            free_mins_before_due: free_before,
            capacity_shortfall: shortfall,
        });
    }

    // 2. Scan confirmed `deadline`-kind `calendar_events` in `[now - 24h, horizon_end]`.
    let occs = events::range(
        db,
        &EventQuery::default(),
        now_ms.saturating_sub(24 * 3_600_000),
        horizon_end_ms,
    )?;
    for occ in &occs {
        if occ.event.fields.event_kind == "deadline" {
            let due_ms = occ.event.fields.start();
            let rem_mins = (due_ms - now_ms) / 60_000;
            if let Some(tier) = classify_deadline_tier(rem_mins) {
                report.deadline_alerts.push(DeadlineAlert {
                    entity_kind: "event",
                    entity_id: occ.event.id.clone(),
                    title: occ.event.fields.title.clone(),
                    tier,
                    due_at_ms: due_ms,
                    remaining_mins: rem_mins,
                    priority: occ.event.fields.priority,
                    scheduled: true,
                    free_mins_before_due: None,
                    capacity_shortfall: false,
                });
            }
        }
    }

    report.deadline_alerts.sort_by(|a, b| {
        a.remaining_mins
            .cmp(&b.remaining_mins)
            .then_with(|| b.priority.cmp(&a.priority))
    });

    // 3. Scan next 48 hours for overlapping double-booked confirmed timed events.
    let conflict_horizon = now_ms.saturating_add(48 * 3_600_000);
    let timed_upcoming: Vec<&events::Event> = occs
        .iter()
        .map(|o| &o.event)
        .filter(|e| {
            !e.fields.all_day
                && e.fields.end() > e.fields.start()
                && e.fields.end() > now_ms
                && e.fields.start() < conflict_horizon
        })
        .collect();
    for i in 0..timed_upcoming.len() {
        for j in (i + 1)..timed_upcoming.len() {
            let a = timed_upcoming[i];
            let b = timed_upcoming[j];
            let s = a.fields.start().max(b.fields.start());
            let e = a.fields.end().min(b.fields.end());
            if e > s {
                report.conflict_alerts.push(ScheduleConflictAlert {
                    first_id: a.id.clone(),
                    first_title: a.fields.title.clone(),
                    second_id: b.id.clone(),
                    second_title: b.fields.title.clone(),
                    overlap_start_ms: s,
                    overlap_mins: (e - s) / 60_000,
                });
            }
        }
    }

    // 4. Scan active `goals` with `target_date` for pace drift (`expected_pace - actual >= 20%`).
    let today_date = time::day_of(now_ms, &zone)?;
    let active_goals = db.read(|conn| {
        goals::list(
            conn,
            &GoalQuery {
                status: Some("active".into()),
                ..Default::default()
            },
        )
    })?;
    for g in active_goals {
        let Some(td_str) = &g.fields.target_date else {
            continue;
        };
        let Ok(target_d) = time::date(td_str) else {
            continue;
        };
        let Ok(created_d) = time::day_of(g.created_at_ms, &zone) else {
            continue;
        };
        let total_span_days = i64::from(
            created_d
                .until((jiff::Unit::Day, target_d))
                .map(|sp| sp.get_days())
                .unwrap_or(0),
        );
        let days_rem = i64::from(
            today_date
                .until((jiff::Unit::Day, target_d))
                .map(|sp| sp.get_days())
                .unwrap_or(0),
        );
        let expected_pct = if days_rem <= 0 {
            100u8
        } else if total_span_days <= 0 {
            50u8
        } else {
            let elapsed = (total_span_days - days_rem).clamp(0, total_span_days);
            ((elapsed * 100) / total_span_days).clamp(0, 100) as u8
        };
        let actual_pct = g.stats.computed_progress_pct;
        if expected_pct >= actual_pct.saturating_add(20) && days_rem <= 30 {
            report.goal_drift_alerts.push(GoalDriftAlert {
                goal_id: g.id,
                title: g.fields.title,
                target_date: td_str.clone(),
                days_remaining: days_rem,
                computed_progress_pct: actual_pct,
                expected_pace_pct: expected_pct,
                deficit_pct: expected_pct - actual_pct,
            });
        }
    }

    // 5. Scan active `tracked_items` for stalled timelines.
    let stalled_cutoff_ms = now_ms.saturating_sub(i64::from(stalled_days) * time::DAY_MS);
    let active_tracking = db.read(|conn| {
        tracking::list(
            conn,
            &TrackingQuery {
                status: Some("active".into()),
                ..Default::default()
            },
        )
    })?;
    for item in active_tracking {
        let last_ms = item.last_effective_at_ms.unwrap_or(item.updated_at_ms);
        if last_ms < stalled_cutoff_ms {
            let days_idle = (now_ms - last_ms) / time::DAY_MS;
            report.stalled_tracking_alerts.push(StalledTrackingAlert {
                item_id: item.id,
                title: item.fields.title,
                current_state: item.current_state,
                days_since_update: days_idle,
            });
        }
    }

    // 6. Enqueue deduplicated wakeup envelopes into `agent_wakeup_outbox` if requested.
    if opts.enqueue_outbox {
        for da in &report.deadline_alerts {
            let env = AgentWakeupEnvelope {
                wakeup_id: db::new_id(),
                dedup_key: format!(
                    "watchdog:deadline:{}:{}:{}",
                    da.entity_kind,
                    da.entity_id,
                    da.tier.as_str()
                ),
                source_service: "aumn-cal".into(),
                trigger_kind: WakeupTriggerKind::DeadlineWatchdog,
                severity: da.tier.severity(da.capacity_shortfall),
                headline: format!(
                    "[{}] {} ({}m remaining)",
                    da.tier.as_str().to_ascii_uppercase(),
                    da.title,
                    da.remaining_mins
                ),
                markdown_summary: format!(
                    "- **Item**: `{}` (`{}:{}`)\n- **Tier**: `{}` ({}m remaining)\n- **Scheduled**: `{}`{}",
                    da.title,
                    da.entity_kind,
                    da.entity_id,
                    da.tier.as_str(),
                    da.remaining_mins,
                    da.scheduled,
                    if da.capacity_shortfall {
                        "\n- **Warning**: Insufficient free calendar slots before deadline!"
                    } else {
                        ""
                    }
                ),
                entity_refs: vec![format!("{}:{}", da.entity_kind, da.entity_id)],
                payload: serde_json::to_value(da).unwrap_or_else(|_| json!({})),
                created_at_ms: now_ms,
            };
            if enqueue_wakeup(db, &env)? {
                report.newly_enqueued_wakeups += 1;
            }
        }

        for ca in &report.conflict_alerts {
            let (low_id, high_id) = if ca.first_id <= ca.second_id {
                (&ca.first_id, &ca.second_id)
            } else {
                (&ca.second_id, &ca.first_id)
            };
            let env = AgentWakeupEnvelope {
                wakeup_id: db::new_id(),
                dedup_key: format!("watchdog:conflict:{low_id}:{high_id}:{}", ca.overlap_start_ms),
                source_service: "aumn-cal".into(),
                trigger_kind: WakeupTriggerKind::ScheduleConflict,
                severity: WakeupSeverity::Urgent,
                headline: format!(
                    "Schedule overlap ({}m): {} vs {}",
                    ca.overlap_mins, ca.first_title, ca.second_title
                ),
                markdown_summary: format!(
                    "Confirmed events `{}` (`{}`) and `{}` (`{}`) overlap by **{} minutes**.",
                    ca.first_title, ca.first_id, ca.second_title, ca.second_id, ca.overlap_mins
                ),
                entity_refs: vec![format!("event:{}", ca.first_id), format!("event:{}", ca.second_id)],
                payload: serde_json::to_value(ca).unwrap_or_else(|_| json!({})),
                created_at_ms: now_ms,
            };
            if enqueue_wakeup(db, &env)? {
                report.newly_enqueued_wakeups += 1;
            }
        }

        for ga in &report.goal_drift_alerts {
            let env = AgentWakeupEnvelope {
                wakeup_id: db::new_id(),
                dedup_key: format!("watchdog:goal-drift:{}:{today_date}", ga.goal_id),
                source_service: "aumn-cal".into(),
                trigger_kind: WakeupTriggerKind::GoalPaceAlert,
                severity: WakeupSeverity::Notice,
                headline: format!(
                    "Goal behind pace (-{}%): {}",
                    ga.deficit_pct, ga.title
                ),
                markdown_summary: format!(
                    "Goal **{}** is at **{}%** vs **{}%** expected pace ({} days left until `{}`).",
                    ga.title,
                    ga.computed_progress_pct,
                    ga.expected_pace_pct,
                    ga.days_remaining,
                    ga.target_date
                ),
                entity_refs: vec![format!("goal:{}", ga.goal_id)],
                payload: serde_json::to_value(ga).unwrap_or_else(|_| json!({})),
                created_at_ms: now_ms,
            };
            if enqueue_wakeup(db, &env)? {
                report.newly_enqueued_wakeups += 1;
            }
        }

        for sa in &report.stalled_tracking_alerts {
            let env = AgentWakeupEnvelope {
                wakeup_id: db::new_id(),
                dedup_key: format!("watchdog:stalled-tracking:{}:{today_date}", sa.item_id),
                source_service: "aumn-cal".into(),
                trigger_kind: WakeupTriggerKind::StalledTracking,
                severity: WakeupSeverity::Info,
                headline: format!("Stalled tracking ({}d idle): {}", sa.days_since_update, sa.title),
                markdown_summary: format!(
                    "Tracked item **{}** (`{}`) has had no update for **{} days** (state: `{}`).",
                    sa.title, sa.item_id, sa.days_since_update, sa.current_state
                ),
                entity_refs: vec![format!("tracking:{}", sa.item_id)],
                payload: serde_json::to_value(sa).unwrap_or_else(|_| json!({})),
                created_at_ms: now_ms,
            };
            if enqueue_wakeup(db, &env)? {
                report.newly_enqueued_wakeups += 1;
            }
        }
    }

    Ok(report)
}

fn resolve_todo_due_ms(td: &todos::Todo, zone: &jiff::tz::TimeZone) -> Option<i64> {
    if let Some(at) = td.fields.due_at_ms {
        return Some(at);
    }
    let d_str = td.fields.due_date.as_deref()?;
    let d = time::date(d_str).ok()?;
    let end_day = d.tomorrow().ok()?;
    // Pure due_date is due at 23:59:59.999 of that civil day (midnight of next day - 1ms).
    time::midnight(end_day, zone).ok().map(|m| m - 1)
}

fn classify_deadline_tier(remaining_mins: i64) -> Option<DeadlineTier> {
    if remaining_mins < 0 {
        // Alert overdue items up to 7 days past due.
        if remaining_mins >= -7 * 1_440 {
            Some(DeadlineTier::Overdue)
        } else {
            None
        }
    } else if remaining_mins <= 60 {
        Some(DeadlineTier::Critical1h)
    } else if remaining_mins <= 240 {
        Some(DeadlineTier::Urgent4h)
    } else if remaining_mins <= 1_440 {
        Some(DeadlineTier::CapacityCheck24h)
    } else if remaining_mins <= 4_320 {
        Some(DeadlineTier::HeadsUp72h)
    } else {
        None
    }
}
