use super::contracts::{
    AgentWakeupEnvelope, WakeupSeverity, WakeupTriggerKind,
};
use crate::{
    auto_scheduler::habits::list_habits,
    db::{self, Db},
    error::Result,
    events::{self, EventQuery},
    goals::{self, GoalQuery},
    time,
    todos::{self, TodoQuery},
    tracking::{self, TrackingQuery},
    views::{self, FreeSlotsQuery},
    workdays,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BriefingEdition {
    Morning,
    Evening,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefingQuery {
    /// Optional civil date override (`YYYY-MM-DD`); defaults to current local day.
    pub date: Option<String>,
    /// Minimum contiguous free window minutes to highlight (default: 45).
    pub min_focus_slot_mins: Option<u32>,
    /// Stalled tracking threshold in days (default: 5).
    pub stalled_tracking_days: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BriefingConflictPair {
    pub first_event_id: String,
    pub first_title: String,
    pub second_event_id: String,
    pub second_title: String,
    pub overlap_mins: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BriefingEventEntry {
    pub id: String,
    pub title: String,
    pub category: String,
    pub all_day: bool,
    pub start_at_ms: i64,
    pub end_at_ms: i64,
    pub local_time_label: String,
    pub location: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BriefingTodoEntry {
    pub id: String,
    pub title: String,
    pub priority: u8,
    pub due_label: Option<String>,
    pub is_overdue: bool,
    pub scheduled: bool,
    pub goal_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BriefingGoalSnapshot {
    pub id: String,
    pub title: String,
    pub horizon: String,
    pub target_date: Option<String>,
    pub progress_pct: u8,
    pub open_todos: usize,
    pub active_tracking: usize,
}

#[derive(Debug, Serialize)]
pub struct ExecutiveBriefing {
    pub edition: BriefingEdition,
    pub date: String,
    pub timezone: String,
    pub is_working_day: bool,
    pub workday_label: String,
    pub today_events: Vec<BriefingEventEntry>,
    pub schedule_conflicts: Vec<BriefingConflictPair>,
    pub focus_windows: Vec<views::FreeSlot>,
    pub total_focus_mins: i64,
    pub urgent_todos: Vec<BriefingTodoEntry>,
    pub completed_today_count: usize,
    pub pending_proposals_count: usize,
    pub active_goals: Vec<BriefingGoalSnapshot>,
    pub stalled_tracking_titles: Vec<String>,
    pub active_habit_streaks: Vec<(String, u32)>,
    pub tomorrow_first_event: Option<BriefingEventEntry>,
    pub markdown: String,
}

impl ExecutiveBriefing {
    pub fn into_wakeup_envelope(&self, now_ms: i64) -> AgentWakeupEnvelope {
        let kind = match self.edition {
            BriefingEdition::Morning => WakeupTriggerKind::MorningBriefing,
            BriefingEdition::Evening => WakeupTriggerKind::EveningBriefing,
        };
        let edition_title = match self.edition {
            BriefingEdition::Morning => "Morning Briefing",
            BriefingEdition::Evening => "Evening Wrap-up",
        };
        let severity = if !self.schedule_conflicts.is_empty()
            || self.urgent_todos.iter().any(|t| t.is_overdue)
        {
            WakeupSeverity::Urgent
        } else {
            WakeupSeverity::Info
        };
        AgentWakeupEnvelope {
            wakeup_id: db::new_id(),
            dedup_key: format!("briefing:{}:{}", kind.as_str(), self.date),
            source_service: "aumn-cal".into(),
            trigger_kind: kind,
            severity,
            headline: format!("{} — {} ({})", edition_title, self.date, self.workday_label),
            markdown_summary: self.markdown.clone(),
            entity_refs: self
                .today_events
                .iter()
                .map(|e| format!("event:{}", e.id))
                .chain(self.urgent_todos.iter().map(|t| format!("todo:{}", t.id)))
                .take(16)
                .collect(),
            payload: serde_json::to_value(self).unwrap_or_else(|_| json!({})),
            created_at_ms: now_ms,
        }
    }
}

/// Generate a rich structured + Markdown executive briefing (`Morning` or `Evening`)
/// synthesizing `events`, `free_slots`, `workdays`, `todos`, tentative proposals, `goals`,
/// `tracking`, and `scheduler_habits`.
pub fn generate_briefing(
    db: &Db,
    edition: BriefingEdition,
    query: BriefingQuery,
    timezone_name: &str,
    now_ms: i64,
) -> Result<ExecutiveBriefing> {
    let zone = time::zone(timezone_name)?;
    let target_date = match &query.date {
        Some(d) => time::date(d)?,
        None => time::day_of(now_ms, &zone)?,
    };
    let next_date = target_date
        .tomorrow()
        .map_err(crate::error::Error::invalid)?;
    let day_after_next = next_date
        .tomorrow()
        .map_err(crate::error::Error::invalid)?;

    let day_start_ms = time::midnight(target_date, &zone)?;
    let day_end_ms = time::midnight(next_date, &zone)?;
    let tomorrow_end_ms = time::midnight(day_after_next, &zone)?;

    let date_str = target_date.to_string();
    let next_date_str = next_date.to_string();

    // 1. Official workday / holiday classification.
    let wd_notices =
        db.read(|conn| workdays::range(conn, Some(&date_str), Some(&next_date_str)))?;
    let is_weekend = matches!(
        target_date.weekday(),
        jiff::civil::Weekday::Saturday | jiff::civil::Weekday::Sunday
    );
    let (is_working_day, workday_label) = if let Some(notice) = wd_notices.first() {
        if notice.off_day {
            (false, format!("{} (休)", notice.name))
        } else {
            (true, format!("{} (调休上班)", notice.name))
        }
    } else if is_weekend {
        (false, "Weekend (周末)".into())
    } else {
        (true, "Workday (工作日)".into())
    };

    // 2. Confirmed events for today + overlap conflict scan.
    let raw_occurrences =
        events::range(db, &EventQuery::default(), day_start_ms, day_end_ms)?;
    let mut today_events = Vec::with_capacity(raw_occurrences.len());
    for occ in &raw_occurrences {
        today_events.push(format_event_entry(&occ.event, &zone));
    }
    let schedule_conflicts = detect_overlapping_events(&today_events);

    // 3. Focus windows within daytime hours (08:30..21:00 clamped to today).
    let focus_win_from = (day_start_ms + 8 * 3_600_000 + 30 * 60_000).min(day_end_ms - 60_000);
    let focus_win_to = (day_start_ms + 21 * 3_600_000).min(day_end_ms);
    let min_focus = query.min_focus_slot_mins.unwrap_or(45).clamp(15, 480);
    let focus_windows = if focus_win_to > focus_win_from {
        views::free_slots(
            db,
            FreeSlotsQuery {
                from_ms: focus_win_from,
                to_ms: focus_win_to,
                min_mins: min_focus,
            },
            timezone_name,
        )?
        .slots
    } else {
        Vec::new()
    };
    let total_focus_mins: i64 = focus_windows
        .iter()
        .map(|s| (s.end_at_ms - s.start_at_ms) / 60_000)
        .sum();

    // 4. Tomorrow's first timed commitment (crucial for Evening Wrap-up!).
    let tomorrow_occs =
        events::range(db, &EventQuery::default(), day_end_ms, tomorrow_end_ms)?;
    let tomorrow_first_event = tomorrow_occs
        .iter()
        .find(|o| !o.event.fields.all_day)
        .or_else(|| tomorrow_occs.first())
        .map(|o| format_event_entry(&o.event, &zone));

    // 5. Todos, completed count, tentative proposals, goals, and stalled tracking in one read snapshot.
    let stalled_cutoff_ms =
        now_ms.saturating_sub(i64::from(query.stalled_tracking_days.unwrap_or(5)) * time::DAY_MS);
    let horizon_72h_ms = day_start_ms.saturating_add(3 * time::DAY_MS);
    let horizon_72h_date = time::day_of(horizon_72h_ms, &zone)?.to_string();

    let (
        urgent_todos,
        completed_today_count,
        pending_proposals_count,
        active_goals,
        stalled_tracking_titles,
    ) = db.read(|conn| {
        let open_todos = todos::list(
            conn,
            &TodoQuery {
                status: Some("todo".into()),
                ..Default::default()
            },
        )?;
        let mut urgent = Vec::new();
        for td in open_todos {
            let is_overdue = if let Some(at) = td.fields.due_at_ms {
                at < now_ms
            } else if let Some(d) = &td.fields.due_date {
                d.as_str() < date_str.as_str()
            } else {
                false
            };
            let due_within_72h = if let Some(at) = td.fields.due_at_ms {
                at <= horizon_72h_ms
            } else if let Some(d) = &td.fields.due_date {
                d.as_str() <= horizon_72h_date.as_str()
            } else {
                false
            };
            if is_overdue || due_within_72h || td.fields.priority >= 2 {
                let due_label = if let Some(at) = td.fields.due_at_ms {
                    time::timestamp(at)
                        .ok()
                        .map(|ts| ts.to_zoned(zone.clone()).strftime("%m-%d %H:%M").to_string())
                } else {
                    td.fields.due_date.clone()
                };
                urgent.push(BriefingTodoEntry {
                    id: td.id,
                    title: td.fields.title,
                    priority: td.fields.priority,
                    due_label,
                    is_overdue,
                    scheduled: td.fields.scheduled_event_id.is_some(),
                    goal_id: td.fields.goal_id,
                });
            }
        }
        urgent.sort_by(|a, b| {
            b.is_overdue
                .cmp(&a.is_overdue)
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.due_label.cmp(&b.due_label))
        });
        urgent.truncate(12);

        let done_today: i64 = conn.query_row(
            "SELECT count(*) FROM todos WHERE status='done' AND completed_at_ms >= ?1 AND completed_at_ms < ?2",
            rusqlite::params![day_start_ms, day_end_ms],
            |r| r.get(0),
        )?;
        let tentative_events: i64 = conn.query_row(
            "SELECT count(*) FROM visible_calendar_events WHERE status='tentative'",
            [],
            |r| r.get(0),
        )?;
        let tentative_todos: i64 = conn.query_row(
            "SELECT count(*) FROM todos WHERE status='tentative'",
            [],
            |r| r.get(0),
        )?;

        let goals_raw = goals::list(
            conn,
            &GoalQuery {
                status: Some("active".into()),
                ..Default::default()
            },
        )?;
        let goal_snaps: Vec<BriefingGoalSnapshot> = goals_raw
            .into_iter()
            .take(6)
            .map(|g| BriefingGoalSnapshot {
                id: g.id,
                title: g.fields.title,
                horizon: g.fields.horizon,
                target_date: g.fields.target_date,
                progress_pct: g.stats.computed_progress_pct,
                open_todos: g
                    .stats
                    .todos_total
                    .saturating_sub(g.stats.todos_done),
                active_tracking: g
                    .stats
                    .tracking_total
                    .saturating_sub(g.stats.tracking_completed),
            })
            .collect();

        let tracked = tracking::list(
            conn,
            &TrackingQuery {
                status: Some("active".into()),
                ..Default::default()
            },
        )?;
        let stalled: Vec<String> = tracked
            .into_iter()
            .filter(|item| {
                let last_act = item.last_effective_at_ms.unwrap_or(item.updated_at_ms);
                last_act < stalled_cutoff_ms
            })
            .take(5)
            .map(|item| item.fields.title)
            .collect();

        Ok((
            urgent,
            done_today.max(0) as usize,
            (tentative_events + tentative_todos).max(0) as usize,
            goal_snaps,
            stalled,
        ))
    })?;

    let habits = list_habits(db, true)?;
    let active_habit_streaks: Vec<(String, u32)> = habits
        .into_iter()
        .map(|h| (h.title, h.current_streak))
        .collect();

    let mut briefing = ExecutiveBriefing {
        edition,
        date: date_str,
        timezone: timezone_name.to_owned(),
        is_working_day,
        workday_label,
        today_events,
        schedule_conflicts,
        focus_windows,
        total_focus_mins,
        urgent_todos,
        completed_today_count,
        pending_proposals_count,
        active_goals,
        stalled_tracking_titles,
        active_habit_streaks,
        tomorrow_first_event,
        markdown: String::new(),
    };
    briefing.markdown = render_briefing_markdown(&briefing, &zone);
    Ok(briefing)
}

fn format_event_entry(ev: &events::Event, zone: &jiff::tz::TimeZone) -> BriefingEventEntry {
    let s = ev.fields.start();
    let e = ev.fields.end();
    let local_time_label = if ev.fields.all_day {
        "All-day".to_owned()
    } else {
        let s_str = time::timestamp(s)
            .map(|ts| ts.to_zoned(zone.clone()).strftime("%H:%M").to_string())
            .unwrap_or_default();
        let e_str = time::timestamp(e)
            .map(|ts| ts.to_zoned(zone.clone()).strftime("%H:%M").to_string())
            .unwrap_or_default();
        if s == e {
            s_str
        } else {
            format!("{s_str}–{e_str}")
        }
    };
    BriefingEventEntry {
        id: ev.id.clone(),
        title: ev.fields.title.clone(),
        category: ev.fields.category.clone(),
        all_day: ev.fields.all_day,
        start_at_ms: s,
        end_at_ms: e,
        local_time_label,
        location: ev.fields.location.clone(),
    }
}

fn detect_overlapping_events(entries: &[BriefingEventEntry]) -> Vec<BriefingConflictPair> {
    let timed: Vec<&BriefingEventEntry> = entries
        .iter()
        .filter(|e| !e.all_day && e.end_at_ms > e.start_at_ms)
        .collect();
    let mut conflicts = Vec::new();
    for i in 0..timed.len() {
        for j in (i + 1)..timed.len() {
            let a = timed[i];
            let b = timed[j];
            let s = a.start_at_ms.max(b.start_at_ms);
            let e = a.end_at_ms.min(b.end_at_ms);
            if e > s {
                conflicts.push(BriefingConflictPair {
                    first_event_id: a.id.clone(),
                    first_title: a.title.clone(),
                    second_event_id: b.id.clone(),
                    second_title: b.title.clone(),
                    overlap_mins: (e - s) / 60_000,
                });
            }
        }
    }
    conflicts
}

fn render_briefing_markdown(b: &ExecutiveBriefing, zone: &jiff::tz::TimeZone) -> String {
    let mut md = String::with_capacity(1_024);
    let header = match b.edition {
        BriefingEdition::Morning => format!("## Morning Briefing — {} ({})\n", b.date, b.workday_label),
        BriefingEdition::Evening => format!("## Evening Wrap-up — {} ({})\n", b.date, b.workday_label),
    };
    md.push_str(&header);

    if !b.schedule_conflicts.is_empty() {
        md.push_str("\n### Schedule Conflicts\n");
        for c in &b.schedule_conflicts {
            md.push_str(&format!(
                "- **Overlap ({}m)**: `{}` vs `{}`\n",
                c.overlap_mins, c.first_title, c.second_title
            ));
        }
    }

    md.push_str("\n### Agenda\n");
    if b.today_events.is_empty() {
        md.push_str("- No confirmed events scheduled.\n");
    } else {
        for ev in &b.today_events {
            let loc = ev
                .location
                .as_deref()
                .map(|l| format!(" @ {l}"))
                .unwrap_or_default();
            md.push_str(&format!(
                "- `{}` **{}**{} ({})\n",
                ev.local_time_label, ev.title, loc, ev.category
            ));
        }
    }

    md.push_str(&format!(
        "\n### Focus Capacity ({} mins across {} block(s))\n",
        b.total_focus_mins,
        b.focus_windows.len()
    ));
    for slot in b.focus_windows.iter().take(4) {
        let s_lbl = time::timestamp(slot.start_at_ms)
            .map(|t| t.to_zoned(zone.clone()).strftime("%H:%M").to_string())
            .unwrap_or_default();
        let e_lbl = time::timestamp(slot.end_at_ms)
            .map(|t| t.to_zoned(zone.clone()).strftime("%H:%M").to_string())
            .unwrap_or_default();
        let mins = (slot.end_at_ms - slot.start_at_ms) / 60_000;
        md.push_str(&format!("- `{s_lbl}–{e_lbl}` ({mins}m)\n"));
    }

    if !b.urgent_todos.is_empty() {
        md.push_str("\n### Priority & Upcoming Deadlines\n");
        for td in &b.urgent_todos {
            let tag = if td.is_overdue {
                "[OVERDUE] "
            } else if !td.scheduled {
                "[UNSCHEDULED] "
            } else {
                ""
            };
            let due = td
                .due_label
                .as_deref()
                .map(|d| format!(" (due {d})"))
                .unwrap_or_default();
            md.push_str(&format!("- {tag}**[P{}]** {}{due}\n", td.priority, td.title));
        }
    }

    if !b.active_goals.is_empty() {
        md.push_str("\n### Active Goals\n");
        for g in &b.active_goals {
            md.push_str(&format!(
                "- **{}** — {}% ({} open todos)\n",
                g.title, g.progress_pct, g.open_todos
            ));
        }
    }

    if b.edition == BriefingEdition::Evening {
        md.push_str(&format!(
            "\n### Evening Summary\n- Completed today: **{}** todo(s)\n- Pending proposals awaiting review: **{}**\n",
            b.completed_today_count, b.pending_proposals_count
        ));
        if let Some(tmr) = &b.tomorrow_first_event {
            md.push_str(&format!(
                "- Tomorrow's first commitment: `{}` **{}**\n",
                tmr.local_time_label, tmr.title
            ));
        }
    }

    if !b.stalled_tracking_titles.is_empty() {
        md.push_str(&format!(
            "\n### Stalled Tracking Check-ins\n- {}\n",
            b.stalled_tracking_titles.join(", ")
        ));
    }

    md
}
