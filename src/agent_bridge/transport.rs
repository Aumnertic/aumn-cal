use super::contracts::{
    AgentWakeupEnvelope, BridgePeerConfig, BridgeTarget, HUB_CONSUMER_ID, HubAckRequest,
    HubConsumerBacklog, HubConsumerCursor, HubInboxPage, IDEMPOTENCY_HEADER, SIGNATURE_HEADER,
    TIMESTAMP_HEADER, compute_bridge_signature,
};
use crate::{
    config,
    db,
    error::{Error, Result},
};
use http_body_util::{BodyExt, Full};
use hyper::{
    Request,
    body::Bytes,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HOST, USER_AGENT},
};
use hyper_util::rt::TokioIo;
use reqwest::Method;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::net::UnixStream;

const CIRCUIT_OPEN_THRESHOLD: u32 = 4;
const CIRCUIT_COOLDOWN_MS: i64 = 30_000;

#[derive(Clone)]
pub struct BridgeTransport {
    peer: BridgePeerConfig,
    http_client: reqwest::Client,
    consecutive_failures: Arc<AtomicU32>,
    circuit_open_until_ms: Arc<AtomicI64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TransportHealth {
    pub consecutive_failures: u32,
    pub circuit_open: bool,
    pub circuit_open_until_ms: Option<i64>,
}

#[derive(Debug)]
pub struct RawBridgeResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl BridgeTransport {
    pub fn new(peer: BridgePeerConfig) -> Result<Self> {
        peer.validate()?;
        let http_client = config::http_client()
            .timeout(Duration::from_millis(peer.timeout_ms))
            .build()
            .map_err(|e| Error::Internal(e.into()))?;
        Ok(Self {
            peer,
            http_client,
            consecutive_failures: Arc::new(AtomicU32::new(0)),
            circuit_open_until_ms: Arc::new(AtomicI64::new(0)),
        })
    }

    pub fn health(&self, now_ms: i64) -> TransportHealth {
        let failures = self.consecutive_failures.load(Ordering::Relaxed);
        let until = self.circuit_open_until_ms.load(Ordering::Relaxed);
        let open = until > now_ms;
        TransportHealth {
            consecutive_failures: failures,
            circuit_open: open,
            circuit_open_until_ms: open.then_some(until),
        }
    }

    fn check_circuit(&self, now_ms: i64) -> Result<()> {
        let until = self.circuit_open_until_ms.load(Ordering::Relaxed);
        if until > now_ms {
            return Err(Error::Unavailable(format!(
                "bridge peer circuit breaker open for another {}ms",
                until - now_ms
            )));
        }
        Ok(())
    }

    fn record_success(&self) {
        self.consecutive_failures.store(0, Ordering::Relaxed);
        self.circuit_open_until_ms.store(0, Ordering::Relaxed);
    }

    fn record_failure(&self, now_ms: i64) {
        let count = self.consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if count >= CIRCUIT_OPEN_THRESHOLD {
            self.circuit_open_until_ms
                .store(now_ms.saturating_add(CIRCUIT_COOLDOWN_MS), Ordering::Relaxed);
        }
    }

    pub async fn send_raw(
        &self,
        method: &str,
        path_and_query: &str,
        json_body: Option<&[u8]>,
        idempotency_key: Option<&str>,
    ) -> Result<RawBridgeResponse> {
        let now_ms = db::now_ms();
        self.check_circuit(now_ms)?;

        let signature = match (&self.peer.signing_secret, json_body) {
            (Some(sec), Some(body)) => Some(compute_bridge_signature(sec, now_ms, body)),
            (Some(sec), None) => Some(compute_bridge_signature(sec, now_ms, b"")),
            _ => None,
        };

        let result = match &self.peer.target {
            BridgeTarget::UnixSocket { socket_path } => {
                tokio::time::timeout(
                    Duration::from_millis(self.peer.timeout_ms),
                    send_over_uds(
                        socket_path,
                        method,
                        path_and_query,
                        self.peer.bearer_token.as_deref(),
                        idempotency_key,
                        signature.as_deref(),
                        now_ms,
                        json_body,
                    ),
                )
                .await
                .map_err(|_| Error::Unavailable("UDS bridge request timed out".into()))?
            }
            BridgeTarget::Http { base_url } => {
                self.send_over_http(
                    base_url,
                    method,
                    path_and_query,
                    idempotency_key,
                    signature.as_deref(),
                    now_ms,
                    json_body,
                )
                .await
            }
        };

        match result {
            Ok(resp) if resp.status < 500 => {
                self.record_success();
                Ok(resp)
            }
            Ok(resp) => {
                self.record_failure(now_ms);
                Err(Error::Unavailable(format!(
                    "bridge peer returned HTTP {} on {} {}",
                    resp.status, method, path_and_query
                )))
            }
            Err(err) => {
                self.record_failure(now_ms);
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_over_http(
        &self,
        base_url: &str,
        method: &str,
        path_and_query: &str,
        idempotency_key: Option<&str>,
        signature: Option<&str>,
        timestamp_ms: i64,
        json_body: Option<&[u8]>,
    ) -> Result<RawBridgeResponse> {
        let base = base_url.trim_end_matches('/');
        let rel = if path_and_query.starts_with('/') {
            path_and_query.to_owned()
        } else {
            format!("/{path_and_query}")
        };
        let full_url = format!("{base}{rel}");
        let req_method = Method::from_bytes(method.as_bytes()).map_err(Error::invalid)?;
        let mut builder = self
            .http_client
            .request(req_method, &full_url)
            .header(ACCEPT, "application/json")
            .header(TIMESTAMP_HEADER, timestamp_ms.to_string());

        if let Some(tok) = &self.peer.bearer_token {
            builder = builder.bearer_auth(tok);
        }
        if let Some(idem) = idempotency_key {
            builder = builder.header(IDEMPOTENCY_HEADER, idem);
        }
        if let Some(sig) = signature {
            builder = builder.header(SIGNATURE_HEADER, sig);
        }
        if let Some(body) = json_body {
            builder = builder
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_vec());
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| Error::Unavailable(format!("HTTP bridge error: {}", e.without_url())))?;
        let status = resp.status().as_u16();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| Error::Unavailable(e.without_url().to_string()))?;
        Ok(RawBridgeResponse {
            status,
            body: bytes.to_vec(),
        })
    }

    pub async fn get_json<T: DeserializeOwned>(&self, path_and_query: &str) -> Result<T> {
        let resp = self.send_raw("GET", path_and_query, None, None).await?;
        decode_bridge_json(&resp)
    }

    pub async fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path_and_query: &str,
        payload: &B,
        idempotency_key: Option<&str>,
    ) -> Result<T> {
        let bytes = serde_json::to_vec(payload).map_err(|e| Error::Internal(e.into()))?;
        let resp = self
            .send_raw("POST", path_and_query, Some(&bytes), idempotency_key)
            .await?;
        decode_bridge_json(&resp)
    }

    // --- Typed `aumn-hub` client helpers ---

    pub async fn hub_fetch_inbox(
        &self,
        after_id: i64,
        limit: usize,
        source_filter: Option<&str>,
    ) -> Result<HubInboxPage> {
        let lim = limit.clamp(1, 200);
        let mut path = format!("/v1/inbox?after_id={after_id}&limit={lim}");
        if let Some(src) = source_filter {
            let encoded: String = url::form_urlencoded::byte_serialize(src.as_bytes()).collect();
            path.push_str(&format!("&source={encoded}"));
        }
        self.get_json(&path).await
    }

    pub async fn hub_get_backlog(&self, consumer_id: Option<&str>) -> Result<HubConsumerBacklog> {
        let cid = consumer_id.unwrap_or(HUB_CONSUMER_ID);
        self.get_json(&format!("/v1/consumers/{cid}/backlog")).await
    }

    pub async fn hub_ack_cursor(
        &self,
        event_id: i64,
        consumer_id: Option<&str>,
    ) -> Result<HubConsumerCursor> {
        let cid = consumer_id.unwrap_or(HUB_CONSUMER_ID);
        self.post_json(
            &format!("/v1/consumers/{cid}/ack"),
            &HubAckRequest { event_id },
            None,
        )
        .await
    }

    // --- Typed `aumn-agent` proactive wakeup delivery ---

    pub async fn deliver_agent_wakeup(
        &self,
        wakeup_path: &str,
        envelope: &AgentWakeupEnvelope,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(envelope).map_err(|e| Error::Internal(e.into()))?;
        let resp = self
            .send_raw(
                "POST",
                wakeup_path,
                Some(&bytes),
                Some(&envelope.wakeup_id),
            )
            .await?;
        if !(200..300).contains(&resp.status) {
            return Err(Error::Unavailable(format!(
                "agent rejected wakeup delivery with HTTP {}",
                resp.status
            )));
        }
        Ok(())
    }
}

fn decode_bridge_json<T: DeserializeOwned>(resp: &RawBridgeResponse) -> Result<T> {
    if resp.status == 401 {
        return Err(Error::Unauthorized);
    }
    if resp.status == 403 {
        return Err(Error::Forbidden);
    }
    if resp.status == 404 {
        return Err(Error::NotFound("bridge resource"));
    }
    if !(200..300).contains(&resp.status) {
        let msg = String::from_utf8_lossy(&resp.body);
        return Err(Error::Unavailable(format!(
            "bridge HTTP {}: {}",
            resp.status,
            msg.trim()
        )));
    }
    serde_json::from_slice(&resp.body).map_err(|e| {
        Error::Unavailable(format!("invalid JSON response from bridge peer: {e}"))
    })
}

#[allow(clippy::too_many_arguments)]
async fn send_over_uds(
    socket_path: &Path,
    method: &str,
    path_and_query: &str,
    bearer_token: Option<&str>,
    idempotency_key: Option<&str>,
    signature: Option<&str>,
    timestamp_ms: i64,
    json_body: Option<&[u8]>,
) -> Result<RawBridgeResponse> {
    let stream = UnixStream::connect(socket_path).await.map_err(|e| {
        Error::Unavailable(format!(
            "connect Unix socket {}: {e}",
            socket_path.display()
        ))
    })?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| Error::Unavailable(format!("UDS HTTP handshake failed: {e}")))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });

    let uri = if path_and_query.starts_with('/') {
        path_and_query.to_owned()
    } else {
        format!("/{path_and_query}")
    };
    let mut req = Request::builder()
        .method(method)
        .uri(&uri)
        .header(HOST, "localhost")
        .header(USER_AGENT, concat!("aumn-cal/", env!("CARGO_PKG_VERSION")))
        .header(ACCEPT, "application/json")
        .header(TIMESTAMP_HEADER, timestamp_ms.to_string());

    if let Some(token) = bearer_token {
        req = req.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(idem) = idempotency_key {
        req = req.header(IDEMPOTENCY_HEADER, idem);
    }
    if let Some(sig) = signature {
        req = req.header(SIGNATURE_HEADER, sig);
    }
    if json_body.is_some() {
        req = req.header(CONTENT_TYPE, "application/json");
    }

    let payload = Bytes::copy_from_slice(json_body.unwrap_or(&[]));
    let request = req
        .body(Full::new(payload))
        .map_err(|e| Error::Internal(e.into()))?;
    let response = sender
        .send_request(request)
        .await
        .map_err(|e| Error::Unavailable(format!("UDS request failed: {e}")))?;
    let status = response.status().as_u16();
    let collected = response
        .into_body()
        .collect()
        .await
        .map_err(|e| Error::Unavailable(format!("UDS read body failed: {e}")))?
        .to_bytes();

    Ok(RawBridgeResponse {
        status,
        body: collected.to_vec(),
    })
}
