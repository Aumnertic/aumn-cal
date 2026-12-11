use crate::{
    auth::Actor,
    db::{self, Db},
    error::{Error, Result},
    events::{self, Action, Edit, Event, idempotency_id, patch, priority, version},
    goals::{Goal, clean_optional_id},
    time,
    tracking::{TrackedItem, touch_goal_if_some},
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, named_params, params};
use serde::{Deserialize, Serialize};

/// Local list slugs mapped to Google Tasks lists (`google.task_lists`).
/// A todo must belong to one of them; anything else would never sync.
pub type Lists = std::collections::BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoFields {
    pub title: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default = "inbox")]
    pub list_slug: String,
    pub parent_id: Option<String>,
    pub due_date: Option<String>,
    pub due_at_ms: Option<i64>,
    pub scheduled_event_id: Option<String>,
    #[serde(default)]
    pub goal_id: Option<String>,
    #[serde(default)]
    pub tracked_item_id: Option<String>,
    #[serde(default = "priority")]
    pub priority: u8,
}

fn inbox() -> String {
    "inbox".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Todo {
    pub id: String,
    pub source: String,
    pub source_ref: Option<String>,
    pub external_id: Option<String>,
    #[serde(flatten)]
    pub fields: TodoFields,
    pub status: String,
    pub completed_at_ms: Option<i64>,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Deserialize)]
pub struct NewTodo {
    pub source_ref: Option<String>,
    pub external_id: Option<String>,
    #[serde(flatten)]
    pub fields: TodoFields,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoQuery {
    pub status: Option<String>,
    pub list_slug: Option<String>,
    pub parent_id: Option<String>,
    pub goal_id: Option<String>,
    pub tracked_item_id: Option<String>,
    pub source: Option<String>,
    pub external_id: Option<String>,
}

impl TodoFields {
    pub fn validate(
        &mut self,
        db: &Connection,
        id: Option<&str>,
        old: Option<&Todo>,
        lists: &Lists,
    ) -> Result<()> {
        events::title(&self.title)?;
        if self.priority > 3 || self.list_slug.trim().is_empty() {
            return Err(Error::invalid(
                "priority must be 0..3 and list_slug must be nonempty",
            ));
        }
        // Only new or moved todos are checked, so legacy rows stay editable.
        if old.is_none_or(|old| old.fields.list_slug != self.list_slug)
            && !lists.contains_key(&self.list_slug)
        {
            return Err(Error::invalid(format!(
                "unknown list_slug {:?}; configured lists: {}",
                self.list_slug,
                lists.keys().cloned().collect::<Vec<_>>().join(", ")
            )));
        }
        self.parent_id = clean_optional_id(self.parent_id.take());
        self.scheduled_event_id = clean_optional_id(self.scheduled_event_id.take());
        self.goal_id = clean_optional_id(self.goal_id.take());
        self.tracked_item_id = clean_optional_id(self.tracked_item_id.take());
        if let Some(due) = &self.due_date {
            time::date(due)?;
        }
        if let Some(due) = self.due_at_ms {
            time::timestamp(due)?;
        }
        if self.due_date.is_some() && self.due_at_ms.is_some() {
            return Err(Error::invalid("use either due_date or due_at_ms"));
        }
        if let Some(event) = &self.scheduled_event_id {
            Event::get(db, event)?;
        }
        if let Some(gid) = &self.goal_id
            && !Goal::exists(db, gid)?
        {
            return Err(Error::NotFound("goal"));
        }
        if let Some(tid) = &self.tracked_item_id
            && !TrackedItem::exists(db, tid)?
        {
            return Err(Error::NotFound("tracked item"));
        }
        if let Some(parent_id) = &self.parent_id {
            if id == Some(parent_id) {
                return Err(Error::invalid("a todo cannot be its own parent"));
            }
            let parent = Todo::get(db, parent_id)?;
            if parent.fields.parent_id.is_some()
                || parent.fields.list_slug != self.list_slug
                || matches!(parent.status.as_str(), "cancelled" | "dismissed")
            {
                return Err(Error::invalid(
                    "parent must be a top-level todo in the same list",
                ));
            }
        }
        if let Some(old) = old
            && (self.parent_id.is_some() || self.list_slug != old.fields.list_slug)
            && !children(db, &old.id)?.is_empty()
        {
            return Err(Error::invalid(
                "a todo with children must remain at the top level in its list",
            ));
        }
        Ok(())
    }
}

impl Todo {
    pub fn row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            source: row.get("source")?,
            source_ref: row.get("source_ref")?,
            external_id: row.get("external_id")?,
            fields: TodoFields {
                title: row.get("title")?,
                notes: row.get("notes")?,
                list_slug: row.get("list_slug")?,
                parent_id: row.get("parent_id")?,
                due_date: row.get("due_date")?,
                due_at_ms: row.get("due_at_ms")?,
                scheduled_event_id: row.get("scheduled_event_id")?,
                goal_id: row.get("goal_id")?,
                tracked_item_id: row.get("tracked_item_id")?,
                priority: row.get("priority")?,
            },
            status: row.get("status")?,
            completed_at_ms: row.get("completed_at_ms")?,
            version: row.get("version")?,
            created_at_ms: row.get("created_at_ms")?,
            updated_at_ms: row.get("updated_at_ms")?,
        })
    }

    pub fn load(db: &Connection, id: &str) -> Result<Option<Self>> {
        Ok(db
            .prepare_cached("SELECT * FROM todos WHERE id=?1")?
            .query_row([id], Self::row)
            .optional()?)
    }

    pub fn get(db: &Connection, id: &str) -> Result<Self> {
        Self::load(db, id)?.ok_or(Error::NotFound("todo"))
    }

    pub fn by_external(db: &Connection, source: &str, external_id: &str) -> Result<Option<Self>> {
        Ok(db
            .prepare_cached("SELECT * FROM todos WHERE source=?1 AND external_id=?2")?
            .query_row([source, external_id], Self::row)
            .optional()?)
    }

    pub fn new(
        tx: &Transaction<'_>,
        request: NewTodo,
        source: &str,
        status: &str,
        completed_at_ms: Option<i64>,
    ) -> Result<Self> {
        let now = db::change_time(tx)?;
        let todo = Self {
            id: db::new_id(),
            source: source.into(),
            source_ref: request.source_ref,
            external_id: request.external_id,
            fields: request.fields,
            status: status.into(),
            completed_at_ms,
            version: 1,
            created_at_ms: now,
            updated_at_ms: now,
        };
        todo.save(tx)?;
        Ok(todo)
    }

    pub fn save(&self, tx: &Transaction<'_>) -> Result<()> {
        let f = &self.fields;
        tx.prepare_cached(
            "INSERT INTO todos(id,list_slug,parent_id,source,external_id,source_ref,title,notes,due_date,
                 due_at_ms,scheduled_event_id,goal_id,tracked_item_id,status,priority,completed_at_ms,version,created_at_ms,updated_at_ms)
             VALUES (:id,:list,:parent,:source,:external,:ref,:title,:notes,:date,:due,:event,:goal,:tracked,:status,
                 :priority,:completed,:version,:created,:updated)
             ON CONFLICT(id) DO UPDATE SET list_slug=excluded.list_slug,parent_id=excluded.parent_id,
                 title=excluded.title,notes=excluded.notes,due_date=excluded.due_date,due_at_ms=excluded.due_at_ms,
                 scheduled_event_id=excluded.scheduled_event_id,goal_id=excluded.goal_id,tracked_item_id=excluded.tracked_item_id,
                 status=excluded.status,priority=excluded.priority,
                 completed_at_ms=excluded.completed_at_ms,version=excluded.version,updated_at_ms=excluded.updated_at_ms"
        )?.execute(named_params! {
            ":id": self.id, ":list": f.list_slug, ":parent": f.parent_id, ":source": self.source,
            ":external": self.external_id, ":ref": self.source_ref, ":title": f.title, ":notes": f.notes,
            ":date": f.due_date, ":due": f.due_at_ms, ":event": f.scheduled_event_id,
            ":goal": f.goal_id, ":tracked": f.tracked_item_id, ":status": self.status,
            ":priority": f.priority, ":completed": self.completed_at_ms, ":version": self.version,
            ":created": self.created_at_ms, ":updated": self.updated_at_ms,
        })?;
        Ok(())
    }

    pub fn advance(&mut self, tx: &Transaction<'_>) -> Result<()> {
        self.version += 1;
        self.updated_at_ms = db::change_time(tx)?;
        Ok(())
    }

    pub fn active(&self) -> bool {
        matches!(self.status.as_str(), "todo" | "done")
    }
}

pub fn create(
    db: &Db,
    mut request: NewTodo,
    actor: Actor,
    proposal: bool,
    lists: &Lists,
) -> Result<Todo> {
    request.external_id = idempotency_id(request.external_id)?;
    db.write(|tx| {
        if let Some(key) = &request.external_id
            && let Some(previous) = Todo::by_external(tx, actor.source(), key)?
        {
            return Ok(previous);
        }
        request.fields.validate(tx, None, None, lists)?;
        let todo = Todo::new(
            tx,
            request,
            actor.source(),
            if proposal { "tentative" } else { "todo" },
            None,
        )?;
        touch_goal_if_some(tx, todo.fields.goal_id.as_deref(), todo.updated_at_ms)?;
        db::mirror_change(tx, "todo", &todo.id, todo.active(), false)?;
        Ok(todo)
    })
}

pub fn edit(db: &Db, id: &str, edit: Edit, lists: &Lists) -> Result<Todo> {
    db.write(|tx| {
        let old = Todo::get(tx, id)?;
        version(edit.version, old.version)?;
        if matches!(old.status.as_str(), "cancelled" | "dismissed") {
            return Err(Error::conflict("only active todos can be edited"));
        }
        let mut new = old.clone();
        new.fields = patch(&old.fields, edit.fields)?;
        new.fields.validate(tx, Some(id), Some(&old), lists)?;
        change(tx, old, new)
    })
}

pub fn action(db: &Db, id: &str, action: &str, request: Action, lists: &Lists) -> Result<Todo> {
    db.write(|tx| {
        let old = Todo::get(tx, id)?;
        version(request.version, old.version)?;
        if action != "confirm" && !request.patch.is_empty() {
            return Err(Error::invalid("only confirm accepts a patch"));
        }
        let mut new = old.clone();
        new.status = match (action, old.status.as_str()) {
            ("confirm", "tentative") => {
                new.fields = patch(&old.fields, request.patch)?;
                new.fields.validate(tx, Some(id), Some(&old), lists)?;
                "todo"
            }
            ("complete", "todo") => {
                new.completed_at_ms = Some(db::now_ms());
                "done"
            }
            ("reopen", "done") => {
                new.completed_at_ms = None;
                "todo"
            }
            ("cancel", "todo" | "done" | "tentative") => {
                new.completed_at_ms = None;
                "cancelled"
            }
            ("dismiss", "tentative") => "dismissed",
            ("confirm" | "complete" | "reopen" | "cancel" | "dismiss", _) => {
                return Err(Error::conflict(format!(
                    "cannot {action} a {} todo",
                    old.status
                )));
            }
            _ => return Err(Error::NotFound("todo action")),
        }
        .into();
        change(tx, old, new)
    })
}

pub fn children(db: &Connection, id: &str) -> Result<Vec<Todo>> {
    Ok(db
        .prepare_cached(
            "SELECT * FROM todos WHERE parent_id=?1 AND status IN ('todo','done','tentative')",
        )?
        .query_map([id], Todo::row)?
        .collect::<rusqlite::Result<_>>()?)
}

fn change(tx: &Transaction<'_>, old: Todo, mut new: Todo) -> Result<Todo> {
    if new == old {
        return Ok(old);
    }
    new.advance(tx)?;
    new.save(tx)?;
    if old.fields.goal_id != new.fields.goal_id || old.status != new.status {
        touch_goal_if_some(tx, old.fields.goal_id.as_deref(), new.updated_at_ms)?;
        if new.fields.goal_id != old.fields.goal_id {
            touch_goal_if_some(tx, new.fields.goal_id.as_deref(), new.updated_at_ms)?;
        }
    }
    // Queue child moves before removing the corresponding parent from Google Tasks.
    let detach_local = matches!(new.status.as_str(), "cancelled" | "dismissed");
    let leaves_tasks =
        old.active() && old.fields.due_at_ms.is_none() && new.fields.due_at_ms.is_some();
    if detach_local || leaves_tasks {
        for mut child in children(tx, &new.id)? {
            if detach_local {
                child.fields.parent_id = None;
                child.advance(tx)?;
                child.save(tx)?;
            }
            db::mirror_change(tx, "todo", &child.id, child.active(), false)?;
        }
    }
    db::mirror_change(tx, "todo", &new.id, new.active(), old.active())?;
    if !detach_local
        && !leaves_tasks
        && (old.active() != new.active()
            || old.fields.due_at_ms.is_some() != new.fields.due_at_ms.is_some())
    {
        for child in children(tx, &new.id)? {
            db::mirror_change(tx, "todo", &child.id, child.active(), false)?;
        }
    }
    Ok(new)
}

pub fn list(connection: &Connection, query: &TodoQuery) -> Result<Vec<Todo>> {
    let status = query
        .status
        .as_deref()
        .unwrap_or(if query.external_id.is_some() {
            "all"
        } else {
            "active"
        });
    if !matches!(
        status,
        "active" | "all" | "todo" | "done" | "tentative" | "cancelled" | "dismissed"
    ) {
        return Err(Error::invalid("invalid todo status"));
    }
    Ok(connection.prepare_cached(
        "SELECT * FROM todos WHERE (?1='all' OR status=?1 OR (?1='active' AND status IN ('todo','done')))
         AND (?2 IS NULL OR list_slug=?2) AND (?3 IS NULL OR parent_id=?3)
         AND (?4 IS NULL OR source=?4) AND (?5 IS NULL OR external_id=?5)
         AND (?6 IS NULL OR goal_id=?6) AND (?7 IS NULL OR tracked_item_id=?7)
         ORDER BY due_date IS NULL AND due_at_ms IS NULL, coalesce(due_date, date(due_at_ms / 1000,'unixepoch')),
           due_at_ms, priority DESC,created_at_ms,id"
    )?.query_map(
        params![
            status,
            query.list_slug,
            query.parent_id,
            query.source,
            query.external_id,
            query.goal_id,
            query.tracked_item_id
        ],
        Todo::row,
    )?
        .collect::<rusqlite::Result<_>>()?)
}
