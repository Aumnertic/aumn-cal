use super::conflict::{
    ConflictStrategy, MergeAction, SyncEventSnapshot, resolve_three_way,
};
use super::protocol::{
    DavRequestSpec, MultiStatusDocument, build_calendar_multiget_report,
    build_collection_etag_propfind, build_conditional_delete, build_conditional_put,
    build_sync_collection_report, normalize_etag,
};
use crate::{
    db::{self, Db},
    error::{Error, Result},
    events::{Event, EventFields, NewEvent},
    recurrence::parser::{escape_ics_text, fold_ics_line, parse_schedule_from_ics},
    time,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MULTIGET_CHUNK_SIZE: usize = 50;

const CALDAV_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS caldav_accounts (
    id                  TEXT PRIMARY KEY,
    name                TEXT NOT NULL,
    provider_kind       TEXT NOT NULL,
    server_url          TEXT NOT NULL,
    principal_url       TEXT,
    calendar_home_url   TEXT,
    username            TEXT NOT NULL DEFAULT '',
    conflict_strategy   TEXT NOT NULL DEFAULT 'field_level_three_way',
    enabled             INTEGER NOT NULL DEFAULT 1,
    created_at_ms       INTEGER NOT NULL,
    updated_at_ms       INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS caldav_collections (
    id                  TEXT PRIMARY KEY,
    account_id          TEXT NOT NULL REFERENCES caldav_accounts(id) ON DELETE CASCADE,
    collection_href     TEXT NOT NULL,
    display_name        TEXT NOT NULL,
    sync_token          TEXT,
    ctag                TEXT,
    color               TEXT,
    read_only           INTEGER NOT NULL DEFAULT 0,
    last_sync_at_ms     INTEGER,
    updated_at_ms       INTEGER NOT NULL,
    UNIQUE(account_id, collection_href)
);

CREATE TABLE IF NOT EXISTS caldav_item_bindings (
    collection_id       TEXT NOT NULL REFERENCES caldav_collections(id) ON DELETE CASCADE,
    resource_href       TEXT NOT NULL,
    ics_uid             TEXT NOT NULL,
    local_event_id      TEXT NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    remote_etag         TEXT,
    last_local_version  INTEGER NOT NULL,
    base_snapshot_json  TEXT NOT NULL,
    updated_at_ms       INTEGER NOT NULL,
    PRIMARY KEY(collection_id, resource_href),
    UNIQUE(collection_id, local_event_id)
);

CREATE TABLE IF NOT EXISTS caldav_conflict_log (
    id                  TEXT PRIMARY KEY,
    collection_id       TEXT NOT NULL,
    local_event_id      TEXT NOT NULL,
    resource_href       TEXT NOT NULL,
    action_taken        TEXT NOT NULL,
    collision_count     INTEGER NOT NULL,
    details_json        TEXT NOT NULL,
    created_at_ms       INTEGER NOT NULL
);
";

pub fn ensure_caldav_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(CALDAV_SCHEMA_SQL)?;
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CalDavAccount {
    pub id: String,
    pub name: String,
    pub provider_kind: String,
    pub server_url: String,
    pub principal_url: Option<String>,
    pub calendar_home_url: Option<String>,
    pub username: String,
    pub conflict_strategy: ConflictStrategy,
    pub enabled: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewCalDavAccount {
    pub name: String,
    #[serde(default = "default_provider_kind")]
    pub provider_kind: String,
    pub server_url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub conflict_strategy: ConflictStrategy,
}

fn default_provider_kind() -> String {
    "generic_caldav".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CalDavCollection {
    pub id: String,
    pub account_id: String,
    pub collection_href: String,
    pub display_name: String,
    pub sync_token: Option<String>,
    pub ctag: Option<String>,
    pub color: Option<String>,
    pub read_only: bool,
    pub last_sync_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CalDavBinding {
    pub collection_id: String,
    pub resource_href: String,
    pub ics_uid: String,
    pub local_event_id: String,
    pub remote_etag: Option<String>,
    pub last_local_version: i64,
    pub base_snapshot: SyncEventSnapshot,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConflictLogEntry {
    pub id: String,
    pub collection_id: String,
    pub local_event_id: String,
    pub resource_href: String,
    pub action_taken: String,
    pub collision_count: usize,
    pub details_json: serde_json::Value,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DeltaPlan {
    pub initial_request: DavRequestSpec,
    pub multiget_batches: Vec<DavRequestSpec>,
    pub deleted_remote_hrefs: Vec<String>,
    pub unchanged_count: usize,
    pub next_sync_token: Option<String>,
    pub next_ctag: Option<String>,
}

impl Default for DavRequestSpec {
    fn default() -> Self {
        Self {
            method: "PROPFIND",
            path_or_url: String::new(),
            depth: None,
            content_type: "application/xml; charset=utf-8",
            if_match: None,
            if_none_match_star: false,
            body: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ReconcileReport {
    pub created_local: usize,
    pub updated_local: usize,
    pub deleted_local: usize,
    pub conflicts_resolved: usize,
    pub forked_proposals: usize,
    pub outbound_requests: Vec<DavRequestSpec>,
}

fn strategy_to_str(s: ConflictStrategy) -> &'static str {
    match s {
        ConflictStrategy::FieldLevelThreeWay => "field_level_three_way",
        ConflictStrategy::PreferHigherSequence => "prefer_higher_sequence",
        ConflictStrategy::PreferNewerTimestamp => "prefer_newer_timestamp",
        ConflictStrategy::PreferLocal => "prefer_local",
        ConflictStrategy::PreferRemote => "prefer_remote",
        ConflictStrategy::ForkConflictCopy => "fork_conflict_copy",
    }
}

fn strategy_from_str(s: &str) -> ConflictStrategy {
    match s {
        "prefer_higher_sequence" => ConflictStrategy::PreferHigherSequence,
        "prefer_newer_timestamp" => ConflictStrategy::PreferNewerTimestamp,
        "prefer_local" => ConflictStrategy::PreferLocal,
        "prefer_remote" => ConflictStrategy::PreferRemote,
        "fork_conflict_copy" => ConflictStrategy::ForkConflictCopy,
        _ => ConflictStrategy::FieldLevelThreeWay,
    }
}

fn account_row(row: &Row<'_>) -> rusqlite::Result<CalDavAccount> {
    let strat: String = row.get("conflict_strategy")?;
    Ok(CalDavAccount {
        id: row.get("id")?,
        name: row.get("name")?,
        provider_kind: row.get("provider_kind")?,
        server_url: row.get("server_url")?,
        principal_url: row.get("principal_url")?,
        calendar_home_url: row.get("calendar_home_url")?,
        username: row.get("username")?,
        conflict_strategy: strategy_from_str(&strat),
        enabled: row.get::<_, i64>("enabled")? != 0,
        created_at_ms: row.get("created_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

fn collection_row(row: &Row<'_>) -> rusqlite::Result<CalDavCollection> {
    Ok(CalDavCollection {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        collection_href: row.get("collection_href")?,
        display_name: row.get("display_name")?,
        sync_token: row.get("sync_token")?,
        ctag: row.get("ctag")?,
        color: row.get("color")?,
        read_only: row.get::<_, i64>("read_only")? != 0,
        last_sync_at_ms: row.get("last_sync_at_ms")?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

fn binding_row(row: &Row<'_>) -> rusqlite::Result<CalDavBinding> {
    let snap_raw: String = row.get("base_snapshot_json")?;
    let col_idx = row.as_ref().column_index("base_snapshot_json")?;
    Ok(CalDavBinding {
        collection_id: row.get("collection_id")?,
        resource_href: row.get("resource_href")?,
        ics_uid: row.get("ics_uid")?,
        local_event_id: row.get("local_event_id")?,
        remote_etag: row.get("remote_etag")?,
        last_local_version: row.get("last_local_version")?,
        base_snapshot: db::decode(snap_raw, col_idx)?,
        updated_at_ms: row.get("updated_at_ms")?,
    })
}

pub fn create_account(db: &Db, req: NewCalDavAccount) -> Result<CalDavAccount> {
    if req.name.trim().is_empty() {
        return Err(Error::invalid("CalDAV account name is required"));
    }
    validate_dav_server_url(&req.server_url)?;
    db.write(|tx| {
        ensure_caldav_tables(tx)?;
        let id = db::new_id();
        let now = db::now_ms();
        let acc = CalDavAccount {
            id: id.clone(),
            name: req.name.trim().to_owned(),
            provider_kind: req.provider_kind.trim().to_owned(),
            server_url: req.server_url.trim().to_owned(),
            principal_url: None,
            calendar_home_url: None,
            username: req.username.trim().to_owned(),
            conflict_strategy: req.conflict_strategy,
            enabled: true,
            created_at_ms: now,
            updated_at_ms: now,
        };
        tx.execute(
            "INSERT INTO caldav_accounts(id,name,provider_kind,server_url,username,conflict_strategy,enabled,created_at_ms,updated_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,1,?7,?7)",
            params![
                acc.id,
                acc.name,
                acc.provider_kind,
                acc.server_url,
                acc.username,
                strategy_to_str(acc.conflict_strategy),
                now
            ],
        )?;
        Ok(acc)
    })
}

pub fn list_accounts(db: &Db) -> Result<Vec<CalDavAccount>> {
    db.read(|conn| {
        ensure_caldav_tables(conn)?;
        Ok(conn
            .prepare_cached("SELECT * FROM caldav_accounts ORDER BY created_at_ms, id")?
            .query_map([], account_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

pub fn upsert_collection(
    db: &Db,
    account_id: &str,
    collection_href: &str,
    display_name: &str,
    sync_token: Option<&str>,
    ctag: Option<&str>,
    color: Option<&str>,
    read_only: bool,
) -> Result<CalDavCollection> {
    db.write(|tx| {
        ensure_caldav_tables(tx)?;
        let now = db::now_ms();
        let existing_id: Option<String> = tx
            .query_row(
                "SELECT id FROM caldav_collections WHERE account_id=?1 AND collection_href=?2",
                params![account_id, collection_href],
                |r| r.get(0),
            )
            .optional()?;
        let id = existing_id.unwrap_or_else(db::new_id);
        tx.execute(
            "INSERT INTO caldav_collections(id,account_id,collection_href,display_name,sync_token,ctag,color,read_only,updated_at_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT(account_id, collection_href) DO UPDATE SET
               display_name=excluded.display_name,
               sync_token=coalesce(excluded.sync_token, caldav_collections.sync_token),
               ctag=coalesce(excluded.ctag, caldav_collections.ctag),
               color=coalesce(excluded.color, caldav_collections.color),
               read_only=excluded.read_only,
               updated_at_ms=excluded.updated_at_ms",
            params![
                id,
                account_id,
                collection_href,
                display_name,
                sync_token,
                ctag,
                color,
                i64::from(read_only),
                now
            ],
        )?;
        Ok(tx.query_row(
            "SELECT * FROM caldav_collections WHERE id=?1",
            [&id],
            collection_row,
        )?)
    })
}

pub fn list_conflicts(db: &Db, limit: usize) -> Result<Vec<ConflictLogEntry>> {
    db.read(|conn| {
        ensure_caldav_tables(conn)?;
        let lim = limit.clamp(1, 200) as i64;
        let mut stmt = conn.prepare_cached(
            "SELECT id,collection_id,local_event_id,resource_href,action_taken,collision_count,details_json,created_at_ms
             FROM caldav_conflict_log ORDER BY created_at_ms DESC, id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([lim], |row| {
            let raw_json: String = row.get(6)?;
            let col_idx = row.as_ref().column_index("details_json")?;
            Ok(ConflictLogEntry {
                id: row.get(0)?,
                collection_id: row.get(1)?,
                local_event_id: row.get(2)?,
                resource_href: row.get(3)?,
                action_taken: row.get(4)?,
                collision_count: row.get::<_, i64>(5)?.max(0) as usize,
                details_json: db::decode(raw_json, col_idx)?,
                created_at_ms: row.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

pub fn validate_dav_server_url(raw: &str) -> Result<url::Url> {
    let parsed = url::Url::parse(raw.trim()).map_err(Error::invalid)?;
    let is_https = parsed.scheme() == "https";
    let is_loopback_http = parsed.scheme() == "http"
        && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !is_https && !is_loopback_http {
        return Err(Error::invalid(
            "CalDAV server URL must use HTTPS or loopback HTTP",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.fragment().is_some() {
        return Err(Error::invalid(
            "CalDAV URL must not embed credentials or fragments",
        ));
    }
    Ok(parsed)
}

/// Build the initial delta query for a collection (`REPORT sync-collection` if `sync_token` is
/// available, otherwise `PROPFIND Depth: 1` ETag manifest), and given a Multi-Status manifest
/// response, classify changed vs deleted vs unchanged resources into batched `calendar-multiget` requests!
pub fn plan_collection_delta(
    collection: &CalDavCollection,
    existing_bindings: &[CalDavBinding],
    manifest: Option<&MultiStatusDocument>,
    force_full_etag_scan: bool,
) -> Result<DeltaPlan> {
    let initial_request = if !force_full_etag_scan && collection.sync_token.is_some() {
        build_sync_collection_report(&collection.collection_href, collection.sync_token.as_deref())
    } else {
        build_collection_etag_propfind(&collection.collection_href)
    };

    let Some(doc) = manifest else {
        return Ok(DeltaPlan {
            initial_request,
            ..Default::default()
        });
    };

    let binding_by_href: BTreeMap<&str, &CalDavBinding> = existing_bindings
        .iter()
        .map(|b| (b.resource_href.as_str(), b))
        .collect();

    let is_incremental_delta = !force_full_etag_scan && collection.sync_token.is_some();
    let mut to_fetch = Vec::<String>::new();
    let mut deleted_hrefs = Vec::<String>::new();
    let mut seen_hrefs = BTreeSet::<String>::new();
    let mut unchanged_count = 0usize;
    let mut next_ctag = collection.ctag.clone();

    for item in &doc.responses {
        if item.href.trim_end_matches('/') == collection.collection_href.trim_end_matches('/')
            || item.is_collection
        {
            if let Some(ct) = &item.ctag {
                next_ctag = Some(ct.clone());
            }
            continue;
        }
        seen_hrefs.insert(item.href.clone());

        if matches!(item.status_code, 404 | 410) {
            if binding_by_href.contains_key(item.href.as_str()) {
                deleted_hrefs.push(item.href.clone());
            }
            continue;
        }

        let remote_etag = item.etag.as_deref().map(normalize_etag);
        if let Some(bound) = binding_by_href.get(item.href.as_str())
            && remote_etag.is_some()
            && remote_etag == bound.remote_etag
        {
            unchanged_count += 1;
            continue;
        }
        // Only queue a multiget if `calendar-data` was not already inline in the response.
        if item.calendar_data.is_none() {
            to_fetch.push(item.href.clone());
        }
    }

    // In full PROPFIND mode (not RFC 6578 delta mode), any previously bound href absent from
    // the collection manifest was deleted remotely.
    if !is_incremental_delta {
        for bound in existing_bindings {
            if !seen_hrefs.contains(&bound.resource_href) {
                deleted_hrefs.push(bound.resource_href.clone());
            }
        }
    }

    let mut multiget_batches = Vec::new();
    for chunk in to_fetch.chunks(MULTIGET_CHUNK_SIZE) {
        multiget_batches.push(build_calendar_multiget_report(
            &collection.collection_href,
            chunk,
        )?);
    }

    Ok(DeltaPlan {
        initial_request,
        multiget_batches,
        deleted_remote_hrefs: deleted_hrefs,
        unchanged_count,
        next_sync_token: doc.sync_token.clone().or_else(|| collection.sync_token.clone()),
        next_ctag,
    })
}

/// Apply fetched CalDAV resources (`calendar-multiget` responses + deleted hrefs) into `cal.db`
/// using 3-way field-level conflict resolution, and emit outbound conditional `PUT`/`DELETE` requests
/// for local mutations and merged conflict outcomes!
pub fn reconcile_collection_changes(
    db: &Db,
    collection_id: &str,
    strategy: ConflictStrategy,
    fetched_docs: &[MultiStatusDocument],
    deleted_hrefs: &[String],
    next_sync_token: Option<&str>,
    next_ctag: Option<&str>,
    default_tz: &str,
) -> Result<ReconcileReport> {
    db.write(|tx| {
        ensure_caldav_tables(tx)?;
        let collection: CalDavCollection = tx
            .query_row(
                "SELECT * FROM caldav_collections WHERE id=?1",
                [collection_id],
                collection_row,
            )
            .optional()?
            .ok_or(Error::NotFound("caldav collection"))?;

        let bindings: Vec<CalDavBinding> = tx
            .prepare_cached("SELECT * FROM caldav_item_bindings WHERE collection_id=?1")?
            .query_map([collection_id], binding_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut by_href: BTreeMap<String, CalDavBinding> = bindings
            .into_iter()
            .map(|b| (b.resource_href.clone(), b))
            .collect();
        let mut handled_local_ids = BTreeSet::<String>::new();
        let mut report = ReconcileReport::default();

        // 1. Apply remote deletions.
        for href in deleted_hrefs {
            if let Some(bound) = by_href.remove(href) {
                handled_local_ids.insert(bound.local_event_id.clone());
                if let Some(mut local_ev) = Event::load(tx, &bound.local_event_id)?
                    && local_ev.status != "cancelled"
                {
                    let old = local_ev.clone();
                    local_ev.status = "cancelled".into();
                    local_ev.advance(tx)?;
                    local_ev.save(tx, Some(&old), "sync:caldav", "cancelled", None)?;
                    report.deleted_local += 1;
                }
                tx.execute(
                    "DELETE FROM caldav_item_bindings WHERE collection_id=?1 AND resource_href=?2",
                    params![collection_id, href],
                )?;
            }
        }

        // 2. Apply fetched remote items with echo suppression & 3-way conflict merge.
        for doc in fetched_docs {
            for item in &doc.responses {
                let Some(ics_raw) = item.calendar_data.as_deref() else {
                    continue;
                };
                let remote_snap = parse_remote_ics_snapshot(
                    ics_raw,
                    item.etag.as_deref().map(normalize_etag),
                    default_tz,
                )?;

                if let Some(bound) = by_href.get(&item.href).cloned() {
                    handled_local_ids.insert(bound.local_event_id.clone());
                    // Echo suppression: identical ETag to last recorded binding.
                    if remote_snap.etag.is_some() && remote_snap.etag == bound.remote_etag {
                        continue;
                    }
                    let Some(local_ev) = Event::load(tx, &bound.local_event_id)? else {
                        continue;
                    };
                    let local_snap = snapshot_from_event(&local_ev, bound.remote_etag.clone());
                    let outcome = resolve_three_way(
                        Some(&bound.base_snapshot),
                        &local_snap,
                        &remote_snap,
                        if collection.read_only {
                            ConflictStrategy::PreferRemote
                        } else {
                            strategy
                        },
                    );

                    if outcome.collision_count > 0 {
                        report.conflicts_resolved += 1;
                        record_conflict_log(
                            tx,
                            collection_id,
                            &local_ev.id,
                            &item.href,
                            &outcome,
                        )?;
                    }

                    if let Some(forked) = &outcome.forked_local_proposal {
                        let mut f_fields = forked.fields.clone();
                        f_fields.validate(default_tz)?;
                        let _ = Event::new(
                            tx,
                            NewEvent {
                                source_ref: Some(format!("caldav-conflict:{}", local_ev.id)),
                                external_id: None,
                                fields: f_fields,
                            },
                            "agent",
                            "tentative",
                            "sync:caldav",
                            None,
                        )?;
                        report.forked_proposals += 1;
                    }

                    match outcome.action {
                        MergeAction::NoOp => {
                            save_binding(
                                tx,
                                collection_id,
                                &item.href,
                                &local_ev,
                                remote_snap.etag.as_deref(),
                                &outcome.merged,
                            )?;
                        }
                        MergeAction::ApplyRemoteToLocal
                        | MergeAction::ApplyRemoteAndForkLocalProposal => {
                            let updated = apply_snapshot_to_local_event(
                                tx,
                                local_ev,
                                &outcome.merged,
                                default_tz,
                            )?;
                            save_binding(
                                tx,
                                collection_id,
                                &item.href,
                                &updated,
                                remote_snap.etag.as_deref(),
                                &outcome.merged,
                            )?;
                            report.updated_local += 1;
                        }
                        MergeAction::PushLocalToRemote => {
                            if !collection.read_only {
                                report.outbound_requests.push(build_conditional_put(
                                    item.href.clone(),
                                    serialize_snapshot_to_ics(&outcome.merged, default_tz)?,
                                    remote_snap.etag.clone(),
                                ));
                            }
                        }
                        MergeAction::ApplyMergedAndPushRemote => {
                            let updated = apply_snapshot_to_local_event(
                                tx,
                                local_ev,
                                &outcome.merged,
                                default_tz,
                            )?;
                            save_binding(
                                tx,
                                collection_id,
                                &item.href,
                                &updated,
                                remote_snap.etag.as_deref(),
                                &outcome.merged,
                            )?;
                            report.updated_local += 1;
                            if !collection.read_only {
                                report.outbound_requests.push(build_conditional_put(
                                    item.href.clone(),
                                    serialize_snapshot_to_ics(&outcome.merged, default_tz)?,
                                    remote_snap.etag.clone(),
                                ));
                            }
                        }
                    }
                } else {
                    // New remote resource not yet bound in this collection.
                    let existing_by_uid: Option<Event> = tx
                        .query_row(
                            "SELECT * FROM calendar_events WHERE ics_uid=?1",
                            [&remote_snap.uid],
                            Event::row,
                        )
                        .optional()?;
                    let stored = if let Some(local_ev) = existing_by_uid {
                        handled_local_ids.insert(local_ev.id.clone());
                        let local_snap = snapshot_from_event(&local_ev, None);
                        let outcome = resolve_three_way(None, &local_snap, &remote_snap, strategy);
                        let up = apply_snapshot_to_local_event(
                            tx,
                            local_ev,
                            &outcome.merged,
                            default_tz,
                        )?;
                        report.updated_local += 1;
                        up
                    } else {
                        let mut fields = remote_snap.fields.clone();
                        fields.validate(default_tz)?;
                        let created = Event::new(
                            tx,
                            NewEvent {
                                external_id: Some(format!("{collection_id}:{}", item.href)),
                                source_ref: None,
                                fields,
                            },
                            "caldav",
                            &remote_snap.status,
                            "sync:caldav",
                            Some(remote_snap.uid.clone()),
                        )?;
                        handled_local_ids.insert(created.id.clone());
                        report.created_local += 1;
                        created
                    };
                    let snap = snapshot_from_event(&stored, remote_snap.etag.clone());
                    save_binding(
                        tx,
                        collection_id,
                        &item.href,
                        &stored,
                        remote_snap.etag.as_deref(),
                        &snap,
                    )?;
                }
            }
        }

        // 3. Emit outbound PUT / DELETE for local dirty bindings untouched by remote delta.
        if !collection.read_only {
            for (href, bound) in &by_href {
                if handled_local_ids.contains(&bound.local_event_id) {
                    continue;
                }
                let Some(local_ev) = Event::load(tx, &bound.local_event_id)? else {
                    continue;
                };
                if local_ev.version <= bound.last_local_version {
                    continue;
                }
                if matches!(local_ev.status.as_str(), "cancelled" | "dismissed") {
                    report.outbound_requests.push(build_conditional_delete(
                        href.clone(),
                        bound.remote_etag.clone(),
                    ));
                } else {
                    let snap = snapshot_from_event(&local_ev, bound.remote_etag.clone());
                    report.outbound_requests.push(build_conditional_put(
                        href.clone(),
                        serialize_snapshot_to_ics(&snap, default_tz)?,
                        bound.remote_etag.clone(),
                    ));
                }
            }
        }

        let now = db::now_ms();
        tx.execute(
            "UPDATE caldav_collections SET sync_token=coalesce(?2, sync_token), ctag=coalesce(?3, ctag),
             last_sync_at_ms=?4, updated_at_ms=?4 WHERE id=?1",
            params![collection_id, next_sync_token, next_ctag, now],
        )?;
        Ok(report)
    })
}

fn snapshot_from_event(ev: &Event, etag: Option<String>) -> SyncEventSnapshot {
    SyncEventSnapshot {
        uid: ev.ics_uid.clone(),
        fields: ev.fields.clone(),
        status: ev.status.clone(),
        sequence: (ev.version - 1).max(0),
        updated_at_ms: ev.updated_at_ms,
        etag,
    }
}

fn parse_remote_ics_snapshot(
    ics_raw: &str,
    etag: Option<String>,
    default_tz: &str,
) -> Result<SyncEventSnapshot> {
    let (sched, _) = parse_schedule_from_ics(ics_raw, default_tz)?;
    let mut rrule_lines = Vec::new();
    for r in &sched.rrules {
        rrule_lines.push(format!(
            "RRULE:{}",
            crate::recurrence::parser::format_rrule_spec(r)
        ));
    }
    let end_date = if sched.all_day {
        if let Some(sd) = &sched.start_date {
            let d = time::date(sd)?;
            Some(
                d.checked_add(jiff::Span::new().days(sched.duration_days.max(1)))
                    .map_err(Error::invalid)?
                    .to_string(),
            )
        } else {
            None
        }
    } else {
        None
    };
    let event_kind = if !sched.all_day && sched.duration_ms == 0 {
        "reminder".to_owned()
    } else {
        "span".to_owned()
    };
    let mut fields = EventFields {
        title: if sched.summary.trim().is_empty() {
            "(untitled)".into()
        } else {
            sched.summary
        },
        description: sched.description,
        location: sched.location,
        category: "general".into(),
        event_kind,
        all_day: sched.all_day,
        start_at_ms: (!sched.all_day).then_some(sched.dtstart_ms),
        end_at_ms: (!sched.all_day).then_some(sched.dtstart_ms + sched.duration_ms),
        start_date: sched.start_date,
        end_date,
        timezone: Some(sched.tzid),
        rrule: (!rrule_lines.is_empty()).then(|| rrule_lines.join("\n")),
        priority: 2,
        confidence: None,
        reminders: Vec::new(),
    };
    fields.validate(default_tz)?;
    let status = if ics_raw.to_ascii_uppercase().contains("STATUS:CANCELLED") {
        "cancelled"
    } else if ics_raw.to_ascii_uppercase().contains("STATUS:TENTATIVE") {
        "tentative"
    } else {
        "confirmed"
    }
    .to_owned();

    Ok(SyncEventSnapshot {
        uid: sched.uid,
        fields,
        status,
        sequence: sched.sequence,
        updated_at_ms: db::now_ms(),
        etag,
    })
}

pub fn serialize_snapshot_to_ics(snap: &SyncEventSnapshot, default_tz: &str) -> Result<String> {
    let f = &snap.fields;
    let stamp = time::timestamp(snap.updated_at_ms.max(0))?
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string();
    let mut out = String::new();
    for h in [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//aumnertic//aumn-cal//EN",
        "CALSCALE:GREGORIAN",
        "BEGIN:VEVENT",
    ] {
        out.push_str(&fold_ics_line(h));
    }
    out.push_str(&fold_ics_line(&format!("UID:{}", escape_ics_text(&snap.uid))));
    out.push_str(&fold_ics_line(&format!("DTSTAMP:{stamp}")));
    out.push_str(&fold_ics_line(&format!("SEQUENCE:{}", snap.sequence.max(0))));
    out.push_str(&fold_ics_line(&format!("SUMMARY:{}", escape_ics_text(&f.title))));
    if !f.description.is_empty() {
        out.push_str(&fold_ics_line(&format!(
            "DESCRIPTION:{}",
            escape_ics_text(&f.description)
        )));
    }
    if let Some(loc) = &f.location {
        out.push_str(&fold_ics_line(&format!("LOCATION:{}", escape_ics_text(loc))));
    }
    if f.all_day {
        if let Some(sd) = &f.start_date {
            out.push_str(&fold_ics_line(&format!(
                "DTSTART;VALUE=DATE:{}",
                sd.replace('-', "")
            )));
        }
        if let Some(ed) = &f.end_date {
            out.push_str(&fold_ics_line(&format!(
                "DTEND;VALUE=DATE:{}",
                ed.replace('-', "")
            )));
        }
    } else {
        let tz_name = f.timezone.as_deref().unwrap_or(default_tz);
        let s = time::timestamp(f.start())?.strftime("%Y%m%dT%H%M%SZ").to_string();
        let e = time::timestamp(f.end())?.strftime("%Y%m%dT%H%M%SZ").to_string();
        let _ = tz_name;
        out.push_str(&fold_ics_line(&format!("DTSTART:{s}")));
        if f.end() > f.start() {
            out.push_str(&fold_ics_line(&format!("DTEND:{e}")));
        }
    }
    if let Some(rule) = &f.rrule {
        for line in crate::events::recurrence_lines(rule) {
            out.push_str(&fold_ics_line(&line));
        }
    }
    let ics_status = match snap.status.as_str() {
        "cancelled" => "CANCELLED",
        "tentative" => "TENTATIVE",
        _ => "CONFIRMED",
    };
    out.push_str(&fold_ics_line(&format!("STATUS:{ics_status}")));
    out.push_str(&fold_ics_line("END:VEVENT"));
    out.push_str(&fold_ics_line("END:VCALENDAR"));
    Ok(out)
}

fn apply_snapshot_to_local_event(
    tx: &Transaction<'_>,
    old: Event,
    merged: &SyncEventSnapshot,
    default_tz: &str,
) -> Result<Event> {
    let mut updated = old.clone();
    updated.fields = merged.fields.clone();
    updated.fields.validate(default_tz)?;
    updated.status = merged.status.clone();
    if updated.fields == old.fields && updated.status == old.status {
        return Ok(old);
    }
    updated.advance(tx)?;
    updated.save(tx, Some(&old), "sync:caldav", "edited", None)?;
    Ok(updated)
}

fn save_binding(
    tx: &Transaction<'_>,
    collection_id: &str,
    href: &str,
    ev: &Event,
    etag: Option<&str>,
    base_snap: &SyncEventSnapshot,
) -> Result<()> {
    let now = db::now_ms();
    tx.execute(
        "INSERT INTO caldav_item_bindings(collection_id,resource_href,ics_uid,local_event_id,remote_etag,last_local_version,base_snapshot_json,updated_at_ms)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(collection_id, resource_href) DO UPDATE SET
           ics_uid=excluded.ics_uid,
           local_event_id=excluded.local_event_id,
           remote_etag=excluded.remote_etag,
           last_local_version=excluded.last_local_version,
           base_snapshot_json=excluded.base_snapshot_json,
           updated_at_ms=excluded.updated_at_ms",
        params![
            collection_id,
            href,
            ev.ics_uid,
            ev.id,
            etag,
            ev.version,
            db::encode(base_snap)?,
            now
        ],
    )?;
    Ok(())
}

fn record_conflict_log(
    tx: &Transaction<'_>,
    collection_id: &str,
    local_event_id: &str,
    href: &str,
    outcome: &super::conflict::MergeOutcome,
) -> Result<()> {
    let action = serde_json::to_value(outcome.action)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "merged".into());
    tx.execute(
        "INSERT INTO caldav_conflict_log(id,collection_id,local_event_id,resource_href,action_taken,collision_count,details_json,created_at_ms)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            db::new_id(),
            collection_id,
            local_event_id,
            href,
            action,
            outcome.collision_count as i64,
            db::encode(&outcome.field_decisions)?,
            db::now_ms()
        ],
    )?;
    Ok(())
}
