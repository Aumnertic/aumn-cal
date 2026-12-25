use super::outbox::{ack_wakeup, snooze_wakeup};
use crate::{
    auth::Actor,
    db::Db,
    error::{Error, Result},
    events::{self, Action, Event},
    todos::{self, Lists, Todo},
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AgentBridgeCommand {
    /// Confirm a tentative event or todo proposal by local `id` or `source_ref` (e.g. `"aumn-hub:1024"`).
    ConfirmProposal {
        target_id: Option<String>,
        source_ref: Option<String>,
        #[serde(default)]
        patch: Map<String, Value>,
    },
    /// Dismiss a tentative event or todo proposal by local `id` or `source_ref`.
    DismissProposal {
        target_id: Option<String>,
        source_ref: Option<String>,
        note: Option<String>,
    },
    /// Complete an active todo by local `id` or `source_ref`.
    CompleteTodo {
        target_id: Option<String>,
        source_ref: Option<String>,
    },
    /// Acknowledge or snooze a proactive wakeup envelope.
    ResolveWakeup {
        wakeup_id: String,
        snooze_mins: Option<u32>,
    },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCommandBatchRequest {
    pub commands: Vec<AgentBridgeCommand>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommandExecutionReceipt {
    pub index: usize,
    pub ok: bool,
    pub entity_kind: Option<&'static str>,
    pub entity_id: Option<String>,
    pub new_status: Option<String>,
    pub detail: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentCommandBatchResponse {
    pub succeeded: usize,
    pub failed: usize,
    pub receipts: Vec<CommandExecutionReceipt>,
}

enum ResolvedEntity {
    Event(Event),
    Todo(Todo),
}

fn resolve_proposal_or_entity(
    db: &Db,
    target_id: Option<&str>,
    source_ref: Option<&str>,
) -> Result<ResolvedEntity> {
    db.read(|conn| {
        if let Some(id) = target_id {
            if let Some(ev) = Event::load(conn, id)? {
                return Ok(ResolvedEntity::Event(ev));
            }
            if let Some(td) = Todo::load(conn, id)? {
                return Ok(ResolvedEntity::Todo(td));
            }
            return Err(Error::NotFound("proposal or item"));
        }
        if let Some(sref) = source_ref {
            if let Some(ev) = conn
                .query_row(
                    "SELECT * FROM visible_calendar_events WHERE source_ref=?1 ORDER BY updated_at_ms DESC LIMIT 1",
                    [sref],
                    Event::row,
                )
                .optional()?
            {
                return Ok(ResolvedEntity::Event(ev));
            }
            if let Some(td) = conn
                .query_row(
                    "SELECT * FROM todos WHERE source_ref=?1 ORDER BY updated_at_ms DESC LIMIT 1",
                    [sref],
                    Todo::row,
                )
                .optional()?
            {
                return Ok(ResolvedEntity::Todo(td));
            }
            return Err(Error::NotFound("item for source_ref"));
        }
        Err(Error::invalid("supply either `target_id` or `source_ref`"))
    })
}

/// Execute a batch of cross-service agent commands (`ConfirmProposal`, `DismissProposal`,
/// `CompleteTodo`, `ResolveWakeup`) returning per-command structured receipts.
pub fn execute_agent_command_batch(
    db: &Db,
    req: AgentCommandBatchRequest,
    actor: Actor,
    timezone_name: &str,
    configured_lists: &Lists,
) -> Result<AgentCommandBatchResponse> {
    if req.commands.is_empty() || req.commands.len() > 100 {
        return Err(Error::invalid("commands batch must contain 1..=100 operations"));
    }

    let mut receipts = Vec::with_capacity(req.commands.len());
    let mut succeeded = 0usize;
    let mut failed = 0usize;

    for (index, cmd) in req.commands.into_iter().enumerate() {
        let outcome = execute_one_command(db, cmd, actor, timezone_name, configured_lists);
        match outcome {
            Ok((kind, id, status, detail)) => {
                succeeded += 1;
                receipts.push(CommandExecutionReceipt {
                    index,
                    ok: true,
                    entity_kind: Some(kind),
                    entity_id: Some(id),
                    new_status: Some(status),
                    detail,
                });
            }
            Err(err) => {
                failed += 1;
                receipts.push(CommandExecutionReceipt {
                    index,
                    ok: false,
                    entity_kind: None,
                    entity_id: None,
                    new_status: None,
                    detail: json!({ "error": err.to_string() }),
                });
            }
        }
    }

    Ok(AgentCommandBatchResponse {
        succeeded,
        failed,
        receipts,
    })
}

fn execute_one_command(
    db: &Db,
    cmd: AgentBridgeCommand,
    actor: Actor,
    timezone_name: &str,
    configured_lists: &Lists,
) -> Result<(&'static str, String, String, Value)> {
    match cmd {
        AgentBridgeCommand::ConfirmProposal {
            target_id,
            source_ref,
            patch,
        } => match resolve_proposal_or_entity(db, target_id.as_deref(), source_ref.as_deref())? {
            ResolvedEntity::Event(ev) => {
                let updated = events::action(
                    db,
                    &ev.id,
                    "confirm",
                    Action {
                        version: ev.version,
                        patch,
                        note: Some("confirmed via agent bridge".into()),
                    },
                    actor,
                    timezone_name,
                    None,
                )?;
                Ok((
                    "event",
                    updated.id.clone(),
                    updated.status.clone(),
                    serde_json::to_value(updated).unwrap_or_else(|_| json!({})),
                ))
            }
            ResolvedEntity::Todo(td) => {
                let updated = todos::action(
                    db,
                    &td.id,
                    "confirm",
                    Action {
                        version: td.version,
                        patch,
                        note: None,
                    },
                    configured_lists,
                )?;
                Ok((
                    "todo",
                    updated.id.clone(),
                    updated.status.clone(),
                    serde_json::to_value(updated).unwrap_or_else(|_| json!({})),
                ))
            }
        },
        AgentBridgeCommand::DismissProposal {
            target_id,
            source_ref,
            note,
        } => match resolve_proposal_or_entity(db, target_id.as_deref(), source_ref.as_deref())? {
            ResolvedEntity::Event(ev) => {
                let updated = events::action(
                    db,
                    &ev.id,
                    "dismiss",
                    Action {
                        version: ev.version,
                        patch: Map::new(),
                        note,
                    },
                    actor,
                    timezone_name,
                    None,
                )?;
                Ok((
                    "event",
                    updated.id.clone(),
                    updated.status.clone(),
                    serde_json::to_value(updated).unwrap_or_else(|_| json!({})),
                ))
            }
            ResolvedEntity::Todo(td) => {
                let updated = todos::action(
                    db,
                    &td.id,
                    "dismiss",
                    Action {
                        version: td.version,
                        patch: Map::new(),
                        note: None,
                    },
                    configured_lists,
                )?;
                Ok((
                    "todo",
                    updated.id.clone(),
                    updated.status.clone(),
                    serde_json::to_value(updated).unwrap_or_else(|_| json!({})),
                ))
            }
        },
        AgentBridgeCommand::CompleteTodo {
            target_id,
            source_ref,
        } => match resolve_proposal_or_entity(db, target_id.as_deref(), source_ref.as_deref())? {
            ResolvedEntity::Todo(td) => {
                let updated = todos::action(
                    db,
                    &td.id,
                    "complete",
                    Action {
                        version: td.version,
                        patch: Map::new(),
                        note: None,
                    },
                    configured_lists,
                )?;
                Ok((
                    "todo",
                    updated.id.clone(),
                    updated.status.clone(),
                    serde_json::to_value(updated).unwrap_or_else(|_| json!({})),
                ))
            }
            ResolvedEntity::Event(_) => {
                Err(Error::invalid("CompleteTodo cannot target a calendar event"))
            }
        },
        AgentBridgeCommand::ResolveWakeup {
            wakeup_id,
            snooze_mins,
        } => {
            let stored = match snooze_mins {
                Some(mins) => snooze_wakeup(db, &wakeup_id, mins)?,
                None => ack_wakeup(db, &wakeup_id)?,
            };
            Ok((
                "wakeup",
                stored.envelope.wakeup_id.clone(),
                stored.state.clone(),
                serde_json::to_value(stored).unwrap_or_else(|_| json!({})),
            ))
        }
    }
}
