use crate::error::{Error, Result};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use subtle::ConstantTimeEq;

pub const HUB_CONSUMER_ID: &str = "aumn-cal";
pub const SIGNATURE_HEADER: &str = "x-aumn-signature-256";
pub const TIMESTAMP_HEADER: &str = "x-aumn-timestamp";
pub const IDEMPOTENCY_HEADER: &str = "idempotency-key";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum BridgeTarget {
    UnixSocket {
        socket_path: PathBuf,
    },
    Http {
        base_url: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BridgePeerConfig {
    pub target: BridgeTarget,
    pub bearer_token: Option<String>,
    pub signing_secret: Option<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_timeout_ms() -> u64 {
    10_000
}

impl BridgePeerConfig {
    pub fn validate(&self) -> Result<()> {
        if self.timeout_ms == 0 || self.timeout_ms > 120_000 {
            return Err(Error::invalid("BridgePeerConfig timeout_ms must be 1..=120000"));
        }
        match &self.target {
            BridgeTarget::UnixSocket { socket_path } => {
                if socket_path.as_os_str().is_empty() {
                    return Err(Error::invalid("Unix socket path cannot be empty"));
                }
            }
            BridgeTarget::Http { base_url } => {
                let parsed = url::Url::parse(base_url.trim()).map_err(Error::invalid)?;
                let is_https = parsed.scheme() == "https";
                let is_loopback_http = parsed.scheme() == "http"
                    && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
                if !is_https && !is_loopback_http {
                    return Err(Error::invalid(
                        "HTTP bridge peer must use HTTPS or loopback HTTP",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Wire-compatible representation of an event from `aumn-hub` `GET /v1/inbox`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HubInboxEvent {
    pub id: i64,
    pub source: String,
    #[serde(default)]
    pub event_type: String,
    pub conversation_id: Option<String>,
    pub sender_id: Option<String>,
    pub sender_name: Option<String>,
    pub title: Option<String>,
    #[serde(default)]
    pub body_text: String,
    #[serde(default)]
    pub occurred_at_ms: i64,
    #[serde(default)]
    pub received_at_ms: i64,
    #[serde(default)]
    pub metadata: Option<Value>,
}

/// Wire-compatible page returned by `aumn-hub` `GET /v1/inbox?after_id=...&limit=...`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HubInboxPage {
    #[serde(default)]
    pub events: Vec<HubInboxEvent>,
    pub next_after_id: Option<i64>,
    #[serde(default)]
    pub has_more: bool,
}

/// Wire-compatible consumer cursor returned by `aumn-hub` `GET/POST /v1/consumers/{id}[/ack]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubConsumerCursor {
    pub consumer_id: String,
    pub acked_event_id: i64,
    pub updated_at_ms: i64,
}

/// Wire-compatible backlog summary from `aumn-hub` `GET /v1/consumers/{id}/backlog`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubConsumerBacklog {
    pub consumer_id: String,
    pub acked_event_id: i64,
    pub latest_event_id: i64,
    pub pending_count: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HubAckRequest {
    pub event_id: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeupSeverity {
    Info,
    Notice,
    Urgent,
    Critical,
}

impl WakeupSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Notice => "notice",
            Self::Urgent => "urgent",
            Self::Critical => "critical",
        }
    }

    pub fn from_str(raw: &str) -> Self {
        match raw {
            "critical" => Self::Critical,
            "urgent" => Self::Urgent,
            "notice" => Self::Notice,
            _ => Self::Info,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeupTriggerKind {
    MorningBriefing,
    EveningBriefing,
    DeadlineWatchdog,
    ScheduleConflict,
    StalledTracking,
    GoalPaceAlert,
    HubTemporalProposal,
}

impl WakeupTriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MorningBriefing => "morning_briefing",
            Self::EveningBriefing => "evening_briefing",
            Self::DeadlineWatchdog => "deadline_watchdog",
            Self::ScheduleConflict => "schedule_conflict",
            Self::StalledTracking => "stalled_tracking",
            Self::GoalPaceAlert => "goal_pace_alert",
            Self::HubTemporalProposal => "hub_temporal_proposal",
        }
    }

    pub fn from_str(raw: &str) -> Self {
        match raw {
            "morning_briefing" => Self::MorningBriefing,
            "evening_briefing" => Self::EveningBriefing,
            "schedule_conflict" => Self::ScheduleConflict,
            "stalled_tracking" => Self::StalledTracking,
            "goal_pace_alert" => Self::GoalPaceAlert,
            "hub_temporal_proposal" => Self::HubTemporalProposal,
            _ => Self::DeadlineWatchdog,
        }
    }
}

/// Outbound proactive wakeup envelope sent from `aumn-cal` to `aumn-agent` (via UDS, HTTP webhook,
/// or polled via `/v1/bridge/wakeups` / MCP `pending_wakeups`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentWakeupEnvelope {
    pub wakeup_id: String,
    pub dedup_key: String,
    pub source_service: String,
    pub trigger_kind: WakeupTriggerKind,
    pub severity: WakeupSeverity,
    pub headline: String,
    pub markdown_summary: String,
    pub entity_refs: Vec<String>,
    pub payload: Value,
    pub created_at_ms: i64,
}

/// Compute an HMAC-SHA256 webhook signature `sha256=<hex>` over `{timestamp_ms}.{body}`.
pub fn compute_bridge_signature(secret: &str, timestamp_ms: i64, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let mut ctx = hmac::Context::with_key(&key);
    ctx.update(timestamp_ms.to_string().as_bytes());
    ctx.update(b".");
    ctx.update(body);
    let tag = ctx.sign();
    let mut hex = String::with_capacity(7 + 64);
    hex.push_str("sha256=");
    for b in tag.as_ref() {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Verify an incoming `x-aumn-signature-256` header in constant time within `max_skew_ms`.
pub fn verify_bridge_signature(
    secret: &str,
    timestamp_ms: i64,
    now_ms: i64,
    max_skew_ms: i64,
    body: &[u8],
    provided_signature: &str,
) -> bool {
    if (now_ms - timestamp_ms).abs() > max_skew_ms.max(0) {
        return false;
    }
    let expected = compute_bridge_signature(secret, timestamp_ms, body);
    let mut buf = [0u8; 71];
    let trimmed = provided_signature.trim();
    let copy_len = trimmed.len().min(71);
    for (dst, &src) in buf[..copy_len].iter_mut().zip(&trimmed.as_bytes()[..copy_len]) {
        *dst = src.to_ascii_lowercase();
    }
    let len_ok = (trimmed.len() as u64).ct_eq(&71u64);
    let sig_ok = buf.ct_eq(expected.as_bytes());
    bool::from(len_ok & sig_ok)
}
