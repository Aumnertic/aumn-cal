use crate::{
    auto_scheduler::types::{TimeInterval, merge_intervals, subtract_intervals},
    db::Db,
    error::{Error, Result},
    events::{self, EventQuery},
    goals::{self, GoalQuery},
    time,
    todos::{self, TodoQuery},
    workdays,
};
use jiff::{
    civil::{Date, Time, Weekday as JiffWeekday},
    tz::TimeZone,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalyticsQuery {
    pub from_ms: i64,
    pub to_ms: i64,
    /// Local workday start hour (default: 9).
    pub workday_start_hour: Option<u8>,
    /// Local workday end hour (default: 18).
    pub workday_end_hour: Option<u8>,
    /// Minimum contiguous minutes to qualify as a deep-work focus block (default: 60).
    pub min_focus_block_mins: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CategoryBreakdown {
    pub category: String,
    pub event_count: usize,
    pub total_mins: i64,
    pub share_pct: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BackToBackChain {
    pub date: String,
    pub chain_length: usize,
    pub total_duration_mins: i64,
    pub start_at_ms: i64,
    pub end_at_ms: i64,
    pub titles: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DailyWorkloadPoint {
    pub date: String,
    pub is_official_workday: bool,
    pub scheduled_mins: i64,
    pub meeting_mins: i64,
    pub deep_focus_free_mins: i64,
    pub after_hours_mins: i64,
    pub context_switches: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct TodoVelocitySummary {
    pub created_in_window: usize,
    pub completed_in_window: usize,
    pub open_remaining: usize,
    pub overdue_open: usize,
    pub on_time_completion_rate_pct: f64,
    pub mean_lead_time_hours: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GoalTimeInvestment {
    pub goal_id: String,
    pub title: String,
    pub progress_pct: u8,
    pub linked_todos_completed: usize,
    pub linked_todos_open: usize,
    pub invested_calendar_mins: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TimeAnalyticsReport {
    pub timezone: String,
    pub from_ms: i64,
    pub to_ms: i64,
    pub total_days: usize,
    pub working_days_count: usize,
    pub total_scheduled_mins: i64,
    pub meeting_mins: i64,
    pub meeting_load_pct: f64,
    pub available_deep_focus_mins: i64,
    pub focus_vs_meeting_ratio: f64,
    pub after_hours_mins: i64,
    pub holiday_or_weekend_work_mins: i64,
    pub category_entropy_bits: f64,
    pub total_context_switches: usize,
    pub focus_health_score: u8,
    pub categories: Vec<CategoryBreakdown>,
    pub back_to_back_chains: Vec<BackToBackChain>,
    pub daily_series: Vec<DailyWorkloadPoint>,
    pub todo_velocity: TodoVelocitySummary,
    pub goal_investments: Vec<GoalTimeInvestment>,
    pub markdown_summary: String,
    pub svg_chart: String,
}

/// Compute comprehensive time-allocation, focus-vs-meeting health, context-switch entropy,
/// back-to-back meeting fatigue, after-hours encroachment, and todo/goal velocity analytics!
pub fn compute_time_analytics(
    db: &Db,
    query: AnalyticsQuery,
    timezone_name: &str,
) -> Result<TimeAnalyticsReport> {
    time::window(query.from_ms, query.to_ms)?;
    let zone = time::zone(timezone_name)?;
    let work_start_h = query.workday_start_hour.unwrap_or(9).min(22);
    let work_end_h = query
        .workday_end_hour
        .unwrap_or(18)
        .clamp(work_start_h + 1, 24);
    let min_focus_mins = i64::from(query.min_focus_block_mins.unwrap_or(60).clamp(15, 480));

    let first_date = time::day_of(query.from_ms, &zone)?;
    let last_date = time::day_of(query.to_ms - 1, &zone)?;
    let after_last = last_date.tomorrow().map_err(Error::invalid)?;
    let first_str = first_date.to_string();
    let after_last_str = after_last.to_string();

    let wd_rows =
        db.read(|c| workdays::range(c, Some(&first_str), Some(&after_last_str)))?;
    let mut wd_map = BTreeMap::<String, bool>::new();
    for r in wd_rows {
        wd_map.insert(r.date, !r.off_day);
    }

    let occurrences = events::range(db, &EventQuery::default(), query.from_ms, query.to_ms)?;

    let mut cat_counts = BTreeMap::<String, (usize, i64)>::new();
    let mut events_by_date = BTreeMap::<String, Vec<(i64, i64, String, String)>>::new();
    let mut total_scheduled_mins = 0i64;
    let mut meeting_mins = 0i64;

    for occ in &occurrences {
        let ev = &occ.event;
        if ev.fields.all_day {
            continue;
        }
        let s = ev.fields.start().max(query.from_ms);
        let e = ev.fields.end().min(query.to_ms);
        if e <= s {
            continue;
        }
        let dur_mins = (e - s) / 60_000;
        total_scheduled_mins += dur_mins;
        if ev.fields.category == "meeting" {
            meeting_mins += dur_mins;
        }
        let entry = cat_counts
            .entry(ev.fields.category.clone())
            .or_insert((0, 0));
        entry.0 += 1;
        entry.1 += dur_mins;

        let d_key = time::day_of(s, &zone)?.to_string();
        events_by_date.entry(d_key).or_default().push((
            s,
            e,
            ev.fields.category.clone(),
            ev.fields.title.clone(),
        ));
    }

    let mut categories: Vec<CategoryBreakdown> = cat_counts
        .into_iter()
        .map(|(category, (event_count, mins))| {
            let share_pct = if total_scheduled_mins <= 0 {
                0.0
            } else {
                (mins as f64 / total_scheduled_mins as f64) * 100.0
            };
            CategoryBreakdown {
                category,
                event_count,
                total_mins: mins,
                share_pct,
            }
        })
        .collect();
    categories.sort_by(|a, b| {
        b.total_mins
            .cmp(&a.total_mins)
            .then_with(|| a.category.cmp(&b.category))
    });

    // Shannon entropy H = -sum(p_i * log2(p_i)) over category minute shares.
    let category_entropy_bits = if total_scheduled_mins <= 0 {
        0.0
    } else {
        categories
            .iter()
            .filter(|c| c.total_mins > 0)
            .map(|c| {
                let p = c.total_mins as f64 / total_scheduled_mins as f64;
                -p * p.log2()
            })
            .sum()
    };

    // Walk day-by-day across `[first_date, last_date]` to compute daily series, focus windows,
    // after-hours / holiday work, context switches, and back-to-back meeting chains.
    let mut daily_series = Vec::new();
    let mut back_to_back_chains = Vec::new();
    let mut total_days = 0usize;
    let mut working_days_count = 0usize;
    let mut available_deep_focus_mins = 0i64;
    let mut after_hours_mins = 0i64;
    let mut holiday_or_weekend_work_mins = 0i64;
    let mut total_context_switches = 0usize;

    let window_iv = TimeInterval {
        start_ms: query.from_ms,
        end_ms: query.to_ms,
    };

    let mut cur_d = first_date;
    loop {
        total_days += 1;
        let d_key = cur_d.to_string();
        let is_weekend = matches!(
            cur_d.weekday(),
            JiffWeekday::Saturday | JiffWeekday::Sunday
        );
        let is_official_workday = wd_map.get(&d_key).copied().unwrap_or(!is_weekend);
        if is_official_workday {
            working_days_count += 1;
        }

        let shift_start = local_hour_ms(cur_d, work_start_h, &zone)?;
        let shift_end = local_hour_ms(cur_d, work_end_h, &zone)?;
        let shift_iv = TimeInterval {
            start_ms: shift_start,
            end_ms: shift_end,
        }
        .intersect(window_iv);

        let mut day_items = events_by_date.remove(&d_key).unwrap_or_default();
        day_items.sort_by_key(|(s, e, _, _)| (*s, *e));

        let mut day_sched_mins = 0i64;
        let mut day_meet_mins = 0i64;
        let mut day_after_hours = 0i64;
        let mut day_switches = 0usize;
        let mut prev_cat: Option<&str> = None;
        let mut busy_ivs = Vec::with_capacity(day_items.len());

        for (s, e, cat, _) in &day_items {
            let mins = (*e - *s) / 60_000;
            day_sched_mins += mins;
            if cat == "meeting" {
                day_meet_mins += mins;
            }
            if let Some(pc) = prev_cat
                && pc != cat.as_str()
            {
                day_switches += 1;
            }
            prev_cat = Some(cat.as_str());

            let iv = TimeInterval {
                start_ms: *s,
                end_ms: *e,
            };
            busy_ivs.push(iv);

            if !is_official_workday {
                holiday_or_weekend_work_mins += mins;
                day_after_hours += mins;
            } else if let Some(s_iv) = shift_iv {
                let inside = iv.intersect(s_iv).map_or(0, |x| x.duration_mins());
                day_after_hours += (mins - inside).max(0);
            }
        }

        after_hours_mins += day_after_hours;
        total_context_switches += day_switches;

        let mut day_deep_focus = 0i64;
        if is_official_workday
            && let Some(s_iv) = shift_iv
        {
            let free_gaps = subtract_intervals(&[s_iv], &merge_intervals(busy_ivs));
            for gap in free_gaps {
                let gm = gap.duration_mins();
                if gm >= min_focus_mins {
                    day_deep_focus += gm;
                }
            }
        }
        available_deep_focus_mins += day_deep_focus;

        // Detect back-to-back meeting chains (`>= 3` timed events with `<= 10m` gap between consecutive items).
        detect_day_b2b_chains(&d_key, &day_items, &mut back_to_back_chains);

        daily_series.push(DailyWorkloadPoint {
            date: d_key,
            is_official_workday,
            scheduled_mins: day_sched_mins,
            meeting_mins: day_meet_mins,
            deep_focus_free_mins: day_deep_focus,
            after_hours_mins: day_after_hours,
            context_switches: day_switches,
        });

        if cur_d >= last_date {
            break;
        }
        cur_d = cur_d.tomorrow().map_err(Error::invalid)?;
    }

    let work_capacity_mins =
        (working_days_count as i64) * i64::from(work_end_h - work_start_h) * 60;
    let meeting_load_pct = if work_capacity_mins <= 0 {
        0.0
    } else {
        ((meeting_mins as f64 / work_capacity_mins as f64) * 100.0).min(100.0)
    };
    let focus_vs_meeting_ratio = if meeting_mins <= 0 {
        available_deep_focus_mins as f64 / 60.0
    } else {
        available_deep_focus_mins as f64 / (meeting_mins as f64)
    };

    let focus_health_score = compute_focus_health_score(
        work_capacity_mins,
        available_deep_focus_mins,
        meeting_load_pct,
        after_hours_mins,
        back_to_back_chains.len(),
        total_context_switches,
        working_days_count.max(1),
    );

    let (todo_velocity, goal_investments) =
        compute_todo_and_goal_analytics(db, &occurrences, query.from_ms, query.to_ms, &zone)?;

    let mut report = TimeAnalyticsReport {
        timezone: timezone_name.to_owned(),
        from_ms: query.from_ms,
        to_ms: query.to_ms,
        total_days,
        working_days_count,
        total_scheduled_mins,
        meeting_mins,
        meeting_load_pct,
        available_deep_focus_mins,
        focus_vs_meeting_ratio,
        after_hours_mins,
        holiday_or_weekend_work_mins,
        category_entropy_bits,
        total_context_switches,
        focus_health_score,
        categories,
        back_to_back_chains,
        daily_series,
        todo_velocity,
        goal_investments,
        markdown_summary: String::new(),
        svg_chart: String::new(),
    };
    report.markdown_summary = render_analytics_markdown(&report);
    report.svg_chart = render_analytics_svg(&report);
    Ok(report)
}

fn local_hour_ms(date: Date, hour: u8, zone: &TimeZone) -> Result<i64> {
    if hour >= 24 {
        let next = date.tomorrow().map_err(Error::invalid)?;
        return time::midnight(next, zone);
    }
    let t = Time::new(hour as i8, 0, 0, 0).map_err(Error::invalid)?;
    Ok(zone
        .to_ambiguous_zoned(date.to_datetime(t))
        .compatible()
        .map_err(Error::invalid)?
        .timestamp()
        .as_millisecond())
}

fn detect_day_b2b_chains(
    date_key: &str,
    items: &[(i64, i64, String, String)],
    out: &mut Vec<BackToBackChain>,
) {
    if items.len() < 3 {
        return;
    }
    let max_gap_ms = 10 * 60_000i64;
    let mut chain_start_idx = 0usize;
    let mut chain_end_ms = items[0].1;

    for idx in 1..items.len() {
        let (s, e, _, _) = items[idx];
        if s <= chain_end_ms.saturating_add(max_gap_ms) {
            chain_end_ms = chain_end_ms.max(e);
        } else {
            if idx - chain_start_idx >= 3 {
                push_chain(date_key, &items[chain_start_idx..idx], chain_end_ms, out);
            }
            chain_start_idx = idx;
            chain_end_ms = e;
        }
    }
    if items.len() - chain_start_idx >= 3 {
        push_chain(date_key, &items[chain_start_idx..], chain_end_ms, out);
    }
}

fn push_chain(
    date_key: &str,
    slice: &[(i64, i64, String, String)],
    end_ms: i64,
    out: &mut Vec<BackToBackChain>,
) {
    let start_ms = slice[0].0;
    out.push(BackToBackChain {
        date: date_key.to_owned(),
        chain_length: slice.len(),
        total_duration_mins: (end_ms - start_ms) / 60_000,
        start_at_ms: start_ms,
        end_at_ms: end_ms,
        titles: slice.iter().map(|(_, _, _, t)| t.clone()).collect(),
    });
}

fn compute_focus_health_score(
    work_capacity_mins: i64,
    deep_focus_mins: i64,
    meeting_load_pct: f64,
    after_hours_mins: i64,
    b2b_chains: usize,
    context_switches: usize,
    workdays: usize,
) -> u8 {
    let mut score = 80.0_f64;
    if work_capacity_mins > 0 {
        let focus_share = deep_focus_mins as f64 / work_capacity_mins as f64;
        // Ideal deep-focus capacity is >= 40% of workday hours.
        score += ((focus_share - 0.35) * 45.0).clamp(-25.0, 20.0);
    }
    if meeting_load_pct > 35.0 {
        score -= ((meeting_load_pct - 35.0) * 0.6).min(30.0);
    }
    let after_hours_per_day = (after_hours_mins as f64) / (workdays as f64);
    score -= (after_hours_per_day / 15.0).min(18.0);
    score -= (b2b_chains as f64 * 4.0).min(16.0);
    let switches_per_day = (context_switches as f64) / (workdays as f64);
    if switches_per_day > 3.0 {
        score -= ((switches_per_day - 3.0) * 2.0).min(12.0);
    }
    score.round().clamp(0.0, 100.0) as u8
}

fn compute_todo_and_goal_analytics(
    db: &Db,
    occurrences: &[events::Occurrence],
    from_ms: i64,
    to_ms: i64,
    zone: &TimeZone,
) -> Result<(TodoVelocitySummary, Vec<GoalTimeInvestment>)> {
    let mut event_mins_by_id = BTreeMap::<String, i64>::new();
    for occ in occurrences {
        let dur = ((occ.event.fields.end() - occ.event.fields.start()).max(0)) / 60_000;
        *event_mins_by_id.entry(occ.event.id.clone()).or_insert(0) += dur;
    }

    db.read(|conn| {
        let all_todos = todos::list(conn, &TodoQuery::default())?;
        let mut created_in_window = 0usize;
        let mut completed_in_window = 0usize;
        let mut open_remaining = 0usize;
        let mut overdue_open = 0usize;
        let mut on_time_done = 0usize;
        let mut lead_time_sum_ms = 0i64;
        let mut lead_time_count = 0usize;

        let mut goal_todo_stats = BTreeMap::<String, (usize, usize, i64)>::new();

        for td in &all_todos {
            if td.created_at_ms >= from_ms && td.created_at_ms < to_ms {
                created_in_window += 1;
            }
            let due_bound = if let Some(at) = td.fields.due_at_ms {
                Some(at)
            } else if let Some(d_str) = &td.fields.due_date
                && let Ok(d) = time::date(d_str)
                && let Ok(nd) = d.tomorrow()
            {
                time::midnight(nd, zone).ok()
            } else {
                None
            };

            if td.status == "done" {
                if let Some(done_at) = td.completed_at_ms
                    && done_at >= from_ms
                    && done_at < to_ms
                {
                    completed_in_window += 1;
                    if due_bound.is_none_or(|dl| done_at <= dl) {
                        on_time_done += 1;
                    }
                    if done_at >= td.created_at_ms {
                        lead_time_sum_ms += done_at - td.created_at_ms;
                        lead_time_count += 1;
                    }
                }
            } else if td.status == "todo" {
                open_remaining += 1;
                if due_bound.is_some_and(|dl| dl < to_ms) {
                    overdue_open += 1;
                }
            }

            if let Some(gid) = &td.fields.goal_id {
                let entry = goal_todo_stats.entry(gid.clone()).or_insert((0, 0, 0));
                if td.status == "done" {
                    entry.0 += 1;
                } else if td.status == "todo" {
                    entry.1 += 1;
                }
                if let Some(eid) = &td.fields.scheduled_event_id
                    && let Some(&m) = event_mins_by_id.get(eid)
                {
                    entry.2 += m;
                }
            }
        }

        let on_time_completion_rate_pct = if completed_in_window == 0 {
            100.0
        } else {
            (on_time_done as f64 / completed_in_window as f64) * 100.0
        };
        let mean_lead_time_hours = (lead_time_count > 0)
            .then(|| (lead_time_sum_ms as f64 / lead_time_count as f64) / 3_600_000.0);

        let all_goals = goals::list(conn, &GoalQuery::default())?;
        let mut goal_investments = Vec::new();
        for g in all_goals {
            let (done_c, open_c, cal_mins) =
                goal_todo_stats.remove(&g.id).unwrap_or((0, 0, 0));
            if g.status == "active" || cal_mins > 0 || done_c > 0 {
                goal_investments.push(GoalTimeInvestment {
                    goal_id: g.id,
                    title: g.fields.title,
                    progress_pct: g.stats.computed_progress_pct,
                    linked_todos_completed: done_c,
                    linked_todos_open: open_c,
                    invested_calendar_mins: cal_mins,
                });
            }
        }

        Ok((
            TodoVelocitySummary {
                created_in_window,
                completed_in_window,
                open_remaining,
                overdue_open,
                on_time_completion_rate_pct,
                mean_lead_time_hours,
            },
            goal_investments,
        ))
    })
}

pub fn render_analytics_markdown(rep: &TimeAnalyticsReport) -> String {
    let mut md = format!(
        "## Time & Focus Analytics ({} days, {} workdays)\n- **Focus Health Score**: **{}/100**\n- **Scheduled Time**: {:.1}h (Meetings: {:.1}h / {:.1}% load)\n- **Available Deep-Focus Capacity**: {:.1}h\n- **After-Hours / Holiday Work**: {:.1}h\n- **Context Switches**: {} (Category Entropy: {:.2} bits)\n",
        rep.total_days,
        rep.working_days_count,
        rep.focus_health_score,
        rep.total_scheduled_mins as f64 / 60.0,
        rep.meeting_mins as f64 / 60.0,
        rep.meeting_load_pct,
        rep.available_deep_focus_mins as f64 / 60.0,
        rep.after_hours_mins as f64 / 60.0,
        rep.total_context_switches,
        rep.category_entropy_bits,
    );
    if !rep.categories.is_empty() {
        md.push_str("\n### Category Allocation\n");
        for c in &rep.categories {
            md.push_str(&format!(
                "- **{}**: {:.1}h ({:.1}%, {} events)\n",
                c.category,
                c.total_mins as f64 / 60.0,
                c.share_pct,
                c.event_count
            ));
        }
    }
    if !rep.back_to_back_chains.is_empty() {
        md.push_str(&format!(
            "\n### Back-to-Back Fatigue Alerts ({} chain(s))\n",
            rep.back_to_back_chains.len()
        ));
        for b2b in rep.back_to_back_chains.iter().take(4) {
            md.push_str(&format!(
                "- `{}`: {} consecutive blocks ({}m) — {}\n",
                b2b.date,
                b2b.chain_length,
                b2b.total_duration_mins,
                b2b.titles.join(" -> ")
            ));
        }
    }
    md
}

/// Render a self-contained dark/light-compatible `<svg>` time-analytics summary card
/// visualizing daily scheduled vs. deep-focus bars and Focus Health gauge.
pub fn render_analytics_svg(rep: &TimeAnalyticsReport) -> String {
    let width = 640usize;
    let height = 240usize;
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" width=\"{width}\" height=\"{height}\">"
    );
    svg.push_str("<rect width=\"100%\" height=\"100%\" rx=\"12\" fill=\"#0f172a\"/>");
    svg.push_str(&format!(
        "<text x=\"24\" y=\"36\" fill=\"#f8fafc\" font-family=\"system-ui,sans-serif\" font-size=\"16\" font-weight=\"600\">Focus Health {}/100 · Scheduled {:.1}h · Deep Focus {:.1}h</text>",
        rep.focus_health_score,
        rep.total_scheduled_mins as f64 / 60.0,
        rep.available_deep_focus_mins as f64 / 60.0
    ));

    let points: Vec<&DailyWorkloadPoint> = rep.daily_series.iter().take(14).collect();
    if !points.is_empty() {
        let max_mins = points
            .iter()
            .map(|p| (p.scheduled_mins + p.deep_focus_free_mins).max(60))
            .max()
            .unwrap_or(480) as f64;
        let chart_left = 24usize;
        let chart_bottom = 200usize;
        let chart_height = 130.0_f64;
        let step_x = (590 / points.len().max(1)).clamp(20, 42);
        let bar_w = (step_x.saturating_sub(10)).max(8);

        for (idx, pt) in points.iter().enumerate() {
            let x = chart_left + idx * step_x;
            let sched_h = ((pt.scheduled_mins as f64 / max_mins) * chart_height).round() as usize;
            let focus_h =
                ((pt.deep_focus_free_mins as f64 / max_mins) * chart_height).round() as usize;
            let y_sched = chart_bottom.saturating_sub(sched_h);
            let y_focus = y_sched.saturating_sub(focus_h);

            if sched_h > 0 {
                svg.push_str(&format!(
                    "<rect x=\"{x}\" y=\"{y_sched}\" width=\"{bar_w}\" height=\"{sched_h}\" rx=\"3\" fill=\"#3b82f6\"/>"
                ));
            }
            if focus_h > 0 {
                svg.push_str(&format!(
                    "<rect x=\"{x}\" y=\"{y_focus}\" width=\"{bar_w}\" height=\"{focus_h}\" rx=\"3\" fill=\"#10b981\" opacity=\"0.85\"/>"
                ));
            }
            let short_date = pt.date.get(5..).unwrap_or(&pt.date);
            svg.push_str(&format!(
                "<text x=\"{x}\" y=\"218\" fill=\"#94a3b8\" font-family=\"monospace\" font-size=\"10\">{short_date}</text>"
            ));
        }
    }

    svg.push_str("</svg>");
    svg
}
