use crate::{
    db::{self, Db},
    error::Result,
    events::{self, EventQuery},
    goals::{self, GoalQuery},
    time,
    todos::{self, TodoQuery},
    tracking::{self, TrackingQuery},
    workdays,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemporalContextQuery {
    /// Approximate token budget for the rendered prompt block (default: 800, range: 120..=8000).
    pub max_tokens: Option<usize>,
    /// Lookahead hours for confirmed calendar events (default: 36).
    pub lookahead_hours: Option<u32>,
    /// Include tentative proposals awaiting human confirmation (default: true).
    #[serde(default = "default_true")]
    pub include_proposals: bool,
    /// Optional reference timestamp override in epoch milliseconds (keeps KV-cache prefix stable when bucketed).
    pub now_ms: Option<i64>,
    /// Optional bucket granularity in minutes to quantize the `[NOW]` header for LLM KV-cache reuse (default: 15).
    pub cache_bucket_mins: Option<u32>,
}

impl Default for TemporalContextQuery {
    fn default() -> Self {
        Self {
            max_tokens: Some(800),
            lookahead_hours: Some(36),
            include_proposals: true,
            now_ms: None,
            cache_bucket_mins: Some(15),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize)]
pub struct PromptSection {
    pub tag: &'static str,
    pub priority_tier: u8,
    pub estimated_tokens: usize,
    pub included: bool,
    pub content: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct TemporalPromptContext {
    pub timezone: String,
    pub local_date: String,
    pub weekday_name: &'static str,
    pub workday_status: String,
    pub bucketed_now_iso: String,
    pub current_event_title: Option<String>,
    pub next_event_title: Option<String>,
    pub next_event_in_mins: Option<i64>,
    pub max_tokens: usize,
    pub estimated_tokens: usize,
    pub sections: Vec<PromptSection>,
    pub rendered_prompt: String,
}

/// Estimate BPE + CJK token count conservatively without external tokenizer tables:
/// - ASCII words/punctuation average ~1 token per 3.8 bytes
/// - CJK ideographs & multi-byte symbols average ~1.2 tokens per character
pub fn estimate_text_tokens(text: &str) -> usize {
    let mut ascii_bytes = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    let ascii_toks = (ascii_bytes * 10 + 37) / 38;
    let cjk_toks = (non_ascii_chars * 12 + 9) / 10;
    (ascii_toks + cjk_toks).max(1)
}

/// Compile a deterministic, KV-cache-friendly, token-budgeted `<temporal_context>` system-prompt
/// grounding block for `aumn-agent`.
pub fn build_temporal_prompt_context(
    db: &Db,
    query: TemporalContextQuery,
    timezone_name: &str,
) -> Result<TemporalPromptContext> {
    let raw_now_ms = query.now_ms.unwrap_or_else(db::now_ms);
    let bucket_ms = i64::from(query.cache_bucket_mins.unwrap_or(15).clamp(1, 60)) * 60_000;
    let bucketed_now_ms = (raw_now_ms / bucket_ms) * bucket_ms;

    let max_tokens = query.max_tokens.unwrap_or(800).clamp(120, 8_000);
    let lookahead_ms = i64::from(query.lookahead_hours.unwrap_or(36).clamp(4, 168)) * 3_600_000;
    let zone = time::zone(timezone_name)?;

    let now_zoned = time::timestamp(bucketed_now_ms)?.to_zoned(zone.clone());
    let today_date = now_zoned.date();
    let local_date = today_date.to_string();
    let weekday_name = match today_date.weekday() {
        jiff::civil::Weekday::Monday => "Monday",
        jiff::civil::Weekday::Tuesday => "Tuesday",
        jiff::civil::Weekday::Wednesday => "Wednesday",
        jiff::civil::Weekday::Thursday => "Thursday",
        jiff::civil::Weekday::Friday => "Friday",
        jiff::civil::Weekday::Saturday => "Saturday",
        jiff::civil::Weekday::Sunday => "Sunday",
    };
    let bucketed_now_iso = now_zoned.strftime("%Y-%m-%dT%H:%M%:z").to_string();

    let next_day_str = today_date
        .tomorrow()
        .map_err(crate::error::Error::invalid)?
        .to_string();
    let wd_rows = db.read(|c| workdays::range(c, Some(&local_date), Some(&next_day_str)))?;
    let workday_status = if let Some(w) = wd_rows.first() {
        if w.off_day {
            format!("Official Holiday — {} (休)", w.name)
        } else {
            format!("Official Make-up Workday — {} (调休上班)", w.name)
        }
    } else if matches!(
        today_date.weekday(),
        jiff::civil::Weekday::Saturday | jiff::civil::Weekday::Sunday
    ) {
        "Weekend".into()
    } else {
        "Regular Workday".into()
    };

    // 1. Confirmed occurrences in `[now - 1h, now + lookahead]`.
    let occs = events::range(
        db,
        &EventQuery::default(),
        raw_now_ms.saturating_sub(3_600_000),
        raw_now_ms.saturating_add(lookahead_ms),
    )?;

    let current_occ = occs.iter().find(|o| {
        !o.event.fields.all_day
            && o.event.fields.start() <= raw_now_ms
            && o.event.fields.end() > raw_now_ms
    });
    let next_occ = occs
        .iter()
        .find(|o| !o.event.fields.all_day && o.event.fields.start() > raw_now_ms);

    let current_event_title = current_occ.map(|o| o.event.fields.title.clone());
    let next_event_title = next_occ.map(|o| o.event.fields.title.clone());
    let next_event_in_mins = next_occ.map(|o| (o.event.fields.start() - raw_now_ms) / 60_000);

    let mut sections = Vec::<PromptSection>::new();

    // Tier 0 (always required): Anchor header & immediate status.
    let mut anchor = format!(
        "[NOW_AND_WORKDAY]\ntime: {bucketed_now_iso} ({weekday_name}, {timezone_name})\nday_kind: {workday_status}\n"
    );
    if let Some(cur) = &current_event_title {
        anchor.push_str(&format!("in_progress: {cur}\n"));
    }
    if let (Some(nxt), Some(mins)) = (&next_event_title, next_event_in_mins) {
        anchor.push_str(&format!("next_up: {nxt} (in ~{mins}m)\n"));
    }
    sections.push(make_section("NOW_AND_WORKDAY", 0, anchor));

    // Tier 1: Upcoming confirmed schedule timeline.
    if !occs.is_empty() {
        let mut buf = String::from("[UPCOMING_TIMELINE]\n");
        for occ in occs.iter().take(10) {
            let ev = &occ.event;
            let span_lbl = if ev.fields.all_day {
                format!("{} (all-day)", ev.fields.start_date.as_deref().unwrap_or(&local_date))
            } else {
                let s = time::timestamp(ev.fields.start())
                    .map(|t| t.to_zoned(zone.clone()).strftime("%m-%d %H:%M").to_string())
                    .unwrap_or_default();
                let e = time::timestamp(ev.fields.end())
                    .map(|t| t.to_zoned(zone.clone()).strftime("%H:%M").to_string())
                    .unwrap_or_default();
                format!("{s}..{e}")
            };
            buf.push_str(&format!("- [{span_lbl}] {} ({})\n", ev.fields.title, ev.fields.category));
        }
        sections.push(make_section("UPCOMING_TIMELINE", 1, buf));
    }

    // Read todos, goals, tracking, and proposals in one snapshot.
    let (deadline_block, goals_block, proposals_block) = db.read(|conn| {
        let open_todos = todos::list(
            conn,
            &TodoQuery {
                status: Some("todo".into()),
                ..Default::default()
            },
        )?;
        let mut prioritized = open_todos;
        prioritized.sort_by(|a, b| {
            b.fields
                .priority
                .cmp(&a.fields.priority)
                .then_with(|| a.fields.due_date.cmp(&b.fields.due_date))
                .then_with(|| a.fields.due_at_ms.cmp(&b.fields.due_at_ms))
        });

        let mut dl_buf = String::new();
        if !prioritized.is_empty() {
            dl_buf.push_str("[OPEN_TODOS_AND_DEADLINES]\n");
            for td in prioritized.iter().take(8) {
                let due = if let Some(ms) = td.fields.due_at_ms {
                    time::timestamp(ms)
                        .ok()
                        .map(|t| format!(" due={}", t.to_zoned(zone.clone()).strftime("%m-%d %H:%M")))
                        .unwrap_or_default()
                } else if let Some(d) = &td.fields.due_date {
                    format!(" due={d}")
                } else {
                    String::new()
                };
                dl_buf.push_str(&format!(
                    "- [P{}] {}{} (id={})\n",
                    td.fields.priority, td.fields.title, due, td.id
                ));
            }
        }

        let active_goals = goals::list(
            conn,
            &GoalQuery {
                status: Some("active".into()),
                ..Default::default()
            },
        )?;
        let active_track = tracking::list(
            conn,
            &TrackingQuery {
                status: Some("active".into()),
                ..Default::default()
            },
        )?;
        let mut gt_buf = String::new();
        if !active_goals.is_empty() || !active_track.is_empty() {
            gt_buf.push_str("[GOALS_AND_TRACKING]\n");
            for g in active_goals.iter().take(4) {
                gt_buf.push_str(&format!(
                    "- goal: {} ({}% complete, horizon={})\n",
                    g.fields.title, g.stats.computed_progress_pct, g.fields.horizon
                ));
            }
            for tr in active_track.iter().take(4) {
                gt_buf.push_str(&format!(
                    "- tracking: {} -> {}\n",
                    tr.fields.title, tr.current_state
                ));
            }
        }

        let mut prop_buf = String::new();
        if query.include_proposals {
            let tent_events = events::list(
                conn,
                &EventQuery {
                    status: Some("tentative".into()),
                    ..Default::default()
                },
            )?;
            let tent_todos = todos::list(
                conn,
                &TodoQuery {
                    status: Some("tentative".into()),
                    ..Default::default()
                },
            )?;
            if !tent_events.is_empty() || !tent_todos.is_empty() {
                prop_buf.push_str("[PENDING_PROPOSALS]\n");
                for ev in tent_events.iter().take(4) {
                    prop_buf.push_str(&format!("- event_proposal: {} (id={}, v={})\n", ev.fields.title, ev.id, ev.version));
                }
                for td in tent_todos.iter().take(4) {
                    prop_buf.push_str(&format!("- todo_proposal: {} (id={}, v={})\n", td.fields.title, td.id, td.version));
                }
            }
        }

        Ok((dl_buf, gt_buf, prop_buf))
    })?;

    if !deadline_block.is_empty() {
        sections.push(make_section("OPEN_TODOS_AND_DEADLINES", 1, deadline_block));
    }
    if !proposals_block.is_empty() {
        sections.push(make_section("PENDING_PROPOSALS", 2, proposals_block));
    }
    if !goals_block.is_empty() {
        sections.push(make_section("GOALS_AND_TRACKING", 3, goals_block));
    }

    // Budget allocator: include sections in priority_tier order within `max_tokens` (reserving 12 tokens for XML wrapper).
    let wrapper_overhead = 12usize;
    let mut used_tokens = wrapper_overhead;
    let mut order_indices: Vec<usize> = (0..sections.len()).collect();
    order_indices.sort_by_key(|&i| sections[i].priority_tier);

    for idx in order_indices {
        let sec = &mut sections[idx];
        if sec.priority_tier == 0 || used_tokens + sec.estimated_tokens <= max_tokens {
            sec.included = true;
            used_tokens += sec.estimated_tokens;
        }
    }

    let mut rendered = String::from("<temporal_context>\n");
    for sec in &sections {
        if sec.included {
            rendered.push_str(&sec.content);
        }
    }
    rendered.push_str("</temporal_context>");
    let final_tokens = estimate_text_tokens(&rendered);

    Ok(TemporalPromptContext {
        timezone: timezone_name.to_owned(),
        local_date,
        weekday_name,
        workday_status,
        bucketed_now_iso,
        current_event_title,
        next_event_title,
        next_event_in_mins,
        max_tokens,
        estimated_tokens: final_tokens,
        sections,
        rendered_prompt: rendered,
    })
}

fn make_section(tag: &'static str, priority_tier: u8, content: String) -> PromptSection {
    let estimated_tokens = estimate_text_tokens(&content);
    PromptSection {
        tag,
        priority_tier,
        estimated_tokens,
        included: false,
        content,
    }
}
