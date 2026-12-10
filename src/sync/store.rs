use crate::{
    auth,
    db::{self, Db},
    error::{Error, Result},
    events::Event,
    todos::Todo,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::Serialize;
use std::collections::HashSet;

#[derive(Clone)]
pub enum Item {
    Event(Box<Event>),
    Todo(Box<Todo>),
}

impl Item {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Event(_) => "event",
            Self::Todo(_) => "todo",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Event(event) => &event.id,
            Self::Todo(todo) => &todo.id,
        }
    }

    pub fn version(&self) -> i64 {
        match self {
            Self::Event(event) => event.version,
            Self::Todo(todo) => todo.version,
        }
    }

    pub fn load(db: &Connection, kind: &str, id: &str) -> Result<Self> {
        match kind {
            "event" => Ok(Self::Event(Box::new(Event::get(db, id)?))),
            "todo" => Ok(Self::Todo(Box::new(Todo::get(db, id)?))),
            _ => Err(Error::Internal(anyhow::anyhow!("invalid sync item kind"))),
        }
    }
}

pub struct Work {
    pub id: i64,
    pub attempts: u32,
    pub item: Item,
}

#[derive(Clone, Copy)]
pub enum Lane {
    Calendar = 0,
    Tasks = 1,
    Transfer = 2,
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub kind: String,
    pub id: String,
    pub provider: String,
    pub container: String,
    pub remote: String,
    pub parent: Option<String>,
    pub etag: Option<String>,
    pub version: i64,
    pub last_push_id: Option<i64>,
    pub task_marker: Option<String>,
}

impl Binding {
    fn row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            kind: row.get("local_kind")?,
            id: row.get("local_id")?,
            provider: row.get("provider")?,
            container: row.get("remote_container")?,
            remote: row.get("remote_id")?,
            parent: row.get("remote_parent_id")?,
            etag: row.get("last_etag")?,
            version: row.get("last_local_version")?,
            last_push_id: row.get("last_push_id")?,
            task_marker: row.get("task_marker")?,
        })
    }

    pub fn local(
        item: &Item,
        provider: &str,
        container: &str,
        remote: String,
        etag: Option<String>,
    ) -> Self {
        Self {
            kind: item.kind().into(),
            id: item.id().into(),
            provider: provider.into(),
            container: container.into(),
            remote,
            parent: None,
            etag,
            version: item.version(),
            last_push_id: None,
            task_marker: None,
        }
    }

    pub fn for_remote(
        db: &Connection,
        provider: &str,
        container: &str,
        id: &str,
    ) -> Result<Option<Self>> {
        Ok(db.prepare_cached(
            "SELECT * FROM sync_bindings WHERE provider=?1 AND remote_container=?2 AND remote_id=?3"
        )?.query_row(params![provider,container,id], Self::row).optional()?)
    }

    pub fn for_local(
        db: &Connection,
        kind: &str,
        id: &str,
        provider: &str,
        container: &str,
    ) -> Result<Option<Self>> {
        Ok(db
            .prepare_cached(
                "SELECT * FROM sync_bindings
                 WHERE local_kind=?1 AND local_id=?2 AND provider=?3 AND remote_container=?4",
            )?
            .query_row(params![kind, id, provider, container], Self::row)
            .optional()?)
    }

    pub fn save(&self, db: &Connection, version: i64) -> Result<()> {
        db.execute(
            "INSERT INTO sync_bindings (local_kind,local_id,provider,remote_container,remote_id,
                 last_etag,last_local_version,updated_at_ms,remote_parent_id,last_push_id,task_marker)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(local_kind,local_id,provider,remote_container) DO UPDATE SET
                 remote_id=excluded.remote_id,last_etag=excluded.last_etag,
                 last_local_version=excluded.last_local_version,updated_at_ms=excluded.updated_at_ms,
                 remote_parent_id=excluded.remote_parent_id,task_marker=excluded.task_marker,
                 last_push_id=CASE WHEN sync_bindings.remote_id=excluded.remote_id
                     THEN coalesce(excluded.last_push_id,sync_bindings.last_push_id)
                     ELSE excluded.last_push_id END",
            params![self.kind,self.id,self.provider,self.container,self.remote,self.etag,version,
                db::now_ms(),self.parent,self.last_push_id,self.task_marker],
        )?;
        Ok(())
    }

    pub fn delete(&self, db: &Connection) -> Result<()> {
        db.execute(
            "DELETE FROM sync_bindings WHERE provider=?1 AND local_kind=?2 AND local_id=?3 AND remote_container=?4 AND remote_id=?5",
            params![self.provider,self.kind,self.id,self.container,self.remote],
        )?;
        Ok(())
    }

    pub fn has_children(&self, db: &Connection) -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_bindings WHERE provider=?1 AND remote_container=?2 AND remote_parent_id=?3)",
            params![self.provider,self.container,self.remote], |row| row.get(0),
        )?)
    }

    pub fn skip(&self, db: &Connection, etag: Option<&str>) -> Result<bool> {
        if etag.is_some() && etag == self.etag.as_deref() {
            return Ok(true);
        }
        // Once this binding acknowledges the current job, only old replicas are
        // pending cleanup. Accept changes from the destination in the meantime.
        Ok(pending_id(db, &self.kind, &self.id)?.is_some_and(|id| Some(id) != self.last_push_id))
    }
}

pub fn bindings(db: &Connection, item: &Item) -> Result<Vec<Binding>> {
    Ok(db
        .prepare_cached("SELECT * FROM sync_bindings WHERE local_kind=?1 AND local_id=?2")?
        .query_map(params![item.kind(), item.id()], Binding::row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn missing(
    db: &Connection,
    provider: &str,
    container: &str,
    seen: &HashSet<String>,
) -> Result<Vec<Binding>> {
    let mut statement =
        db.prepare_cached("SELECT * FROM sync_bindings WHERE provider=?1 AND remote_container=?2")?;
    let rows = statement.query_map(params![provider, container], Binding::row)?;
    let mut absent = Vec::new();
    for row in rows {
        let binding = row?;
        if !seen.contains(&binding.remote) && !binding.skip(db, None)? {
            absent.push(binding);
        }
    }
    Ok(absent)
}

pub fn pending(db: &Connection, kind: &str, id: &str) -> Result<bool> {
    Ok(pending_id(db, kind, id)?.is_some())
}

fn pending_id(db: &Connection, kind: &str, id: &str) -> Result<Option<i64>> {
    Ok(db
        .prepare_cached("SELECT id FROM sync_outbox WHERE local_kind=?1 AND local_id=?2")?
        .query_row(params![kind, id], |row| row.get(0))
        .optional()?)
}

pub fn due(db: &Db, lane: Lane, claimed: &[&str]) -> Result<Option<Work>> {
    db.read(|conn| {
        let mut statement = conn.prepare_cached(
            "WITH jobs AS (
                SELECT o.id, o.attempts, o.local_kind, o.local_id,
                    (o.local_kind='event'
                        OR (t.status IN ('todo','done') AND t.due_at_ms IS NOT NULL)
                        OR EXISTS (SELECT 1 FROM sync_bindings b WHERE b.local_kind=o.local_kind AND b.local_id=o.local_id AND b.provider='google_cal')
                        OR EXISTS (SELECT 1 FROM sync_creates c WHERE c.local_kind=o.local_kind AND c.local_id=o.local_id AND c.provider='google_cal')
                    ) AS calendar,
                    ((t.status IN ('todo','done') AND t.due_at_ms IS NULL)
                        OR EXISTS (SELECT 1 FROM sync_bindings b WHERE b.local_kind=o.local_kind AND b.local_id=o.local_id AND b.provider='google_tasks')
                        OR EXISTS (SELECT 1 FROM sync_creates c WHERE c.local_kind=o.local_kind AND c.local_id=o.local_id AND c.provider='google_tasks')
                    ) AS tasks
                FROM sync_outbox o
                LEFT JOIN todos t ON o.local_kind='todo' AND t.id=o.local_id
                WHERE o.next_retry_at_ms<=?1 AND o.local_id NOT IN (SELECT value FROM json_each(?3))
            )
            SELECT id, attempts, local_kind, local_id FROM jobs
            WHERE (CASE WHEN calendar AND tasks THEN 2 WHEN calendar THEN 0 ELSE 1 END)=?2
            ORDER BY id LIMIT 1"
        )?;
        let row = statement.query_row(params![db::now_ms(), lane as u8, db::encode(&claimed)?], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?))
        }).optional()?;
        row.map(|(id, attempts, kind, local)| {
            Ok(Work { id, attempts, item: Item::load(conn, &kind, &local)? })
        }).transpose()
    })
}

pub fn done(db: &Db, id: i64) -> Result<()> {
    db.write(|tx| {
        tx.execute("DELETE FROM sync_outbox WHERE id=?1", [id])?;
        Ok(())
    })
}

pub fn retry_all(db: &Db) -> Result<()> {
    db.write(|tx| {
        tx.execute(
            "UPDATE sync_outbox SET next_retry_at_ms=min(next_retry_at_ms,?1)",
            [db::now_ms()],
        )?;
        Ok(())
    })
}

pub fn current(db: &Db, id: i64) -> Result<bool> {
    db.read(|conn| {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_outbox WHERE id=?1)",
            [id],
            |row| row.get(0),
        )?)
    })
}

pub fn failed(
    db: &Db,
    id: i64,
    attempts: u32,
    error: &str,
    retry_after: Option<i64>,
) -> Result<()> {
    let delay = 2_i64.pow(attempts.min(9)) * 1_000;
    let retry = db::now_ms().saturating_add(delay.max(retry_after.unwrap_or(0)));
    db.write(|tx| {
        tx.execute(
            "UPDATE sync_outbox SET attempts=attempts+1,last_error=?1,next_retry_at_ms=?2 WHERE id=?3",
            params![error,retry,id],
        )?;
        Ok(())
    })
}

#[derive(Clone, Debug)]
pub struct Create {
    pub provider: String,
    pub container: String,
    pub key: String,
    pub sent_at_ms: Option<i64>,
    pub sent_version: Option<i64>,
}

impl Create {
    fn row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            provider: row.get(0)?,
            container: row.get(1)?,
            key: row.get(2)?,
            sent_at_ms: row.get(3)?,
            sent_version: row.get(4)?,
        })
    }

    pub fn prepare(db: &Db, item: &Item, provider: &str, container: &str) -> Result<Self> {
        db.write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO sync_creates(local_kind,local_id,provider,remote_container,create_key)
                 VALUES (?1,?2,?3,?4,?5)",
                params![item.kind(),item.id(),provider,container,
                format!("a{}{}", item.id().replace('-', ""), uuid::Uuid::new_v4().simple())],
            )?;
            Ok(tx.query_row(
                "SELECT provider,remote_container,create_key,sent_at_ms,sent_version FROM sync_creates
                 WHERE local_kind=?1 AND local_id=?2 AND provider=?3 AND remote_container=?4",
                params![item.kind(),item.id(),provider,container], Self::row,
            )?)
        })
    }

    pub fn for_item(db: &Connection, item: &Item) -> Result<Vec<Self>> {
        Ok(db.prepare_cached(
            "SELECT provider,remote_container,create_key,sent_at_ms,sent_version FROM sync_creates
             WHERE local_kind=?1 AND local_id=?2 ORDER BY provider,remote_container"
        )?.query_map(params![item.kind(),item.id()], Self::row)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_sent(&mut self, db: &Db, version: i64) -> Result<()> {
        self.sent_at_ms = Some(db::now_ms());
        self.sent_version = Some(version);
        db.write(|tx| {
            tx.execute(
                "UPDATE sync_creates SET sent_at_ms=?1,sent_version=?2 WHERE create_key=?3",
                params![self.sent_at_ms, version, self.key],
            )?;
            Ok(())
        })
    }

    pub fn finish(&self, db: &Connection) -> Result<()> {
        db.execute("DELETE FROM sync_creates WHERE create_key=?1", [&self.key])?;
        Ok(())
    }

    pub fn record(&self, db: &Db, binding: &Binding) -> Result<()> {
        db.write(|tx| {
            binding.save(tx, binding.version)?;
            self.finish(tx)
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Channel {
    pub key: String,
    pub provider: String,
    pub container: String,
    #[serde(skip)]
    pub cursor: Option<String>,
    #[serde(skip)]
    pub watch_id: Option<String>,
    #[serde(skip)]
    pub resource: Option<String>,
    #[serde(skip)]
    pub watch_expires_ms: Option<i64>,
    pub last_full_ms: Option<i64>,
    pub updated_ms: i64,
}

fn channel_row(row: &Row<'_>) -> rusqlite::Result<Channel> {
    Ok(Channel {
        key: row.get("channel_key")?,
        provider: row.get("provider")?,
        container: row.get("remote_container")?,
        cursor: row.get("sync_cursor")?,
        watch_id: row.get("watch_channel_id")?,
        resource: row.get("watch_resource_id")?,
        watch_expires_ms: row.get("watch_expires_ms")?,
        last_full_ms: row.get("last_full_sync_ms")?,
        updated_ms: row.get("updated_at_ms")?,
    })
}

impl Channel {
    pub fn get(db: &Db, provider: &str, container: &str) -> Result<Self> {
        let prefix = if provider == "google_cal" {
            "gcal"
        } else {
            "gtasks"
        };
        let key = format!("{prefix}:{container}");
        if let Some(channel) = db.read(|conn| {
            Ok(conn
                .query_row(
                    "SELECT * FROM sync_channels WHERE channel_key=?1",
                    [&key],
                    channel_row,
                )
                .optional()?)
        })? {
            return Ok(channel);
        }
        db.write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO sync_channels(channel_key,provider,remote_container,updated_at_ms) VALUES (?1,?2,?3,0)",
                params![key,provider,container],
            )?;
            Ok(tx.query_row("SELECT * FROM sync_channels WHERE channel_key=?1", [&key], channel_row)?)
        })
    }

    pub fn update(&self, tx: &Transaction<'_>, cursor: Option<&str>, full: bool) -> Result<()> {
        tx.execute(
            "UPDATE sync_channels SET sync_cursor=?2,updated_at_ms=?3,last_full_sync_ms=CASE WHEN ?4 THEN ?3 ELSE last_full_sync_ms END
              WHERE channel_key=?1",
            params![self.key,cursor,db::now_ms(),full],
        )?;
        Ok(())
    }

    pub fn begin_watch(&self, db: &Db, id: &str, hash: &str, expires: i64) -> Result<()> {
        db.write(|tx| {
            tx.execute("DELETE FROM sync_watches WHERE expires_ms <= ?1", [db::now_ms()])?;
            tx.execute(
                "INSERT INTO sync_watches(id,channel_key,token_hash,expires_ms) VALUES (?1,?2,?3,?4)",
                params![id,self.key,hash,expires],
            )?;
            Ok(())
        })
    }

    pub fn save_watch(
        &self,
        db: &Db,
        id: &str,
        resource: &str,
        hash: &str,
        expires: i64,
    ) -> Result<()> {
        db.write(|tx| {
            tx.execute("UPDATE sync_watches SET resource_id=?2,expires_ms=?3 WHERE id=?1", params![id,resource,expires])?;
            tx.execute(
                "UPDATE sync_channels SET watch_channel_id=?2,watch_resource_id=?3,watch_token_hash=?4,watch_expires_ms=?5
                 WHERE channel_key=?1", params![self.key,id,resource,hash,expires],
            )?;
            Ok(())
        })
    }

    pub fn remove_watch(db: &Db, id: &str) -> Result<()> {
        db.write(|tx| {
            tx.execute("DELETE FROM sync_watches WHERE id=?1", [id])?;
            Ok(())
        })
    }
}

pub fn validate_watch(db: &Db, id: &str, token: &str, resource: &str) -> Result<()> {
    db.read(|conn| {
        let known: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT token_hash,resource_id FROM sync_watches WHERE id=?1 AND expires_ms>?2",
                params![id, db::now_ms()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let valid = known.is_some_and(|(hash, known_resource)| {
            auth::matches_hash(&hash, token)
                && known_resource
                    .as_deref()
                    .is_none_or(|expected| expected == resource)
        });
        valid.then_some(()).ok_or(Error::Unauthorized)
    })
}

pub fn cancelled(tx: &Transaction<'_>, binding: &Binding) -> Result<()> {
    match Item::load(tx, &binding.kind, &binding.id)? {
        Item::Event(old) if old.active() => {
            let mut new = old.as_ref().clone();
            new.status = "cancelled".into();
            new.advance(tx)?;
            new.save(tx, Some(&old), "sync:google_cal", "cancelled", None)?;
            crate::events::mirror_series_instances(tx, &new)?;
        }
        Item::Todo(mut todo) if todo.active() => {
            todo.status = "cancelled".into();
            todo.completed_at_ms = None;
            todo.advance(tx)?;
            todo.save(tx)?;
            crate::tracking::touch_goal_if_some(
                tx,
                todo.fields.goal_id.as_deref(),
                todo.updated_at_ms,
            )?;
            for mut child in crate::todos::children(tx, &todo.id)? {
                child.fields.parent_id = None;
                child.advance(tx)?;
                child.save(tx)?;
            }
        }
        _ => {}
    }
    binding.delete(tx)
}

pub fn health(db: &Db) -> Result<(i64, i64, Vec<Channel>)> {
    db.read(|conn| {
        let (pending, retrying) = conn.query_row(
            "SELECT count(*),coalesce(sum(attempts>0),0) FROM sync_outbox",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let channels = conn
            .prepare_cached("SELECT * FROM sync_channels ORDER BY channel_key")?
            .query_map([], channel_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok((pending, retrying, channels))
    })
}
