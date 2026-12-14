use crate::{
    auth::Actor,
    db::{self, Db},
    error::{Error, Result},
    events::{self, Edit, Event, idempotency_id, patch, priority, version},
    goals::{Goal, clean_optional_id, validate_custom_id},
    time,
    todos::{self, Todo, TodoQuery},
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, named_params, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const SELECT_ITEM: &str = "
SELECT
  t.*,
  (SELECT count(*) FROM tracked_item_updates u WHERE u.item_id = t.id) AS update_count,
  (SELECT max(u.effective_at_ms) FROM tracked_item_updates u WHERE u.item_id = t.id) AS last_effective_at_ms
FROM tracked_items t
";

fn active_status() -> String {
    "active".into()
}

fn truncate_title(text: &str) -> String {
    let trimmed = text.trim();
    let end = trimmed.floor_char_boundary(36);
    trimmed[..end].to_owned()
}

pub(crate) fn touch_goal_if_some(tx: &Transaction<'_>, goal_id: Option<&str>, at_ms: i64) -> Result<()> {
    if let Some(gid) = goal_id {
        tx.execute("UPDATE goals SET updated_at_ms=?2 WHERE id=?1", params![gid, at_ms])?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackedItemFields {
    pub title: String,
    #[serde(default)]
    pub background: String,
    #[serde(default)]
    pub goal_id: Option<String>,
    #[serde(default, alias = "cal_event_id")]
    pub event_id: Option<String>,
    #[serde(default, alias = "cal_todo_id")]
    pub todo_id: Option<String>,
    #[serde(default)]
    pub refs: Vec<String>,
    #[serde(default = "priority")]
    pub priority: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedItem {
    pub id: String,
    pub source: String,
    pub source_ref: Option<String>,
    pub external_id: Option<String>,
    #[serde(flatten)]
    pub fields: TrackedItemFields,
    pub current_state: String,
    pub status: String,
    pub status_reason: Option<String>,
    pub completed_at_ms: Option<i64>,
    pub update_count: i64,
    pub last_effective_at_ms: Option<i64>,
    #[serde(skip_serializing)]
    pub(crate) external_updated_at_ms: Option<i64>,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedUpdate {
    pub id: String,
    pub item_id: String,
    pub seq: i64,
    pub title: String,
    pub current_state: String,
    pub description: String,
    pub effective_at_ms: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub source_kind: Option<String>,
    pub source_event_id: Option<String>,
    pub source_ref: Option<String>,
    pub notified: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrackedItemDetail {
    #[serde(flatten)]
    pub item: TrackedItem,
    pub updates: Vec<TrackedUpdate>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    pub todos: Vec<Todo>,
}

#[derive(Debug, Deserialize)]
pub struct NewTrackedItem {
    #[serde(default, alias = "item_id")]
    pub id: Option<String>,
    pub source_ref: Option<String>,
    pub external_id: Option<String>,
    #[serde(default)]
    pub current_state: Option<String>,
    #[serde(default)]
    pub initial_update_title: Option<String>,
    #[serde(default, alias = "description")]
    pub initial_description: Option<String>,
    #[serde(default)]
    pub effective_at_ms: Option<i64>,
    #[serde(default)]
    pub source_kind: Option<String>,
    #[serde(default)]
    pub source_event_id: Option<String>,
    #[serde(flatten)]
    pub fields: TrackedItemFields,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTrackedUpdate {
    #[serde(default, alias = "update_id")]
    pub id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    pub current_state: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub effective_at_ms: Option<i64>,
    #[serde(default)]
    pub source_kind: Option<String>,
    #[serde(default)]
    pub source_event_id: Option<String>,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub notified: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackingQuery {
    pub status: Option<String>,
    pub goal_id: Option<String>,
    pub q: Option<String>,
    pub source: Option<String>,
    pub external_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetailQuery {
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TrackingAction {
    pub version: i64,
    pub note: Option<String>,
    pub reason: Option<String>,
    #[serde(default)]
    pub patch: Map<String, Value>,
}

fn deserialize_optional_nullable<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(de).map(Some)
}

#[derive(Debug, Deserialize)]
pub struct SyncTrackedItem {
    #[serde(alias = "item_id")]
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub background: String,
    #[serde(default)]
    pub current_state: String,
    #[serde(default = "active_status")]
    pub status: String,
    #[serde(default)]
    pub status_reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable")]
    pub goal_id: Option<Option<String>>,
    #[serde(
        default,
        alias = "cal_event_id",
        deserialize_with = "deserialize_optional_nullable"
    )]
    pub event_id: Option<Option<String>>,
    #[serde(
        default,
        alias = "cal_todo_id",
        deserialize_with = "deserialize_optional_nullable"
    )]
    pub todo_id: Option<Option<String>>,
    #[serde(default)]
    pub refs: Option<Vec<String>>,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub created_at_ms: Option<i64>,
    #[serde(default)]
    pub updated_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SyncTrackedUpdate {
    #[serde(alias = "update_id")]
    pub id: String,
    #[serde(default)]
    pub seq: Option<i64>,
    pub title: String,
    pub current_state: String,
    #[serde(default)]
    pub description: String,
    pub effective_at_ms: i64,
    #[serde(default)]
    pub created_at_ms: Option<i64>,
    #[serde(default)]
    pub source_kind: Option<String>,
    #[serde(default)]
    pub source_event_id: Option<String>,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub notified: bool,
}

#[derive(Debug, Deserialize)]
pub struct SyncTrackedRequest {
    pub item: SyncTrackedItem,
    #[serde(default)]
    pub updates: Vec<SyncTrackedUpdate>,
}

#[derive(Debug, Serialize)]
pub struct SyncTrackedResponse {
    pub item: TrackedItem,
    pub updates: Vec<TrackedUpdate>,
    pub changed: bool,
}

impl TrackedItemFields {
    pub fn validate(&mut self, conn: &Connection) -> Result<()> {
        events::title(&self.title)?;
        self.title = self.title.trim().to_owned();
        if self.priority > 3 {
            return Err(Error::invalid("priority must be 0..3"));
        }
        if self.refs.len() > 64 {
            return Err(Error::invalid("expected at most 64 refs"));
        }
        self.refs = self
            .refs
            .drain(..)
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty())
            .collect();
        self.goal_id = clean_optional_id(self.goal_id.take());
        self.event_id = clean_optional_id(self.event_id.take());
        self.todo_id = clean_optional_id(self.todo_id.take());
        if let Some(gid) = &self.goal_id
            && !Goal::exists(conn, gid)?
        {
            return Err(Error::NotFound("goal"));
        }
        if let Some(eid) = &self.event_id {
            Event::get(conn, eid)?;
        }
        if let Some(tid) = &self.todo_id {
            Todo::get(conn, tid)?;
        }
        Ok(())
    }
}

impl TrackedItem {
    pub fn row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let refs: Vec<String> = db::decode(
            row.get("refs_json")?,
            row.as_ref().column_index("refs_json")?,
        )?;
        Ok(Self {
            id: row.get("id")?,
            source: row.get("source")?,
            source_ref: row.get("source_ref")?,
            external_id: row.get("external_id")?,
            fields: TrackedItemFields {
                title: row.get("title")?,
                background: row.get("background")?,
                goal_id: row.get("goal_id")?,
                event_id: row.get("event_id")?,
                todo_id: row.get("todo_id")?,
                refs,
                priority: row.get("priority")?,
            },
            current_state: row.get("current_state")?,
            status: row.get("status")?,
            status_reason: row.get("status_reason")?,
            completed_at_ms: row.get("completed_at_ms")?,
            update_count: row.get("update_count").unwrap_or(0),
            last_effective_at_ms: row.get("last_effective_at_ms").unwrap_or(None),
            external_updated_at_ms: row.get("external_updated_at_ms")?,
            version: row.get("version")?,
            created_at_ms: row.get("created_at_ms")?,
            updated_at_ms: row.get("updated_at_ms")?,
        })
    }

    pub fn exists(conn: &Connection, id: &str) -> Result<bool> {
        Ok(conn
            .prepare_cached("SELECT 1 FROM tracked_items WHERE id=?1")?
            .query_row([id], |_| Ok(true))
            .optional()?
            .unwrap_or(false))
    }

    pub fn load(conn: &Connection, id: &str) -> Result<Option<Self>> {
        Ok(conn
            .prepare_cached(&format!("{SELECT_ITEM} WHERE t.id=?1"))?
            .query_row([id], Self::row)
            .optional()?)
    }

    pub fn get(conn: &Connection, id: &str) -> Result<Self> {
        Self::load(conn, id)?.ok_or(Error::NotFound("tracked item"))
    }

    pub fn by_external(conn: &Connection, source: &str, external_id: &str) -> Result<Option<Self>> {
        Ok(conn
            .prepare_cached(&format!("{SELECT_ITEM} WHERE t.source=?1 AND t.external_id=?2"))?
            .query_row([source, external_id], Self::row)
            .optional()?)
    }

    pub fn save(&self, tx: &Transaction<'_>) -> Result<()> {
        let f = &self.fields;
        let refs_json = db::encode(&f.refs)?;
        tx.prepare_cached(
            "INSERT INTO tracked_items(
                id, source, external_id, source_ref, title, background, current_state,
                status, status_reason, goal_id, event_id, todo_id, refs_json, priority,
                completed_at_ms, external_updated_at_ms, version, created_at_ms, updated_at_ms
             )
             VALUES (
                :id, :source, :external, :ref, :title, :background, :current_state,
                :status, :status_reason, :goal_id, :event_id, :todo_id, :refs, :priority,
                :completed, :ext_updated, :version, :created, :updated
             )
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                background = excluded.background,
                current_state = excluded.current_state,
                status = excluded.status,
                status_reason = excluded.status_reason,
                goal_id = excluded.goal_id,
                event_id = excluded.event_id,
                todo_id = excluded.todo_id,
                refs_json = excluded.refs_json,
                priority = excluded.priority,
                completed_at_ms = excluded.completed_at_ms,
                external_updated_at_ms = excluded.external_updated_at_ms,
                version = excluded.version,
                updated_at_ms = excluded.updated_at_ms",
        )?
        .execute(named_params! {
            ":id": self.id,
            ":source": self.source,
            ":external": self.external_id,
            ":ref": self.source_ref,
            ":title": f.title,
            ":background": f.background,
            ":current_state": self.current_state,
            ":status": self.status,
            ":status_reason": self.status_reason,
            ":goal_id": f.goal_id,
            ":event_id": f.event_id,
            ":todo_id": f.todo_id,
            ":refs": refs_json,
            ":priority": f.priority,
            ":completed": self.completed_at_ms,
            ":ext_updated": self.external_updated_at_ms,
            ":version": self.version,
            ":created": self.created_at_ms,
            ":updated": self.updated_at_ms,
        })?;
        Ok(())
    }
}

impl TrackedUpdate {
    pub fn row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            item_id: row.get("item_id")?,
            seq: row.get("seq")?,
            title: row.get("title")?,
            current_state: row.get("current_state")?,
            description: row.get("description")?,
            effective_at_ms: row.get("effective_at_ms")?,
            created_at_ms: row.get("created_at_ms")?,
            updated_at_ms: row.get("updated_at_ms")?,
            source_kind: row.get("source_kind")?,
            source_event_id: row.get("source_event_id")?,
            source_ref: row.get("source_ref")?,
            notified: row.get::<_, i64>("notified")? != 0,
        })
    }
}

fn parse_cursor(raw: &str) -> Result<(i64, i64)> {
    let (eff, seq) = raw
        .trim()
        .split_once(':')
        .ok_or_else(|| Error::invalid("cursor must be `<effective_at_ms>:<seq>`"))?;
    let eff = eff
        .parse::<i64>()
        .map_err(|_| Error::invalid("invalid cursor effective_at_ms"))?;
    let seq = seq
        .parse::<i64>()
        .map_err(|_| Error::invalid("invalid cursor seq"))?;
    Ok((eff, seq))
}

fn recompute_top_state(tx: &Transaction<'_>, item_id: &str) -> Result<Option<String>> {
    Ok(tx
        .prepare_cached(
            "SELECT current_state FROM tracked_item_updates
             WHERE item_id=?1
             ORDER BY effective_at_ms DESC, seq DESC
             LIMIT 1",
        )?
        .query_row([item_id], |r| r.get(0))
        .optional()?)
}

pub fn create(db: &Db, mut request: NewTrackedItem, actor: Actor) -> Result<TrackedItemDetail> {
    request.external_id = idempotency_id(request.external_id)?;
    let custom_id = clean_optional_id(request.id);
    if let Some(id) = &custom_id {
        validate_custom_id(id)?;
    }
    if let Some(eff) = request.effective_at_ms {
        time::timestamp(eff)?;
    }
    db.write(|tx| {
        if let Some(key) = &request.external_id
            && let Some(previous) = TrackedItem::by_external(tx, actor.source(), key)?
        {
            return detail(tx, &previous.id, DetailQuery::default());
        }
        if let Some(id) = &custom_id
            && TrackedItem::exists(tx, id)?
        {
            return Err(Error::conflict(format!(
                "tracked item `{id}` already exists"
            )));
        }
        request.fields.validate(tx)?;
        let now = db::change_time(tx)?;
        let wall_now = db::now_ms();
        let initial_state = request
            .current_state
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("已建项，等待后续进展")
            .to_owned();
        let item_id = custom_id.unwrap_or_else(db::new_id);
        let source_ref = clean_optional_id(request.source_ref);
        let item = TrackedItem {
            id: item_id.clone(),
            source: actor.source().into(),
            source_ref: source_ref.clone(),
            external_id: request.external_id,
            fields: request.fields,
            current_state: initial_state.clone(),
            status: "active".into(),
            status_reason: None,
            completed_at_ms: None,
            update_count: 1,
            last_effective_at_ms: Some(request.effective_at_ms.unwrap_or(wall_now)),
            external_updated_at_ms: Some(wall_now),
            version: 1,
            created_at_ms: now,
            updated_at_ms: now,
        };
        item.save(tx)?;

        let upd_title = request
            .initial_update_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("初始状态");
        let eff_ms = request.effective_at_ms.unwrap_or(wall_now);
        tx.prepare_cached(
            "INSERT INTO tracked_item_updates(
                id, item_id, seq, title, current_state, description,
                effective_at_ms, created_at_ms, updated_at_ms,
                source_kind, source_event_id, source_ref, notified
             )
             VALUES (?1, ?2, 1, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)",
        )?
        .execute(params![
            db::new_id(),
            item_id,
            upd_title,
            initial_state,
            request
                .initial_description
                .as_deref()
                .map(str::trim)
                .unwrap_or(""),
            eff_ms,
            wall_now,
            now,
            clean_optional_id(request.source_kind).or_else(|| Some(actor.source().into())),
            clean_optional_id(request.source_event_id),
            source_ref,
        ])?;
        touch_goal_if_some(tx, item.fields.goal_id.as_deref(), now)?;
        detail(tx, &item.id, DetailQuery::default())
    })
}

pub fn detail(conn: &Connection, id: &str, query: DetailQuery) -> Result<TrackedItemDetail> {
    let item = TrackedItem::get(conn, id)?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let fetch = (limit + 1) as i64;
    let cursor = query
        .cursor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_cursor)
        .transpose()?;
    let mut updates: Vec<TrackedUpdate> = match cursor {
        None => conn
            .prepare_cached(
                "SELECT * FROM tracked_item_updates
                 WHERE item_id=?1
                 ORDER BY effective_at_ms DESC, seq DESC
                 LIMIT ?2",
            )?
            .query_map(params![id, fetch], TrackedUpdate::row)?
            .collect::<rusqlite::Result<_>>()?,
        Some((eff_ms, seq)) => conn
            .prepare_cached(
                "SELECT * FROM tracked_item_updates
                 WHERE item_id=?1
                   AND (effective_at_ms < ?2 OR (effective_at_ms = ?2 AND seq < ?3))
                 ORDER BY effective_at_ms DESC, seq DESC
                 LIMIT ?4",
            )?
            .query_map(params![id, eff_ms, seq, fetch], TrackedUpdate::row)?
            .collect::<rusqlite::Result<_>>()?,
    };
    let has_more = updates.len() > limit;
    if has_more {
        updates.truncate(limit);
    }
    let next_cursor = if has_more {
        updates
            .last()
            .map(|u| format!("{}:{}", u.effective_at_ms, u.seq))
    } else {
        None
    };
    let todos = todos::list(
        conn,
        &TodoQuery {
            status: Some("active".into()),
            tracked_item_id: Some(id.to_owned()),
            ..Default::default()
        },
    )?;
    Ok(TrackedItemDetail {
        item,
        updates,
        has_more,
        next_cursor,
        todos,
    })
}

pub fn edit(db: &Db, id: &str, edit: Edit) -> Result<TrackedItem> {
    db.write(|tx| {
        let old = TrackedItem::get(tx, id)?;
        version(edit.version, old.version)?;
        let mut new = old.clone();
        new.fields = patch(&old.fields, edit.fields)?;
        new.fields.validate(tx)?;
        if new.fields == old.fields {
            return Ok(old);
        }
        let now = db::change_time(tx)?;
        let lww_now = db::now_ms().max(old.external_updated_at_ms.unwrap_or(0) + 1);
        new.version += 1;
        new.updated_at_ms = now;
        new.external_updated_at_ms = Some(lww_now);
        new.save(tx)?;
        if old.fields.goal_id != new.fields.goal_id {
            touch_goal_if_some(tx, old.fields.goal_id.as_deref(), now)?;
            touch_goal_if_some(tx, new.fields.goal_id.as_deref(), now)?;
        }
        TrackedItem::get(tx, id)
    })
}

pub fn append_update(
    db: &Db,
    item_id: &str,
    input: NewTrackedUpdate,
) -> Result<(TrackedItem, TrackedUpdate, bool)> {
    let state = input.current_state.trim();
    if state.is_empty() {
        return Err(Error::invalid("current_state is required"));
    }
    let custom_uid = clean_optional_id(input.id);
    if let Some(uid) = &custom_uid {
        validate_custom_id(uid)?;
    }
    if let Some(eff) = input.effective_at_ms {
        time::timestamp(eff)?;
    }
    db.write(|tx| {
        let mut item = TrackedItem::get(tx, item_id)?;
        if matches!(item.status.as_str(), "completed" | "cancelled") {
            return Err(Error::conflict(format!(
                "cannot append update to a {} tracked item",
                item.status
            )));
        }
        if let Some(uid) = &custom_uid
            && let Some(existing) = tx
                .prepare_cached("SELECT * FROM tracked_item_updates WHERE id=?1")?
                .query_row([uid], TrackedUpdate::row)
                .optional()?
        {
            if existing.item_id != item_id {
                return Err(Error::conflict("update id belongs to another tracked item"));
            }
            return Ok((item, existing, false));
        }
        let source_kind = clean_optional_id(input.source_kind);
        let source_event_id = clean_optional_id(input.source_event_id);
        if let (Some(sk), Some(seid)) = (&source_kind, &source_event_id)
            && let Some(existing) = tx
                .prepare_cached(
                    "SELECT * FROM tracked_item_updates
                     WHERE item_id=?1 AND source_kind=?2 AND source_event_id=?3",
                )?
                .query_row(params![item_id, sk, seid], TrackedUpdate::row)
                .optional()?
        {
            return Ok((item, existing, false));
        }

        let next_seq: i64 = tx.query_row(
            "SELECT coalesce(max(seq), 0) + 1 FROM tracked_item_updates WHERE item_id=?1",
            [item_id],
            |r| r.get(0),
        )?;
        let now = db::change_time(tx)?;
        let wall_now = db::now_ms();
        let eff_ms = input.effective_at_ms.unwrap_or(wall_now);
        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| truncate_title(state));
        let uid = custom_uid.unwrap_or_else(db::new_id);
        tx.prepare_cached(
            "INSERT INTO tracked_item_updates(
                id, item_id, seq, title, current_state, description,
                effective_at_ms, created_at_ms, updated_at_ms,
                source_kind, source_event_id, source_ref, notified
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        )?
        .execute(params![
            uid,
            item_id,
            next_seq,
            title,
            state,
            input.description.trim(),
            eff_ms,
            wall_now,
            now,
            source_kind,
            source_event_id,
            clean_optional_id(input.source_ref),
            i64::from(input.notified),
        ])?;

        if let Some(top) = recompute_top_state(tx, item_id)? {
            item.current_state = top;
        }
        let lww_now = wall_now.max(item.external_updated_at_ms.unwrap_or(0) + 1);
        item.external_updated_at_ms = Some(lww_now);
        item.version += 1;
        item.updated_at_ms = now;
        item.save(tx)?;
        touch_goal_if_some(tx, item.fields.goal_id.as_deref(), now)?;

        let saved_item = TrackedItem::get(tx, item_id)?;
        let saved_upd = tx
            .prepare_cached("SELECT * FROM tracked_item_updates WHERE id=?1")?
            .query_row([&uid], TrackedUpdate::row)?;
        Ok((saved_item, saved_upd, true))
    })
}

pub fn action(db: &Db, id: &str, action: &str, request: TrackingAction) -> Result<TrackedItem> {
    db.write(|tx| {
        let old = TrackedItem::get(tx, id)?;
        version(request.version, old.version)?;
        let mut new = old.clone();
        let reason = clean_optional_id(request.reason.or(request.note));
        if !request.patch.is_empty() {
            new.fields = patch(&old.fields, request.patch)?;
            new.fields.validate(tx)?;
        }
        match action {
            "complete" | "close" => match old.status.as_str() {
                "active" | "paused" => {
                    new.status = "completed".into();
                    new.completed_at_ms = Some(db::now_ms());
                    new.status_reason = reason;
                }
                _ => {
                    return Err(Error::conflict(format!(
                        "cannot complete a {} tracked item",
                        old.status
                    )));
                }
            },
            "pause" => match old.status.as_str() {
                "active" => {
                    new.status = "paused".into();
                    new.status_reason = reason;
                }
                _ => {
                    return Err(Error::conflict(format!(
                        "cannot pause a {} tracked item",
                        old.status
                    )));
                }
            },
            "reopen" | "resume" => match old.status.as_str() {
                "paused" | "completed" | "cancelled" => {
                    new.status = "active".into();
                    new.completed_at_ms = None;
                    new.status_reason = reason;
                }
                _ => {
                    return Err(Error::conflict(format!(
                        "cannot {action} a {} tracked item",
                        old.status
                    )));
                }
            },
            "cancel" => match old.status.as_str() {
                "active" | "paused" | "completed" => {
                    new.status = "cancelled".into();
                    if reason.is_some() {
                        new.status_reason = reason;
                    }
                }
                _ => {
                    return Err(Error::conflict(format!(
                        "cannot cancel a {} tracked item",
                        old.status
                    )));
                }
            },
            _ => return Err(Error::NotFound("tracking action")),
        }
        if new.fields == old.fields
            && new.status == old.status
            && new.status_reason == old.status_reason
            && new.completed_at_ms == old.completed_at_ms
        {
            return Ok(old);
        }
        let now = db::change_time(tx)?;
        let lww_now = db::now_ms().max(old.external_updated_at_ms.unwrap_or(0) + 1);
        new.version += 1;
        new.updated_at_ms = now;
        new.external_updated_at_ms = Some(lww_now);
        new.save(tx)?;
        touch_goal_if_some(tx, old.fields.goal_id.as_deref(), now)?;
        if new.fields.goal_id != old.fields.goal_id {
            touch_goal_if_some(tx, new.fields.goal_id.as_deref(), now)?;
        }
        TrackedItem::get(tx, id)
    })
}

/// Idempotent mirror endpoint used by `aumn-agent` to synchronize `tracked_items` and
/// `tracked_item_updates` into `cal.db` without failing on missing cross-DB references
/// or clobbering newer edits made directly in the `aumn-cal` Web UI.
pub fn sync_from_agent(
    db: &Db,
    mut payload: SyncTrackedRequest,
    actor: Actor,
) -> Result<SyncTrackedResponse> {
    let item_id = payload.item.id.trim().to_owned();
    validate_custom_id(&item_id)?;
    events::title(&payload.item.title)?;
    if !matches!(
        payload.item.status.as_str(),
        "active" | "paused" | "completed" | "cancelled"
    ) {
        return Err(Error::invalid("invalid tracked item status"));
    }
    if payload.item.priority.is_some_and(|p| p > 3) {
        return Err(Error::invalid("priority must be 0..3"));
    }
    if let Some(ts) = payload.item.updated_at_ms {
        time::timestamp(ts)?;
    }
    for upd in &payload.updates {
        validate_custom_id(upd.id.trim())?;
        if upd.current_state.trim().is_empty() {
            return Err(Error::invalid("update current_state is required"));
        }
        time::timestamp(upd.effective_at_ms)?;
    }
    payload.updates.sort_by(|a, b| {
        a.effective_at_ms
            .cmp(&b.effective_at_ms)
            .then_with(|| a.seq.unwrap_or(0).cmp(&b.seq.unwrap_or(0)))
    });

    db.write(|tx| {
        let existing = TrackedItem::load(tx, &item_id)?;
        let valid_goal = match payload.item.goal_id {
            Some(raw) => clean_optional_id(raw).filter(|gid| Goal::exists(tx, gid).unwrap_or(false)),
            None => existing.as_ref().and_then(|e| e.fields.goal_id.clone()),
        };
        let valid_event = match payload.item.event_id {
            Some(raw) => clean_optional_id(raw)
                .filter(|eid| Event::load(tx, eid).ok().flatten().is_some()),
            None => existing.as_ref().and_then(|e| e.fields.event_id.clone()),
        };
        let valid_todo = match payload.item.todo_id {
            Some(raw) => {
                clean_optional_id(raw).filter(|tid| Todo::load(tx, tid).ok().flatten().is_some())
            }
            None => existing.as_ref().and_then(|e| e.fields.todo_id.clone()),
        };
        let cleaned_refs: Option<Vec<String>> = payload.item.refs.map(|list| {
            list.into_iter()
                .map(|r| r.trim().to_owned())
                .filter(|r| !r.is_empty())
                .take(64)
                .collect()
        });

        let incoming_ts = payload.item.updated_at_ms;
        let mut changed = false;
        let mut change_cursor: Option<i64> = None;
        let mut next_cursor = |tx: &Transaction<'_>| -> Result<i64> {
            match change_cursor {
                Some(c) => Ok(c),
                None => {
                    let c = db::change_time(tx)?;
                    change_cursor = Some(c);
                    Ok(c)
                }
            }
        };

        let mut item = match &existing {
            None => {
                let now = next_cursor(tx)?;
                changed = true;
                let completed_at_ms = (payload.item.status == "completed")
                    .then(|| incoming_ts.unwrap_or_else(db::now_ms));
                let created = TrackedItem {
                    id: item_id.clone(),
                    source: actor.source().into(),
                    source_ref: clean_optional_id(payload.item.source_ref),
                    external_id: None,
                    fields: TrackedItemFields {
                        title: payload.item.title.trim().to_owned(),
                        background: payload.item.background,
                        goal_id: valid_goal,
                        event_id: valid_event,
                        todo_id: valid_todo,
                        refs: cleaned_refs.unwrap_or_default(),
                        priority: payload.item.priority.unwrap_or(2),
                    },
                    current_state: payload.item.current_state.trim().to_owned(),
                    status: payload.item.status,
                    status_reason: clean_optional_id(payload.item.status_reason),
                    completed_at_ms,
                    update_count: 0,
                    last_effective_at_ms: None,
                    external_updated_at_ms: Some(incoming_ts.unwrap_or_else(db::now_ms)),
                    version: 1,
                    created_at_ms: payload.item.created_at_ms.unwrap_or(now),
                    updated_at_ms: now,
                };
                created.save(tx)?;
                created
            }
            Some(cur) => {
                let baseline = cur.external_updated_at_ms.unwrap_or(0);
                let mut next = cur.clone();
                if incoming_ts.is_none_or(|ts| ts > baseline) {
                    let desired_fields = TrackedItemFields {
                        title: payload.item.title.trim().to_owned(),
                        background: payload.item.background,
                        goal_id: valid_goal,
                        event_id: valid_event,
                        todo_id: valid_todo,
                        refs: cleaned_refs.unwrap_or_else(|| cur.fields.refs.clone()),
                        priority: payload.item.priority.unwrap_or(cur.fields.priority),
                    };
                    let incoming_reason = clean_optional_id(payload.item.status_reason);
                    let desired_reason = if payload.item.status == "active" {
                        incoming_reason
                    } else {
                        incoming_reason.or_else(|| cur.status_reason.clone())
                    };
                    let can_override_top_state = cur.update_count == 0
                        && payload.updates.is_empty()
                        && !payload.item.current_state.trim().is_empty();
                    let meta_differs = desired_fields != cur.fields
                        || payload.item.status != cur.status
                        || desired_reason != cur.status_reason
                        || (can_override_top_state
                            && payload.item.current_state.trim() != cur.current_state);
                    next.external_updated_at_ms = incoming_ts.or(cur.external_updated_at_ms);
                    if meta_differs {
                        let now = next_cursor(tx)?;
                        next.fields = desired_fields;
                        if next.status != payload.item.status {
                            next.completed_at_ms = (payload.item.status == "completed")
                                .then(|| incoming_ts.unwrap_or_else(db::now_ms));
                        }
                        next.status = payload.item.status;
                        next.status_reason = desired_reason;
                        if can_override_top_state {
                            next.current_state = payload.item.current_state.trim().to_owned();
                        }
                        next.version += 1;
                        next.updated_at_ms = now;
                        next.save(tx)?;
                        changed = true;
                    }
                }
                next
            }
        };

        let mut appended_any = false;
        for upd in payload.updates {
            let uid = upd.id.trim();
            if let Some(existing_item_id) = tx
                .prepare_cached("SELECT item_id FROM tracked_item_updates WHERE id=?1")?
                .query_row([uid], |r| r.get::<_, String>(0))
                .optional()?
            {
                if existing_item_id != item_id {
                    return Err(Error::conflict("update id belongs to another tracked item"));
                }
                continue;
            }
            let sk = clean_optional_id(upd.source_kind);
            let seid = clean_optional_id(upd.source_event_id);
            if let (Some(sk_ref), Some(seid_ref)) = (&sk, &seid) {
                let exists_by_dedup: bool = tx
                    .prepare_cached(
                        "SELECT 1 FROM tracked_item_updates
                         WHERE item_id=?1 AND source_kind=?2 AND source_event_id=?3",
                    )?
                    .query_row(params![item_id, sk_ref, seid_ref], |_| Ok(true))
                    .optional()?
                    .unwrap_or(false);
                if exists_by_dedup {
                    continue;
                }
            }
            let next_seq: i64 = tx.query_row(
                "SELECT coalesce(max(seq), 0) + 1 FROM tracked_item_updates WHERE item_id=?1",
                [&item_id],
                |r| r.get(0),
            )?;
            let now = next_cursor(tx)?;
            let state = upd.current_state.trim();
            let title = if upd.title.trim().is_empty() {
                truncate_title(state)
            } else {
                upd.title.trim().to_owned()
            };
            tx.prepare_cached(
                "INSERT INTO tracked_item_updates(
                    id, item_id, seq, title, current_state, description,
                    effective_at_ms, created_at_ms, updated_at_ms,
                    source_kind, source_event_id, source_ref, notified
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?
            .execute(params![
                uid,
                item_id,
                next_seq,
                title,
                state,
                upd.description.trim(),
                upd.effective_at_ms,
                upd.created_at_ms.unwrap_or_else(db::now_ms),
                now,
                sk,
                seid,
                clean_optional_id(upd.source_ref),
                i64::from(upd.notified),
            ])?;
            appended_any = true;
        }

        if appended_any {
            let now = next_cursor(tx)?;
            if let Some(top) = recompute_top_state(tx, &item_id)? {
                item.current_state = top;
            }
            if existing.is_some() && !changed {
                item.version += 1;
            }
            item.updated_at_ms = now;
            item.save(tx)?;
            changed = true;
        } else if !changed
            && let Some(previous) = &existing
            && previous.external_updated_at_ms != item.external_updated_at_ms
        {
            // An identical but newer snapshot still supersedes older in-flight
            // edits. Persist only the private watermark: no public version or SSE.
            tx.execute(
                "UPDATE tracked_items SET external_updated_at_ms=?1 WHERE id=?2",
                params![item.external_updated_at_ms, item_id],
            )?;
        }

        if let Some(now) = change_cursor {
            touch_goal_if_some(tx, item.fields.goal_id.as_deref(), now)?;
            if let Some(old) = &existing
                && old.fields.goal_id != item.fields.goal_id
            {
                touch_goal_if_some(tx, old.fields.goal_id.as_deref(), now)?;
            }
        }

        let saved_item = TrackedItem::get(tx, &item_id)?;
        let updates = tx
            .prepare_cached(
                "SELECT * FROM tracked_item_updates
                 WHERE item_id=?1
                 ORDER BY effective_at_ms DESC, seq DESC
                 LIMIT 50",
            )?
            .query_map([&item_id], TrackedUpdate::row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(SyncTrackedResponse {
            item: saved_item,
            updates,
            changed,
        })
    })
}

pub fn list(conn: &Connection, query: &TrackingQuery) -> Result<Vec<TrackedItem>> {
    let status = query
        .status
        .as_deref()
        .unwrap_or(if query.external_id.is_some() {
            "all"
        } else {
            "open"
        });
    if !matches!(
        status,
        "open" | "all" | "active" | "paused" | "completed" | "cancelled"
    ) {
        return Err(Error::invalid("invalid tracking status"));
    }
    let pattern = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut escaped = String::with_capacity(s.len() + 4);
            escaped.push('%');
            for ch in s.to_lowercase().chars() {
                if matches!(ch, '\\' | '%' | '_') {
                    escaped.push('\\');
                }
                escaped.push(ch);
            }
            escaped.push('%');
            escaped
        });
    Ok(conn
        .prepare_cached(&format!(
            "{SELECT_ITEM}
             WHERE (?1='all' OR t.status=?1 OR (?1='open' AND t.status IN ('active', 'paused', 'completed')))
               AND (?2 IS NULL OR t.goal_id=?2)
               AND (?3 IS NULL
                    OR lower(t.title) LIKE ?3 ESCAPE '\\'
                    OR lower(t.background) LIKE ?3 ESCAPE '\\'
                    OR lower(t.current_state) LIKE ?3 ESCAPE '\\'
                    OR lower(t.id) LIKE ?3 ESCAPE '\\')
               AND (?4 IS NULL OR t.source=?4)
               AND (?5 IS NULL OR t.external_id=?5)
             ORDER BY
               CASE t.status
                 WHEN 'active' THEN 0
                 WHEN 'paused' THEN 1
                 WHEN 'completed' THEN 2
                 ELSE 3
               END,
               t.priority DESC,
               t.updated_at_ms DESC,
               t.id ASC"
        ))?
        .query_map(
            params![
                status,
                query.goal_id,
                pattern,
                query.source,
                query.external_id
            ],
            TrackedItem::row,
        )?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn changed_items_since(conn: &Connection, since: i64) -> Result<Vec<TrackedItem>> {
    Ok(conn
        .prepare_cached(&format!(
            "{SELECT_ITEM} WHERE t.updated_at_ms>?1 ORDER BY t.updated_at_ms, t.id"
        ))?
        .query_map([since], TrackedItem::row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn changed_updates_since(conn: &Connection, since: i64) -> Result<Vec<TrackedUpdate>> {
    Ok(conn
        .prepare_cached(
            "SELECT * FROM tracked_item_updates
             WHERE updated_at_ms>?1
             ORDER BY updated_at_ms, item_id, seq",
        )?
        .query_map([since], TrackedUpdate::row)?
        .collect::<rusqlite::Result<_>>()?)
}
