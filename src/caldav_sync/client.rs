use super::conflict::ConflictStrategy;
use super::delta_engine::{
    CalDavCollection, ReconcileReport, plan_collection_delta, reconcile_collection_changes,
    upsert_collection, validate_dav_server_url,
};
use super::protocol::{
    DavRequestSpec, MultiStatusDocument, build_calendar_home_propfind,
    build_list_collections_propfind, build_principal_discovery_propfind, normalize_etag,
    parse_multistatus_xml,
};
use crate::{
    config,
    db::Db,
    error::{Error, Result},
};
use reqwest::{
    Method, StatusCode,
    header::{CONTENT_TYPE, ETAG, IF_MATCH, IF_NONE_MATCH},
};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Clone)]
pub enum DavAuth {
    None,
    Basic { username: String, password: String },
    Bearer { token: String },
}

#[derive(Clone)]
pub struct CalDavHttpClient {
    base_url: Url,
    auth: DavAuth,
    http: reqwest::Client,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveredAccountEndpoints {
    pub principal_url: String,
    pub calendar_home_url: String,
    pub schedule_inbox_url: Option<String>,
    pub schedule_outbox_url: Option<String>,
    pub collections: Vec<DiscoveredCollection>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveredCollection {
    pub href: String,
    pub display_name: String,
    pub sync_token: Option<String>,
    pub ctag: Option<String>,
    pub color: Option<String>,
    pub supported_components: Vec<String>,
    pub read_only: bool,
}

#[derive(Clone, Debug)]
pub struct RawDavReply {
    pub status: StatusCode,
    pub etag: Option<String>,
    pub body: String,
}

impl CalDavHttpClient {
    pub fn new(server_url: &str, auth: DavAuth) -> Result<Self> {
        let base_url = validate_dav_server_url(server_url)?;
        let http = config::http_client()
            .build()
            .map_err(|e| Error::Internal(e.into()))?;
        Ok(Self {
            base_url,
            auth,
            http,
        })
    }

    pub fn resolve_url(&self, path_or_url: &str) -> Result<Url> {
        if path_or_url.starts_with("https://") || path_or_url.starts_with("http://") {
            let target = validate_dav_server_url(path_or_url)?;
            if target.origin() != self.base_url.origin() {
                return Err(Error::invalid(
                    "cross-origin CalDAV href rejected for credential safety",
                ));
            }
            return Ok(target);
        }
        self.base_url.join(path_or_url).map_err(Error::invalid)
    }

    pub async fn execute_spec(&self, spec: &DavRequestSpec) -> Result<RawDavReply> {
        let target_url = self.resolve_url(&spec.path_or_url)?;
        let method = Method::from_bytes(spec.method.as_bytes()).map_err(Error::invalid)?;
        let mut req = self
            .http
            .request(method, target_url)
            .header(CONTENT_TYPE, spec.content_type)
            .header("Prefer", "return=minimal");

        if let Some(depth) = spec.depth {
            req = req.header("Depth", depth.header_value());
        }
        if let Some(etag) = &spec.if_match {
            req = req.header(IF_MATCH, format!("\"{}\"", normalize_etag(etag)));
        } else if spec.if_none_match_star {
            req = req.header(IF_NONE_MATCH, "*");
        }

        req = match &self.auth {
            DavAuth::None => req,
            DavAuth::Basic { username, password } => req.basic_auth(username, Some(password)),
            DavAuth::Bearer { token } => req.bearer_auth(token),
        };

        if !spec.body.is_empty() {
            req = req.body(spec.body.clone());
        }

        let resp = req
            .send()
            .await
            .map_err(|e| Error::Unavailable(format!("CalDAV request failed: {}", e.without_url())))?;
        let status = resp.status();
        let etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(normalize_etag);
        let body = resp
            .text()
            .await
            .map_err(|e| Error::Unavailable(e.without_url().to_string()))?;
        Ok(RawDavReply { status, etag, body })
    }

    pub async fn execute_multistatus(&self, spec: &DavRequestSpec) -> Result<MultiStatusDocument> {
        let reply = self.execute_spec(spec).await?;
        if reply.status == StatusCode::UNAUTHORIZED || reply.status == StatusCode::FORBIDDEN {
            return Err(Error::Unauthorized);
        }
        if reply.status != StatusCode::MULTI_STATUS && !reply.status.is_success() {
            return Err(Error::Unavailable(format!(
                "CalDAV {} {} returned HTTP {}",
                spec.method, spec.path_or_url, reply.status
            )));
        }
        parse_multistatus_xml(&reply.body)
    }

    /// Run RFC 5397 + RFC 4791 3-step principal -> calendar-home -> collections discovery.
    pub async fn discover(&self) -> Result<DiscoveredAccountEndpoints> {
        let step1 = build_principal_discovery_propfind(self.base_url.path());
        let doc1 = self.execute_multistatus(&step1).await?;
        let principal_url = doc1
            .responses
            .iter()
            .find_map(|r| r.current_user_principal.clone())
            .unwrap_or_else(|| self.base_url.path().to_owned());

        let step2 = build_calendar_home_propfind(&principal_url);
        let doc2 = self.execute_multistatus(&step2).await?;
        let calendar_home_url = doc2
            .responses
            .iter()
            .find_map(|r| r.calendar_home_set.clone())
            .unwrap_or_else(|| principal_url.clone());
        let schedule_inbox_url = doc2
            .responses
            .iter()
            .find_map(|r| r.schedule_inbox_url.clone());
        let schedule_outbox_url = doc2
            .responses
            .iter()
            .find_map(|r| r.schedule_outbox_url.clone());

        let step3 = build_list_collections_propfind(&calendar_home_url);
        let doc3 = self.execute_multistatus(&step3).await?;
        let mut collections = Vec::new();
        for item in doc3.responses {
            if !item.is_calendar {
                continue;
            }
            let supports_vevent = item.supported_components.is_empty()
                || item.supported_components.iter().any(|c| c == "VEVENT");
            if !supports_vevent {
                continue;
            }
            let read_only = item.privileges.can_read
                && !(item.privileges.can_write || item.privileges.can_write_content);
            let display_name = item
                .display_name
                .unwrap_or_else(|| item.href.trim_end_matches('/').rsplit('/').next().unwrap_or("Calendar").to_owned());
            collections.push(DiscoveredCollection {
                href: item.href,
                display_name,
                sync_token: item.sync_token,
                ctag: item.ctag,
                color: item.calendar_color,
                supported_components: item.supported_components,
                read_only,
            });
        }

        Ok(DiscoveredAccountEndpoints {
            principal_url,
            calendar_home_url,
            schedule_inbox_url,
            schedule_outbox_url,
            collections,
        })
    }

    /// Execute a full incremental delta cycle (`sync-collection` with `410 Gone` fallback to
    /// `PROPFIND`, batched `calendar-multiget`, local 3-way conflict reconciliation, and outbound
    /// conditional `PUT`/`DELETE` delivery) for a registered collection!
    pub async fn sync_collection(
        &self,
        db: &Db,
        account_id: &str,
        collection: &CalDavCollection,
        strategy: ConflictStrategy,
        default_tz: &str,
    ) -> Result<ReconcileReport> {
        let bindings = load_collection_bindings(db, &collection.id).await?;
        let initial_plan = plan_collection_delta(collection, &bindings, None, false)?;
        let first_reply = self.execute_spec(&initial_plan.initial_request).await?;

        let (manifest, forced_full) = if matches!(
            first_reply.status,
            StatusCode::GONE | StatusCode::FORBIDDEN | StatusCode::PRECONDITION_FAILED
        ) && collection.sync_token.is_some()
        {
            // Expired sync-token (410 Gone) -> fall back to full ETag PROPFIND!
            let fallback_plan = plan_collection_delta(collection, &bindings, None, true)?;
            let doc = self.execute_multistatus(&fallback_plan.initial_request).await?;
            (doc, true)
        } else if first_reply.status == StatusCode::MULTI_STATUS || first_reply.status.is_success() {
            (parse_multistatus_xml(&first_reply.body)?, false)
        } else {
            return Err(Error::Unavailable(format!(
                "CalDAV delta sync returned HTTP {}",
                first_reply.status
            )));
        };

        let delta = plan_collection_delta(collection, &bindings, Some(&manifest), forced_full)?;
        let mut fetched_docs = Vec::with_capacity(delta.multiget_batches.len() + 1);
        if manifest.responses.iter().any(|r| r.calendar_data.is_some()) {
            fetched_docs.push(manifest);
        }
        for multiget in &delta.multiget_batches {
            fetched_docs.push(self.execute_multistatus(multiget).await?);
        }

        let cid = collection.id.clone();
        let deleted = delta.deleted_remote_hrefs.clone();
        let next_st = delta.next_sync_token.clone();
        let next_ct = delta.next_ctag.clone();
        let tz = default_tz.to_owned();
        let mut report = db
            .run(move |db| {
                reconcile_collection_changes(
                    db,
                    &cid,
                    strategy,
                    &fetched_docs,
                    &deleted,
                    next_st.as_deref(),
                    next_ct.as_deref(),
                    &tz,
                )
            })
            .await?;

        // Deliver outbound conditional PUT/DELETE mutations back to the CalDAV server.
        for outbound in &report.outbound_requests {
            let reply = self.execute_spec(outbound).await?;
            if reply.status == StatusCode::PRECONDITION_FAILED {
                // Concurrent remote edit occurred between delta pull and PUT; next sync cycle
                // will fetch and 3-way merge cleanly.
                continue;
            }
            if outbound.method == "PUT"
                && reply.status.is_success()
                && let Some(new_etag) = reply.etag
            {
                let cid2 = collection.id.clone();
                let href2 = outbound.path_or_url.clone();
                db.run(move |db| {
                    db.write(|tx| {
                        tx.execute(
                            "UPDATE caldav_item_bindings SET remote_etag=?3 WHERE collection_id=?1 AND resource_href=?2",
                            rusqlite::params![cid2, href2, new_etag],
                        )?;
                        Ok(())
                    })
                })
                .await?;
            }
        }

        let _ = upsert_collection(
            db,
            account_id,
            &collection.collection_href,
            &collection.display_name,
            delta.next_sync_token.as_deref(),
            delta.next_ctag.as_deref(),
            collection.color.as_deref(),
            collection.read_only,
        );
        report.outbound_requests.shrink_to_fit();
        Ok(report)
    }
}

async fn load_collection_bindings(
    db: &Db,
    collection_id: &str,
) -> Result<Vec<super::delta_engine::CalDavBinding>> {
    let cid = collection_id.to_owned();
    db.run(move |db| {
        db.read(|conn| {
            super::delta_engine::ensure_caldav_tables(conn)?;
            let mut stmt =
                conn.prepare_cached("SELECT * FROM caldav_item_bindings WHERE collection_id=?1")?;
            let rows = stmt.query_map([&cid], |row| {
                let raw: String = row.get("base_snapshot_json")?;
                let idx = row.as_ref().column_index("base_snapshot_json")?;
                Ok(super::delta_engine::CalDavBinding {
                    collection_id: row.get("collection_id")?,
                    resource_href: row.get("resource_href")?,
                    ics_uid: row.get("ics_uid")?,
                    local_event_id: row.get("local_event_id")?,
                    remote_etag: row.get("remote_etag")?,
                    last_local_version: row.get("last_local_version")?,
                    base_snapshot: crate::db::decode(raw, idx)?,
                    updated_at_ms: row.get("updated_at_ms")?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    })
    .await
}
