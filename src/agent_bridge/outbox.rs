use super::contracts::{
    AgentWakeupEnvelope, WakeupSeverity, WakeupTriggerKind,
};
use super::transport::BridgeTransport;
use crate::{
    db::{self, Db},
    error::{Error, Result},
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

const MAX_DELIVERY_ATTEMPTS: i64 = 8;

const OUTBOX_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS agent_wakeup_outbox (
    wakeup_id           TEXT PRIMARY KEY,
    dedup_key           TEXT NOT NULL UNIQUE,
    trigger_kind        TEXT NOT NULL,
    severity            TEXT NOT NULL,
    headline            TEXT NOT NULL,
    markdown_summary    TEXT NOT NULL,
    entity_refs_json    TEXT NOT NULL,
    payload_json        TEXT NOT NULL,
    state               TEXT NOT NULL DEFAULT 'pending'
                          CHECK (state IN ('pending', 'acked', 'snoozed', 'dead_letter')),
    attempts            INTEGER NOT NULL DEFAULT 0,
    next_attempt_at_ms  INTEGER NOT NULL,
    last_error          TEXT,
    created_at_ms       INTEGER NOT NULL,
    updated_at_ms       INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_wakeup_pending
  ON agent_wakeup_outbox(state, next_attempt_at_ms ASC, created_at_ms ASC);
";

pub fn ensure_outbox_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(OUTBOX_SCHEMA_SQL)?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredWakeup {
    pub envelope: AgentWakeupEnvelope,
    pub state: String,
    pub attempts: u32,
    pub next_attempt_at_ms: i64,
    pub last_error: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OutboxStats {
    pub pending_count: usize,
    pub snoozed_count: usize,
    pub acked_count: usize,
    pub dead_letter_count: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FlushReport {
    pub attempted: usize,
    pub delivered: usize,
    pub retry_scheduled: usize,
    pub dead_lettered: usize,
}

fn wakeup_row(row: &Row<'_>) -> rusqlite::Result<StoredWakeup> {
    let refs_raw: String = row.get("entity_refs_json")?;
    let refs_idx = row.as_ref().column_index("entity_refs_json")?;
    let payload_raw: String = row.get("payload_json")?;
    let payload_idx = row.as_ref().column_index("payload_json")?;
    let kind_str: String = row.get("trigger_kind")?;
    let sev_str: String = row.get("severity")?;

    Ok(StoredWakeup {
        envelope: AgentWakeupEnvelope {
            wakeup_id: row.get("wakeup_id")?,
            dedup_key: row.get("dedup_key")?,
            source_service: "aumn-cal".into(),
            trigger_kind: WakeupTriggerKind::from_str(&kind_str),
            severity: WakeupSeverity::from_str(&sev_str),
            headline: row.get("headline")?,
            markdown_summary: row.get("markdown_summary")?,
            entity_refs: db::decode(refs_raw, refs_idx)?,
            payload: db::decode(payload_raw, payload_idx)?,
            created_at_ms: row.get("created_at_ms")?,
        },
        state: row.get("state")?,
        attempts: row.get::<_, i64>("attempts")?.max(0) as u32,
        next_attempt_at_ms: row.get("next_attempt_at_ms")?,
        last_error: row.get("last_error")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

/// Enqueue a proactive [`AgentWakeupEnvelope`] idempotently by `dedup_key`.
/// Returns `Ok(true)` if newly inserted, or `Ok(false)` if an identical `dedup_key` already exists.
pub fn enqueue_wakeup(db: &Db, env: &AgentWakeupEnvelope) -> Result<bool> {
    if env.dedup_key.trim().is_empty() {
        return Err(Error::invalid("wakeup dedup_key cannot be empty"));
    }
    db.write(|tx| {
        ensure_outbox_table(tx)?;
        let exists: Option<String> = tx
            .query_row(
                "SELECT wakeup_id FROM agent_wakeup_outbox WHERE dedup_key=?1",
                [&env.dedup_key],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO agent_wakeup_outbox(
                wakeup_id,dedup_key,trigger_kind,severity,headline,markdown_summary,
                entity_refs_json,payload_json,state,attempts,next_attempt_at_ms,created_at_ms,updated_at_ms
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'pending',0,?9,?9,?9)",
            params![
                env.wakeup_id,
                env.dedup_key,
                env.trigger_kind.as_str(),
                env.severity.as_str(),
                env.headline,
                env.markdown_summary,
                db::encode(&env.entity_refs)?,
                db::encode(&env.payload)?,
                env.created_at_ms
            ],
        )?;
        Ok(true)
    })
}

/// List ready pending (and due snoozed) wakeups ordered by severity descending then creation time.
pub fn list_due_wakeups(db: &Db, now_ms: i64, limit: usize) -> Result<Vec<StoredWakeup>> {
    let lim = limit.clamp(1, 200) as i64;
    db.write(|tx| {
        ensure_outbox_table(tx)?;
        // Promote expired snoozed items back to pending.
        tx.execute(
            "UPDATE agent_wakeup_outbox SET state='pending', updated_at_ms=?1
             WHERE state='snoozed' AND next_attempt_at_ms <= ?1",
            [now_ms],
        )?;
        let mut items = tx
            .prepare_cached(
                "SELECT * FROM agent_wakeup_outbox
                 WHERE state='pending' AND next_attempt_at_ms <= ?1
                 ORDER BY created_at_ms ASC LIMIT ?2",
            )?
            .query_map(params![now_ms, lim], wakeup_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        items.sort_by(|a, b| {
            b.envelope
                .severity
                .cmp(&a.envelope.severity)
                .then_with(|| a.envelope.created_at_ms.cmp(&b.envelope.created_at_ms))
        });
        Ok(items)
    })
}

pub fn ack_wakeup(db: &Db, wakeup_id: &str) -> Result<StoredWakeup> {
    db.write(|tx| {
        ensure_outbox_table(tx)?;
        let now = db::now_ms();
        let changed = tx.execute(
            "UPDATE agent_wakeup_outbox SET state='acked', last_error=NULL, updated_at_ms=?2
             WHERE wakeup_id=?1",
            params![wakeup_id, now],
        )?;
        if changed == 0 {
            return Err(Error::NotFound("wakeup"));
        }
        Ok(tx.query_row(
            "SELECT * FROM agent_wakeup_outbox WHERE wakeup_id=?1",
            [wakeup_id],
            wakeup_row,
        )?)
    })
}

pub fn snooze_wakeup(db: &Db, wakeup_id: &str, snooze_mins: u32) -> Result<StoredWakeup> {
    if snooze_mins == 0 || snooze_mins > 10_080 {
        return Err(Error::invalid("snooze_mins must be 1..=10080"));
    }
    db.write(|tx| {
        ensure_outbox_table(tx)?;
        let now = db::now_ms();
        let resume_at = now.saturating_add(i64::from(snooze_mins) * 60_000);
        let changed = tx.execute(
            "UPDATE agent_wakeup_outbox SET state='snoozed', next_attempt_at_ms=?2, updated_at_ms=?3
             WHERE wakeup_id=?1",
            params![wakeup_id, resume_at, now],
        )?;
        if changed == 0 {
            return Err(Error::NotFound("wakeup"));
        }
        Ok(tx.query_row(
            "SELECT * FROM agent_wakeup_outbox WHERE wakeup_id=?1",
            [wakeup_id],
            wakeup_row,
        )?)
    })
}

pub fn outbox_stats(db: &Db) -> Result<OutboxStats> {
    db.read(|conn| {
        ensure_outbox_table(conn)?;
        let mut stats = OutboxStats::default();
        let mut stmt = conn.prepare_cached(
            "SELECT state, count(*) FROM agent_wakeup_outbox GROUP BY state",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (state, cnt) = row?;
            let c = cnt.max(0) as usize;
            match state.as_str() {
                "pending" => stats.pending_count = c,
                "snoozed" => stats.snoozed_count = c,
                "acked" => stats.acked_count = c,
                "dead_letter" => stats.dead_letter_count = c,
                _ => {}
            }
        }
        Ok(stats)
    })
}

/// Push pending wakeups to `aumn-agent` over `transport` (`wakeup_path`, e.g. `/v1/wakeups`),
/// applying exponential retry backoff and dead-letter transition after `MAX_DELIVERY_ATTEMPTS`.
pub async fn flush_outbox_to_agent(
    db: &Db,
    agent_transport: &BridgeTransport,
    wakeup_path: &str,
    batch_limit: usize,
) -> Result<FlushReport> {
    let now_ms = db::now_ms();
    let due = db
        .run(move |db| list_due_wakeups(db, now_ms, batch_limit))
        .await?;
    let mut report = FlushReport::default();

    for item in due {
        report.attempted += 1;
        let wid = item.envelope.wakeup_id.clone();
        match agent_transport
            .deliver_agent_wakeup(wakeup_path, &item.envelope)
            .await
        {
            Ok(()) => {
                let _ = db.run(move |db| ack_wakeup(db, &wid)).await;
                report.delivered += 1;
            }
            Err(err) => {
                let err_text = err.to_string();
                let next_attempts = i64::from(item.attempts) + 1;
                let dead = next_attempts >= MAX_DELIVERY_ATTEMPTS;
                let backoff_ms = 5_000_i64
                    .saturating_mul(1_i64 << next_attempts.min(10))
                    .min(3_600_000);
                let now = db::now_ms();
                let retry_at = now.saturating_add(backoff_ms);
                db.run(move |db| {
                    db.write(|tx| {
                        let new_state = if dead { "dead_letter" } else { "pending" };
                        tx.execute(
                            "UPDATE agent_wakeup_outbox SET state=?2, attempts=?3,
                             next_attempt_at_ms=?4, last_error=?5, updated_at_ms=?6
                             WHERE wakeup_id=?1",
                            params![wid, new_state, next_attempts, retry_at, err_text, now],
                        )?;
                        Ok(())
                    })
                })
                .await?;
                if dead {
                    report.dead_lettered += 1;
                } else {
                    report.retry_scheduled += 1;
                }
            }
        }
    }

    Ok(report)
}
