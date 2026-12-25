use super::contracts::{
    AgentWakeupEnvelope, HubInboxEvent, WakeupSeverity, WakeupTriggerKind,
};
use super::outbox::enqueue_wakeup;
use super::transport::BridgeTransport;
use crate::{
    auth::Actor,
    db::{self, Db},
    error::{Error, Result},
    events::{self, Event, EventFields, NewEvent},
    time,
    todos::{self, Lists, NewTodo, Todo, TodoFields},
};
use jiff::{
    civil::{Date, Time},
    tz::TimeZone,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

const HUB_CURSOR_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS agent_hub_cursors (
    consumer_key        TEXT PRIMARY KEY,
    last_event_id       INTEGER NOT NULL DEFAULT 0,
    processed_count     INTEGER NOT NULL DEFAULT 0,
    proposals_created   INTEGER NOT NULL DEFAULT 0,
    updated_at_ms       INTEGER NOT NULL
);
";

pub fn ensure_hub_cursor_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(HUB_CURSOR_SCHEMA_SQL)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractedIntentKind {
    TimedEvent,
    DeadlineTodo,
    ActionTodo,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtractedTemporalSignal {
    pub kind: ExtractedIntentKind,
    pub title: String,
    pub category: String,
    pub start_at_ms: Option<i64>,
    pub end_at_ms: Option<i64>,
    pub due_date: Option<String>,
    pub due_at_ms: Option<i64>,
    pub priority: u8,
    pub confidence: f64,
    pub matched_phrase: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HubIngestReport {
    pub inspected_events: usize,
    pub event_proposals_created: usize,
    pub todo_proposals_created: usize,
    pub wakeups_enqueued: usize,
    pub last_processed_event_id: i64,
    pub created_event_ids: Vec<String>,
    pub created_todo_ids: Vec<String>,
}

pub fn load_local_hub_cursor(db: &Db, consumer_key: &str) -> Result<i64> {
    db.read(|conn| {
        ensure_hub_cursor_table(conn)?;
        Ok(conn
            .query_row(
                "SELECT last_event_id FROM agent_hub_cursors WHERE consumer_key=?1",
                [consumer_key],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    })
}

/// Inspect an `aumn-hub` [`HubInboxEvent`] and extract high-signal temporal commitments
/// (meetings, deadlines, renewals, assignments) in Chinese or English.
pub fn extract_temporal_signal(
    hub_event: &HubInboxEvent,
    timezone_name: &str,
    reference_now_ms: i64,
) -> Result<Option<ExtractedTemporalSignal>> {
    let zone = time::zone(timezone_name)?;
    let anchor_ms = if hub_event.occurred_at_ms > 0 {
        hub_event.occurred_at_ms
    } else if hub_event.received_at_ms > 0 {
        hub_event.received_at_ms
    } else {
        reference_now_ms
    };
    let anchor_date = time::day_of(anchor_ms, &zone)?;

    let combined = match &hub_event.title {
        Some(t) if !t.trim().is_empty() => format!("{}\n{}", t.trim(), hub_event.body_text.trim()),
        _ => hub_event.body_text.trim().to_owned(),
    };
    if combined.is_empty() {
        return Ok(None);
    }

    let lowered = combined.to_ascii_lowercase();
    let is_deadline = contains_any(
        &lowered,
        &[
            "deadline", "ddl", "due ", "due:", "submit by", "截止", "提交", "到期", "续费",
        ],
    );
    let is_meeting = contains_any(
        &lowered,
        &[
            "meeting", "sync", "call", "interview", "lecture", "seminar", "会议", "讨论", "答辩",
            "讲座", "面试", "组会",
        ],
    );
    let is_action = contains_any(
        &lowered,
        &[
            "todo", "action required", "please review", "报名", "缴费", "核对", "填写", "办理",
        ],
    );

    if !is_deadline && !is_meeting && !is_action {
        return Ok(None);
    }

    let category = infer_category(&lowered);
    let priority = infer_priority(&lowered, is_deadline);
    let headline = derive_clean_title(hub_event, &combined);

    let parsed_date = extract_civil_date(&combined, &lowered, anchor_date)?;
    let parsed_clock = extract_clock_hm(&combined, &lowered);

    if is_meeting
        && let Some((date, matched_date)) = parsed_date
    {
        let has_clock = parsed_clock.is_some();
        let (h, m, matched_clock) = parsed_clock.unwrap_or((14, 0, "default-14:00".to_owned()));
        let start_ms = civil_hm_to_ms(date, h, m, &zone)?;
        let end_ms = start_ms + 3_600_000;
        let confidence = if has_clock { 0.88 } else { 0.72 };
        return Ok(Some(ExtractedTemporalSignal {
            kind: ExtractedIntentKind::TimedEvent,
            title: headline,
            category,
            start_at_ms: Some(start_ms),
            end_at_ms: Some(end_ms),
            due_date: None,
            due_at_ms: None,
            priority,
            confidence,
            matched_phrase: format!("{matched_date} {matched_clock}"),
        }));
    }

    if is_deadline {
        if let Some((date, matched_date)) = parsed_date {
            if let Some((h, m, matched_clock)) = parsed_clock {
                let due_ms = civil_hm_to_ms(date, h, m, &zone)?;
                return Ok(Some(ExtractedTemporalSignal {
                    kind: ExtractedIntentKind::DeadlineTodo,
                    title: headline,
                    category,
                    start_at_ms: None,
                    end_at_ms: None,
                    due_date: None,
                    due_at_ms: Some(due_ms),
                    priority,
                    confidence: 0.90,
                    matched_phrase: format!("{matched_date} {matched_clock}"),
                }));
            }
            return Ok(Some(ExtractedTemporalSignal {
                kind: ExtractedIntentKind::DeadlineTodo,
                title: headline,
                category,
                start_at_ms: None,
                end_at_ms: None,
                due_date: Some(date.to_string()),
                due_at_ms: None,
                priority,
                confidence: 0.84,
                matched_phrase: matched_date,
            }));
        }
    }

    if is_action || is_deadline {
        return Ok(Some(ExtractedTemporalSignal {
            kind: ExtractedIntentKind::ActionTodo,
            title: headline,
            category,
            start_at_ms: None,
            end_at_ms: None,
            due_date: parsed_date.map(|(d, _)| d.to_string()),
            due_at_ms: None,
            priority,
            confidence: 0.68,
            matched_phrase: "actionable keyword".into(),
        }));
    }

    Ok(None)
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn infer_category(lowered: &str) -> String {
    if contains_any(lowered, &["contest", "hackathon", "竞赛", "美赛", "比赛"]) {
        "contest"
    } else if contains_any(lowered, &["renewal", "domain", "server", "ssl", "续费", "域名", "运维"])
    {
        "infra"
    } else if contains_any(lowered, &["lecture", "course", "exam", "homework", "课程", "实验", "作业", "考试"])
    {
        "class"
    } else if contains_any(lowered, &["deadline", "ddl", "截止"]) {
        "deadline"
    } else if contains_any(lowered, &["meeting", "sync", "call", "会议", "组会", "讨论"]) {
        "meeting"
    } else {
        "general"
    }
    .to_owned()
}

fn infer_priority(lowered: &str, is_deadline: bool) -> u8 {
    if contains_any(lowered, &["urgent", "asap", "critical", "immediate", "紧急", "务必", "立刻"]) {
        3
    } else if is_deadline {
        2
    } else {
        1
    }
}

fn derive_clean_title(ev: &HubInboxEvent, combined: &str) -> String {
    if let Some(t) = &ev.title {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            return truncate_chars(trimmed, 96);
        }
    }
    let first_line = combined
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Inbox item");
    truncate_chars(first_line, 96)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn extract_civil_date(
    original: &str,
    lowered: &str,
    anchor_date: Date,
) -> Result<Option<(Date, String)>> {
    // 1. Explicit ISO YYYY-MM-DD or YYYY/MM/DD in text.
    let bytes = original.as_bytes();
    if bytes.len() >= 10 {
        for i in 0..=(bytes.len() - 10) {
            if bytes[i].is_ascii_digit()
                && bytes[i + 1].is_ascii_digit()
                && bytes[i + 2].is_ascii_digit()
                && bytes[i + 3].is_ascii_digit()
                && matches!(bytes[i + 4], b'-' | b'/')
                && bytes[i + 5].is_ascii_digit()
                && bytes[i + 6].is_ascii_digit()
                && bytes[i + 7] == bytes[i + 4]
                && bytes[i + 8].is_ascii_digit()
                && bytes[i + 9].is_ascii_digit()
            {
                let normalized = original[i..i + 10].replace('/', "-");
                if let Ok(d) = time::date(&normalized) {
                    return Ok(Some((d, normalized)));
                }
            }
        }
    }

    // 2. Relative Chinese / English day tokens.
    if lowered.contains("day after tomorrow") || original.contains("后天") {
        let d = anchor_date
            .checked_add(jiff::Span::new().days(2))
            .map_err(Error::invalid)?;
        return Ok(Some((d, "day+2".into())));
    }
    if lowered.contains("tomorrow") || original.contains("明天") || original.contains("明日") {
        let d = anchor_date.tomorrow().map_err(Error::invalid)?;
        return Ok(Some((d, "tomorrow".into())));
    }
    if lowered.contains("today") || lowered.contains("tonight") || original.contains("今天") || original.contains("今晚")
    {
        return Ok(Some((anchor_date, "today".into())));
    }

    // 3. Upcoming weekday references (e.g. "周五", "星期三", "friday").
    let weekday_patterns: &[(&[&str], i8)] = &[
        (&["monday", "周一", "星期一"], 1),
        (&["tuesday", "周二", "星期二"], 2),
        (&["wednesday", "周三", "星期三"], 3),
        (&["thursday", "周四", "星期四"], 4),
        (&["friday", "周五", "星期五"], 5),
        (&["saturday", "周六", "星期六"], 6),
        (&["sunday", "周日", "周天", "星期日", "星期天"], 7),
    ];
    let cur_iso = anchor_date.weekday().to_monday_one_offset();
    for (pats, target_iso) in weekday_patterns {
        if pats.iter().any(|p| lowered.contains(p)) {
            let mut delta = i64::from(*target_iso - cur_iso);
            if delta <= 0 {
                delta += 7;
            }
            let d = anchor_date
                .checked_add(jiff::Span::new().days(delta))
                .map_err(Error::invalid)?;
            return Ok(Some((d, format!("weekday-{target_iso}"))));
        }
    }

    Ok(None)
}

fn extract_clock_hm(original: &str, lowered: &str) -> Option<(i8, i8, String)> {
    let pm_hint = original.contains("下午")
        || original.contains("晚上")
        || original.contains("今晚")
        || lowered.contains(" pm")
        || lowered.contains("p.m.");

    // Scan for `HH:MM` or `H:MM` patterns.
    let chars: Vec<char> = original.chars().collect();
    for idx in 0..chars.len() {
        if (chars[idx] == ':' || chars[idx] == '：') && idx >= 1 && idx + 2 < chars.len() {
            if !chars[idx + 1].is_ascii_digit() || !chars[idx + 2].is_ascii_digit() {
                continue;
            }
            let h_str: String = if idx >= 2 && chars[idx - 2].is_ascii_digit() && chars[idx - 1].is_ascii_digit() {
                chars[idx - 2..idx].iter().collect()
            } else if chars[idx - 1].is_ascii_digit() {
                chars[idx - 1..idx].iter().collect()
            } else {
                continue;
            };
            let m_str: String = chars[idx + 1..=idx + 2].iter().collect();
            if let (Ok(mut h), Ok(m)) = (h_str.parse::<i8>(), m_str.parse::<i8>())
                && (0..=23).contains(&h)
                && (0..=59).contains(&m)
            {
                if pm_hint && (1..=11).contains(&h) {
                    h += 12;
                }
                return Some((h, m, format!("{h:02}:{m:02}")));
            }
        }
    }

    // Chinese colloquial `下午3点` / `晚上8点`.
    for (idx, &ch) in chars.iter().enumerate() {
        if ch == '点' && idx >= 1 && chars[idx - 1].is_ascii_digit() {
            let h_str: String = if idx >= 2 && chars[idx - 2].is_ascii_digit() {
                chars[idx - 2..idx].iter().collect()
            } else {
                chars[idx - 1..idx].iter().collect()
            };
            if let Ok(mut h) = h_str.parse::<i8>()
                && (0..=23).contains(&h)
            {
                if pm_hint && (1..=11).contains(&h) {
                    h += 12;
                }
                let mins = if chars.get(idx + 1) == Some(&'半') { 30 } else { 0 };
                return Some((h, mins, format!("{h:02}:{mins:02}")));
            }
        }
    }
    None
}

fn civil_hm_to_ms(date: Date, hour: i8, minute: i8, zone: &TimeZone) -> Result<i64> {
    let t = Time::new(hour, minute, 0, 0).map_err(Error::invalid)?;
    Ok(zone
        .to_ambiguous_zoned(date.to_datetime(t))
        .compatible()
        .map_err(Error::invalid)?
        .timestamp()
        .as_millisecond())
}

/// Ingest a batch of [`HubInboxEvent`]s into `cal.db`, creating idempotent `tentative` proposals
/// (`source_ref = "aumn-hub:<id>"`, `external_id = "hub:<id>"`) and enqueuing proactive wakeups
/// for `aumn-agent` when high-confidence deadlines or meetings arrive!
pub fn ingest_hub_events_batch(
    db: &Db,
    consumer_key: &str,
    events_batch: &[HubInboxEvent],
    timezone_name: &str,
    configured_lists: &Lists,
) -> Result<HubIngestReport> {
    let default_list = if configured_lists.contains_key("inbox") {
        "inbox".to_owned()
    } else {
        configured_lists
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "inbox".into())
    };
    let now_ms = db::now_ms();
    let mut report = HubIngestReport::default();
    let mut max_id = load_local_hub_cursor(db, consumer_key)?;

    for item in events_batch {
        report.inspected_events += 1;
        max_id = max_id.max(item.id);
        let Some(sig) = extract_temporal_signal(item, timezone_name, now_ms)? else {
            continue;
        };

        let source_ref = format!("aumn-hub:{}", item.id);
        let external_id = format!("hub:{}", item.id);

        match sig.kind {
            ExtractedIntentKind::TimedEvent => {
                let ev: Event = events::create(
                    db,
                    NewEvent {
                        source_ref: Some(source_ref.clone()),
                        external_id: Some(external_id.clone()),
                        fields: EventFields {
                            title: sig.title.clone(),
                            description: item.body_text.clone(),
                            location: None,
                            category: sig.category.clone(),
                            event_kind: "span".into(),
                            all_day: false,
                            start_at_ms: sig.start_at_ms,
                            end_at_ms: sig.end_at_ms,
                            start_date: None,
                            end_date: None,
                            timezone: Some(timezone_name.to_owned()),
                            rrule: None,
                            priority: sig.priority,
                            confidence: Some(sig.confidence),
                            reminders: vec![15],
                        },
                    },
                    Actor::Agent,
                    true,
                    timezone_name,
                )?;
                if ev.version == 1 {
                    report.event_proposals_created += 1;
                    report.created_event_ids.push(ev.id.clone());
                }
                if sig.confidence >= 0.75 {
                    let env = build_proposal_wakeup(&ev.id, "event", &sig, item, now_ms);
                    if enqueue_wakeup(db, &env)? {
                        report.wakeups_enqueued += 1;
                    }
                }
            }
            ExtractedIntentKind::DeadlineTodo | ExtractedIntentKind::ActionTodo => {
                let td: Todo = todos::create(
                    db,
                    NewTodo {
                        source_ref: Some(source_ref.clone()),
                        external_id: Some(external_id.clone()),
                        fields: TodoFields {
                            list_slug: default_list.clone(),
                            parent_id: None,
                            title: sig.title.clone(),
                            notes: item.body_text.clone(),
                            due_date: sig.due_date.clone(),
                            due_at_ms: sig.due_at_ms,
                            scheduled_event_id: None,
                            goal_id: None,
                            tracked_item_id: None,
                            priority: sig.priority,
                        },
                    },
                    Actor::Agent,
                    true,
                    configured_lists,
                )?;
                if td.version == 1 {
                    report.todo_proposals_created += 1;
                    report.created_todo_ids.push(td.id.clone());
                }
                if sig.confidence >= 0.75 {
                    let env = build_proposal_wakeup(&td.id, "todo", &sig, item, now_ms);
                    if enqueue_wakeup(db, &env)? {
                        report.wakeups_enqueued += 1;
                    }
                }
            }
        }
    }

    report.last_processed_event_id = max_id;
    let added_proposals = (report.event_proposals_created + report.todo_proposals_created) as i64;
    let inspected = report.inspected_events as i64;
    db.write(|tx| {
        ensure_hub_cursor_table(tx)?;
        tx.execute(
            "INSERT INTO agent_hub_cursors(consumer_key,last_event_id,processed_count,proposals_created,updated_at_ms)
             VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(consumer_key) DO UPDATE SET
               last_event_id=max(agent_hub_cursors.last_event_id, excluded.last_event_id),
               processed_count=agent_hub_cursors.processed_count + excluded.processed_count,
               proposals_created=agent_hub_cursors.proposals_created + excluded.proposals_created,
               updated_at_ms=excluded.updated_at_ms",
            params![consumer_key, max_id, inspected, added_proposals, now_ms],
        )?;
        Ok(())
    })?;

    Ok(report)
}

/// Pull unread events directly from an `aumn-hub` transport (UDS or HTTP), ingest proposals,
/// and acknowledge the watermark back to `aumn-hub` `/v1/consumers/{id}/ack`.
pub async fn poll_and_ingest_from_hub(
    db: &Db,
    hub: &BridgeTransport,
    consumer_id: &str,
    batch_limit: usize,
    timezone_name: &str,
    configured_lists: &Lists,
) -> Result<HubIngestReport> {
    let cursor = load_local_hub_cursor(db, consumer_id)?;
    let page = hub.hub_fetch_inbox(cursor, batch_limit, None).await?;
    if page.events.is_empty() {
        return Ok(HubIngestReport {
            last_processed_event_id: cursor,
            ..Default::default()
        });
    }
    let cid = consumer_id.to_owned();
    let tz = timezone_name.to_owned();
    let lists = configured_lists.clone();
    let events_vec = page.events;
    let report = db
        .run(move |db| ingest_hub_events_batch(db, &cid, &events_vec, &tz, &lists))
        .await?;

    if report.last_processed_event_id > cursor {
        let _ = hub
            .hub_ack_cursor(report.last_processed_event_id, Some(consumer_id))
            .await;
    }
    Ok(report)
}

fn build_proposal_wakeup(
    local_id: &str,
    entity_kind: &str,
    sig: &ExtractedTemporalSignal,
    hub_ev: &HubInboxEvent,
    now_ms: i64,
) -> AgentWakeupEnvelope {
    let severity = if sig.priority >= 3 {
        WakeupSeverity::Urgent
    } else {
        WakeupSeverity::Notice
    };
    AgentWakeupEnvelope {
        wakeup_id: db::new_id(),
        dedup_key: format!("hub-proposal:{entity_kind}:{}", hub_ev.id),
        source_service: "aumn-cal".into(),
        trigger_kind: WakeupTriggerKind::HubTemporalProposal,
        severity,
        headline: format!("Proposed {entity_kind}: {}", sig.title),
        markdown_summary: format!(
            "- **Source**: `aumn-hub:{}` ({})\n- **Proposed {}**: `{}` (`{local_id}`)\n- **Confidence**: {:.0}% ({})",
            hub_ev.id,
            hub_ev.source,
            entity_kind,
            sig.title,
            sig.confidence * 100.0,
            sig.matched_phrase
        ),
        entity_refs: vec![
            format!("{entity_kind}:{local_id}"),
            format!("aumn-hub:{}", hub_ev.id),
        ],
        payload: json!({
            "entity_kind": entity_kind,
            "local_id": local_id,
            "hub_event_id": hub_ev.id,
            "hub_source": hub_ev.source,
            "signal": sig,
        }),
        created_at_ms: now_ms,
    }
}
