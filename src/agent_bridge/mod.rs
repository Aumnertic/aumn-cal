pub mod action_gateway;
pub mod briefing;
pub mod contracts;
pub mod hub_ingestor;
pub mod outbox;
pub mod prompt_context;
pub mod transport;
pub mod watchdog;

pub use action_gateway::{
    AgentBridgeCommand, AgentCommandBatchRequest, AgentCommandBatchResponse,
    CommandExecutionReceipt, execute_agent_command_batch,
};
pub use briefing::{
    BriefingConflictPair, BriefingEdition, BriefingEventEntry, BriefingGoalSnapshot, BriefingQuery,
    BriefingTodoEntry, ExecutiveBriefing, generate_briefing,
};
pub use contracts::{
    AgentWakeupEnvelope, BridgePeerConfig, BridgeTarget, HUB_CONSUMER_ID, HubAckRequest,
    HubConsumerBacklog, HubConsumerCursor, HubInboxEvent, HubInboxPage, WakeupSeverity,
    WakeupTriggerKind, compute_bridge_signature, verify_bridge_signature,
};
pub use hub_ingestor::{
    ExtractedIntentKind, ExtractedTemporalSignal, HubIngestReport, extract_temporal_signal,
    ingest_hub_events_batch, load_local_hub_cursor, poll_and_ingest_from_hub,
};
pub use outbox::{
    FlushReport, OutboxStats, StoredWakeup, ack_wakeup, enqueue_wakeup, flush_outbox_to_agent,
    list_due_wakeups, outbox_stats, snooze_wakeup,
};
pub use prompt_context::{
    PromptSection, TemporalContextQuery, TemporalPromptContext, build_temporal_prompt_context,
    estimate_text_tokens,
};
use serde::Deserialize;
pub use transport::{BridgeTransport, RawBridgeResponse, TransportHealth};
pub use watchdog::{
    DeadlineAlert, DeadlineTier, GoalDriftAlert, ScheduleConflictAlert, StalledTrackingAlert,
    WatchdogScanOptions, WatchdogScanReport, run_watchdog_scan,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubBatchIngestRequest {
    #[serde(default = "default_consumer_key")]
    pub consumer_key: String,
    pub events: Vec<HubInboxEvent>,
}

fn default_consumer_key() -> String {
    HUB_CONSUMER_ID.into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeupListQuery {
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeupAckBody {
    pub snooze_mins: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Actor,
        db::Db,
        events::{self, EventFields, NewEvent},
        goals::{self, GoalFields, Milestone, NewGoal},
        time,
        todos::{self, NewTodo, TodoFields},
    };
    use axum::{
        Json, Router,
        extract::{Path, Query},
        http::HeaderMap,
        routing::{get, post},
    };
    use serde_json::{Map, Value, json};
    use std::{
        collections::BTreeMap,
        sync::{
            Arc,
            atomic::{AtomicI64, AtomicUsize, Ordering},
        },
    };
    use tokio::net::UnixListener;

    #[test]
    fn hmac_signing_briefing_watchdog_prompt_context_and_command_gateway_work() {
        let body = br#"{"wakeup_id":"w1"}"#;
        let sig = compute_bridge_signature("top-secret", 1_800_000_000_000, body);
        assert!(verify_bridge_signature(
            "top-secret",
            1_800_000_000_000,
            1_800_000_010_000,
            60_000,
            body,
            &sig
        ));
        assert!(!verify_bridge_signature(
            "wrong-secret",
            1_800_000_000_000,
            1_800_000_010_000,
            60_000,
            body,
            &sig
        ));

        let db = Db::open(":memory:".as_ref()).unwrap();
        let tz = "Asia/Shanghai";
        let zone = time::zone(tz).unwrap();
        let lists = BTreeMap::from([(String::from("inbox"), String::from("@default"))]);
        let now_ms = time::parse_in("2027-06-10T09:00:00", &zone).unwrap();

        // Create two overlapping meetings today + an urgent deadline todo in 3 hours + an active goal
        for (title, s_str, e_str) in [
            ("Product Review", "2027-06-10T10:00:00", "2027-06-10T11:30:00"),
            ("Infra Incident Call", "2027-06-10T11:00:00", "2027-06-10T12:00:00"),
        ] {
            events::create(
                &db,
                NewEvent {
                    source_ref: None,
                    external_id: None,
                    fields: EventFields {
                        title: title.into(),
                        description: String::new(),
                        location: Some("Room 302".into()),
                        category: "meeting".into(),
                        event_kind: "span".into(),
                        all_day: false,
                        start_at_ms: Some(time::parse_in(s_str, &zone).unwrap()),
                        end_at_ms: Some(time::parse_in(e_str, &zone).unwrap()),
                        start_date: None,
                        end_date: None,
                        timezone: Some(tz.into()),
                        rrule: None,
                        priority: 2,
                        confidence: None,
                        reminders: vec![15],
                    },
                },
                Actor::Human,
                false,
                tz,
            )
            .unwrap();
        }

        let due_ms = time::parse_in("2027-06-10T11:30:00", &zone).unwrap();
        todos::create(
            &db,
            NewTodo {
                source_ref: None,
                external_id: None,
                fields: TodoFields {
                    list_slug: "inbox".into(),
                    parent_id: None,
                    title: "Submit security audit".into(),
                    notes: String::new(),
                    due_date: None,
                    due_at_ms: Some(due_ms),
                    scheduled_event_id: None,
                    goal_id: None,
                    tracked_item_id: None,
                    priority: 3,
                },
            },
            Actor::Human,
            false,
            &lists,
        )
        .unwrap();

        goals::create(
            &db,
            NewGoal {
                id: None,
                source_ref: None,
                external_id: None,
                fields: GoalFields {
                    title: "Q2 Trilogy Launch".into(),
                    summary: String::new(),
                    category: "infra".into(),
                    horizon: "quarter".into(),
                    target_date: Some("2027-06-15".into()),
                    milestones: vec![Milestone {
                        id: "m1".into(),
                        title: "Bridge complete".into(),
                        done: false,
                        target_date: None,
                    }],
                    progress_pct: None,
                    priority: 3,
                },
            },
            Actor::Human,
        )
        .unwrap();

        // 1. Morning Briefing detects the 30-minute overlap, focus slots, and urgent todo
        let morning = generate_briefing(
            &db,
            BriefingEdition::Morning,
            BriefingQuery {
                date: Some("2027-06-10".into()),
                min_focus_slot_mins: Some(45),
                stalled_tracking_days: Some(5),
            },
            tz,
            now_ms,
        )
        .unwrap();
        assert_eq!(morning.today_events.len(), 2);
        assert_eq!(morning.schedule_conflicts.len(), 1);
        assert_eq!(morning.schedule_conflicts[0].overlap_mins, 30);
        assert!(morning.markdown.contains("Morning Briefing"));

        // 2. Watchdog detects T-4h deadline + schedule conflict and deduplicates on re-run!
        let scan1 = run_watchdog_scan(
            &db,
            WatchdogScanOptions {
                horizon_hours: Some(72),
                stalled_tracking_days: Some(5),
                enqueue_outbox: true,
                now_ms: Some(now_ms),
            },
            tz,
        )
        .unwrap();
        assert_eq!(scan1.deadline_alerts.len(), 1);
        assert_eq!(scan1.deadline_alerts[0].tier, DeadlineTier::Urgent4h);
        assert_eq!(scan1.conflict_alerts.len(), 1);
        assert!(scan1.newly_enqueued_wakeups >= 2);

        let scan2 = run_watchdog_scan(
            &db,
            WatchdogScanOptions {
                horizon_hours: Some(72),
                stalled_tracking_days: Some(5),
                enqueue_outbox: true,
                now_ms: Some(now_ms),
            },
            tz,
        )
        .unwrap();
        assert_eq!(scan2.newly_enqueued_wakeups, 0, "dedup_key must suppress duplicates");

        // 3. Token-budgeted `<temporal_context>` stays within tight budget
        let ctx = build_temporal_prompt_context(
            &db,
            TemporalContextQuery {
                max_tokens: Some(320),
                lookahead_hours: Some(24),
                include_proposals: true,
                now_ms: Some(now_ms),
                cache_bucket_mins: Some(15),
            },
            tz,
        )
        .unwrap();
        assert!(ctx.rendered_prompt.starts_with("<temporal_context>"));
        assert!(ctx.estimated_tokens <= 340);
    }

    #[tokio::test]
    async fn bidirectional_uds_bridge_pulls_hub_inbox_extracts_proposals_and_pushes_signed_wakeups() {
        let temp = tempfile::tempdir().unwrap();
        let hub_sock = temp.path().join("mock_hub.sock");
        let agent_sock = temp.path().join("mock_agent.sock");

        let acked_cursor = Arc::new(AtomicI64::new(0));
        let received_wakeups = Arc::new(AtomicUsize::new(0));

        // Spawn mock `aumn-hub` over Unix Domain Socket
        let ack_clone = acked_cursor.clone();
        let hub_router = Router::new()
            .route(
                "/v1/inbox",
                get(|Query(q): Query<BTreeMap<String, String>>| async move {
                    let after: i64 = q.get("after_id").and_then(|s| s.parse().ok()).unwrap_or(0);
                    if after >= 102 {
                        return Json(json!({ "events": [], "next_after_id": null, "has_more": false }));
                    }
                    Json(json!({
                        "events": [
                            {
                                "id": 101,
                                "source": "telegram",
                                "event_type": "message",
                                "title": "实验室组会通知",
                                "body_text": "明天下午3点召开实验室组会讨论模型部署",
                                "occurred_at_ms": 1_812_585_600_000_i64,
                                "received_at_ms": 1_812_585_600_000_i64
                            },
                            {
                                "id": 102,
                                "source": "email",
                                "event_type": "mail",
                                "title": "服务器域名续费截止",
                                "body_text": "请于 2027-06-15 18:00 前完成域名续费 DDL",
                                "occurred_at_ms": 1_812_585_600_000_i64,
                                "received_at_ms": 1_812_585_600_000_i64
                            }
                        ],
                        "next_after_id": 102,
                        "has_more": false
                    }))
                }),
            )
            .route(
                "/v1/consumers/{id}/ack",
                post(move |Path(cid): Path<String>, Json(req): Json<HubAckRequest>| {
                    let ack_clone = ack_clone.clone();
                    async move {
                        ack_clone.store(req.event_id, Ordering::SeqCst);
                        Json(HubConsumerCursor {
                            consumer_id: cid,
                            acked_event_id: req.event_id,
                            updated_at_ms: 1_812_585_605_000,
                        })
                    }
                }),
            );
        let hub_listener = UnixListener::bind(&hub_sock).unwrap();
        let hub_task = tokio::spawn(async move {
            let _ = axum::serve(hub_listener, hub_router).await;
        });

        // Spawn mock `aumn-agent` over Unix Domain Socket verifying HMAC-SHA256 signature!
        let wake_clone = received_wakeups.clone();
        let agent_router = Router::new().route(
            "/v1/wakeups",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let wake_clone = wake_clone.clone();
                async move {
                    let ts: i64 = headers
                        .get(contracts::TIMESTAMP_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse().ok())
                        .unwrap();
                    let sig = headers
                        .get(contracts::SIGNATURE_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap();
                    assert!(verify_bridge_signature(
                        "shared-bridge-hmac",
                        ts,
                        ts,
                        60_000,
                        &body,
                        sig
                    ));
                    wake_clone.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "accepted": true }))
                }
            }),
        );
        let agent_listener = UnixListener::bind(&agent_sock).unwrap();
        let agent_task = tokio::spawn(async move {
            let _ = axum::serve(agent_listener, agent_router).await;
        });

        let db = Db::open(":memory:".as_ref()).unwrap();
        let lists = BTreeMap::from([(String::from("inbox"), String::from("@default"))]);

        let hub_transport = BridgeTransport::new(BridgePeerConfig {
            target: BridgeTarget::UnixSocket {
                socket_path: hub_sock,
            },
            bearer_token: Some("hub-token".into()),
            signing_secret: None,
            timeout_ms: 5_000,
        })
        .unwrap();

        let ingest_rep = poll_and_ingest_from_hub(
            &db,
            &hub_transport,
            "aumn-cal",
            50,
            "Asia/Shanghai",
            &lists,
        )
        .await
        .unwrap();

        assert_eq!(ingest_rep.inspected_events, 2);
        assert_eq!(ingest_rep.event_proposals_created, 1);
        assert_eq!(ingest_rep.todo_proposals_created, 1);
        assert_eq!(acked_cursor.load(Ordering::SeqCst), 102);

        // Confirm the hub-extracted proposal via action gateway by `source_ref = "aumn-hub:101"`!
        let batch_res = execute_agent_command_batch(
            &db,
            AgentCommandBatchRequest {
                commands: vec![AgentBridgeCommand::ConfirmProposal {
                    target_id: None,
                    source_ref: Some("aumn-hub:101".into()),
                    patch: Map::<String, Value>::new(),
                }],
            },
            Actor::Human,
            "Asia/Shanghai",
            &lists,
        )
        .unwrap();
        assert_eq!(batch_res.succeeded, 1);
        assert_eq!(
            batch_res.receipts[0].new_status.as_deref(),
            Some("confirmed")
        );

        // Push pending wakeups to mock `aumn-agent` over UDS!
        let agent_transport = BridgeTransport::new(BridgePeerConfig {
            target: BridgeTarget::UnixSocket {
                socket_path: agent_sock,
            },
            bearer_token: Some("agent-token".into()),
            signing_secret: Some("shared-bridge-hmac".into()),
            timeout_ms: 5_000,
        })
        .unwrap();

        let flush_rep = flush_outbox_to_agent(&db, &agent_transport, "/v1/wakeups", 20)
            .await
            .unwrap();
        assert_eq!(flush_rep.delivered, 2);
        assert_eq!(received_wakeups.load(Ordering::SeqCst), 2);
        assert_eq!(outbox_stats(&db).unwrap().acked_count, 2);

        hub_task.abort();
        agent_task.abort();
    }
}
