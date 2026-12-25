use crate::error::{Error, Result};
use anyhow::Context;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

#[derive(Clone)]
pub struct Db {
    connection: Arc<Mutex<Connection>>,
    changes: watch::Sender<i64>,
}

impl Db {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let mut last_err = None;
        for attempt in 0..5u64 {
            match Self::try_open_once(path) {
                Ok(db) => return Ok(db),
                Err(err) => {
                    let busy = err
                        .downcast_ref::<rusqlite::Error>()
                        .is_some_and(is_transient_lock_error);
                    if !busy || attempt == 4 {
                        return Err(err);
                    }
                    last_err = Some(err);
                    std::thread::sleep(Duration::from_millis(25 * (attempt + 1)));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("failed to open {}", path.display())))
    }

    fn try_open_once(path: &Path) -> anyhow::Result<Self> {
        let mut connection =
            Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        connection.busy_timeout(Duration::from_secs(10))?;
        connection.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA wal_autocheckpoint=1000;",
        )?;
        connection.set_prepared_statement_cache_capacity(96);
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > 5 {
            anyhow::bail!("unsupported cal.db schema version {version}");
        }
        if version == 0 {
            tx.execute_batch(include_str!("../migrations/0001_init.sql"))?;
        }
        if version < 2 {
            tx.execute_batch(include_str!("../migrations/0002_sync_recovery.sql"))?;
            tx.pragma_update(None, "user_version", 2)?;
        }
        if version < 3 {
            tx.execute_batch(include_str!("../migrations/0003_web_sessions.sql"))?;
            tx.pragma_update(None, "user_version", 3)?;
        }
        if version < 4 {
            tx.execute_batch(include_str!("../migrations/0004_goals_and_tracking.sql"))?;
            tx.pragma_update(None, "user_version", 4)?;
        }
        if version < 5 {
            tx.execute_batch(include_str!("../migrations/0005_workdays.sql"))?;
            tx.pragma_update(None, "user_version", 5)?;
        }
        tx.commit()?;
        let (changes, _) = watch::channel(cursor(&connection)?);
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
            changes,
        })
    }

    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| Error::Internal(anyhow::anyhow!("database mutex poisoned")))?;
        f(&connection)
    }

    pub fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| Error::Internal(anyhow::anyhow!("database mutex poisoned")))?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let data = f(&tx)?;
        let committed_cursor = cursor(&tx)?;
        tx.commit()?;
        // Publish while still holding the connection so concurrent commits stay ordered.
        self.changes.send_if_modified(|last| {
            let advanced = committed_cursor > *last;
            *last = committed_cursor;
            advanced
        });
        Ok(data)
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<i64> {
        self.changes.subscribe()
    }

    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || f(&db))
            .await
            .map_err(|error| Error::Internal(error.into()))?
    }
}

pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

pub fn cursor(conn: &Connection) -> rusqlite::Result<i64> {
    conn.prepare_cached("SELECT at_ms FROM change_clock WHERE singleton=1")?
        .query_row([], |row| row.get(0))
}

pub fn change_time(tx: &Transaction<'_>) -> Result<i64> {
    Ok(tx.query_row(
        "UPDATE change_clock SET at_ms = max(at_ms + 1, ?1) RETURNING at_ms",
        [now_ms()],
        |row| row.get(0),
    )?)
}

pub fn enqueue(tx: &Transaction<'_>, kind: &str, id: &str, active: bool) -> Result<()> {
    let now = now_ms();
    tx.execute(
        "INSERT OR REPLACE INTO sync_outbox (local_kind, local_id, op, next_retry_at_ms, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?4)",
        params![kind, id, if active { "upsert" } else { "delete" }, now],
    )?;
    Ok(())
}

pub fn mirror_change(
    tx: &Transaction<'_>,
    kind: &str,
    id: &str,
    active: bool,
    was_active: bool,
) -> Result<()> {
    if active || was_active {
        enqueue(tx, kind, id, active)?;
    }
    Ok(())
}

pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

pub fn decode<T: serde::de::DeserializeOwned>(text: String, column: usize) -> rusqlite::Result<T> {
    serde_json::from_str(&text).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

pub fn encode<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|error| Error::Internal(error.into()))
}

pub fn lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)
}

fn is_transient_lock_error(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _
        )
    )
}
