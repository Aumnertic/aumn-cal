use super::{
    client::{self, Client, endpoint},
    google_cal::{external_id, with_etag},
    store::{self, Binding, Channel, Create, Item},
};
use crate::{
    config::Google,
    db::{self, Db},
    error, time,
    todos::{NewTodo, Todo, TodoFields},
};
use anyhow::{Result, ensure};
use reqwest::{Method, StatusCode};
use rusqlite::Transaction;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use url::Url;

pub const PROVIDER: &str = "google_tasks";
const MARKER: &str = "[[aumn-cal:";

#[derive(Clone)]
pub struct Tasks {
    client: Client,
    config: Google,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteTask {
    id: String,
    etag: Option<String>,
    title: Option<String>,
    notes: Option<String>,
    status: Option<String>,
    due: Option<String>,
    completed: Option<String>,
    updated: Option<String>,
    parent: Option<String>,
    #[serde(default)]
    deleted: bool,
}

impl RemoteTask {
    fn binding(self, item: &Item, container: &str) -> Binding {
        let mut binding = Binding::local(item, PROVIDER, container, self.id, self.etag);
        binding.parent = self.parent;
        binding
    }

    fn notes(&self) -> (Option<&str>, &str) {
        let notes = self.notes.as_deref().unwrap_or("");
        if let Some((key, suffix)) = notes
            .strip_prefix(MARKER)
            .and_then(|tail| tail.split_once("]]"))
            && key.len() == 65
            && key.starts_with('a')
            && key.bytes().all(|char| char.is_ascii_hexdigit())
        {
            if let Some(text) = suffix
                .strip_prefix("\r\n")
                .or_else(|| suffix.strip_prefix('\n'))
            {
                return (Some(key), text);
            }
            if suffix.is_empty() {
                return (Some(key), "");
            }
        }
        (None, notes)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    #[serde(default)]
    items: Vec<RemoteTask>,
    next_page_token: Option<String>,
}

impl Tasks {
    pub fn new(client: Client, config: Google) -> Self {
        Self { client, config }
    }

    fn url(&self, container: &str, suffix: &[&str]) -> Url {
        let mut segments = vec!["lists", container, "tasks"];
        segments.extend_from_slice(suffix);
        endpoint(&self.config.tasks_api, &segments)
    }

    async fn pages(&self, container: &str, cursor: Option<&str>) -> Result<Vec<RemoteTask>> {
        let mut tasks = Vec::new();
        let mut page = None::<String>;
        loop {
            let mut request = self
                .client
                .request(Method::GET, self.url(container, &[]))
                .query(&[
                    ("showCompleted", "true"),
                    ("showHidden", "true"),
                    ("showDeleted", "true"),
                    ("maxResults", "100"),
                ]);
            if let Some(cursor) = cursor {
                request = request.query(&[("updatedMin", cursor)]);
            }
            if let Some(token) = page.as_deref() {
                request = request.query(&[("pageToken", token)]);
            }
            let result: Page = self.client.json("list tasks", request).await?;
            tasks.extend(result.items);
            if result.next_page_token.is_none() {
                return Ok(tasks);
            }
            ensure!(
                page != result.next_page_token,
                "Google Tasks repeated a page token"
            );
            page = result.next_page_token;
        }
    }

    async fn get(&self, container: &str, id: &str) -> Result<Option<RemoteTask>> {
        match self
            .client
            .json(
                "get task",
                self.client.request(Method::GET, self.url(container, &[id])),
            )
            .await
        {
            Ok(task) => Ok(Some(task)),
            Err(error) if client::missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub async fn recover(&self, create: &Create, item: &Item) -> Result<Option<Binding>> {
        let Some(sent) = create.sent_at_ms else {
            return Ok(None);
        };
        let from = time::text(sent - 60_000)?;
        let tasks = self.pages(&create.container, Some(&from)).await?;
        let remote = tasks
            .into_iter()
            .find(|task| !task.deleted && task.notes().0 == Some(&create.key));
        if let Some(remote) = remote {
            let mut binding = remote.binding(item, &create.container);
            binding.version = create.sent_version.unwrap_or(0);
            binding.task_marker = Some(create.key.clone());
            return Ok(Some(binding));
        }
        // Allow a prior insert to become visible before retrying an ambiguous POST.
        ensure!(
            db::now_ms() - sent >= 10_000,
            "waiting for an unacknowledged Google Task"
        );
        Ok(None)
    }

    pub async fn create(
        &self,
        create: &Create,
        item: &Item,
        parent: Option<&str>,
    ) -> Result<Binding> {
        let mut body = payload(item)?;
        let notes = body["notes"].as_str().unwrap_or_default();
        let notes = format!("{MARKER}{}]]\n{notes}", create.key);
        ensure!(
            notes.chars().count() <= 8192,
            "Google Task notes exceed 8192 characters with the creation marker"
        );
        body["notes"] = json!(notes);
        let mut request = self
            .client
            .request(Method::POST, self.url(&create.container, &[]))
            .json(&body);
        if let Some(parent) = parent {
            request = request.query(&[("parent", parent)]);
        }
        let remote: RemoteTask = self.client.json("insert task", request).await?;
        let mut binding = remote.binding(item, &create.container);
        binding.task_marker = Some(create.key.clone());
        Ok(binding)
    }

    pub async fn strip_marker(&self, binding: &Binding, key: &str) -> Result<Binding> {
        let mut cleaned = binding.clone();
        cleaned.task_marker = None;
        let Some(task) = self
            .get(&binding.container, &binding.remote)
            .await?
            .filter(|task| !task.deleted)
        else {
            return Ok(cleaned);
        };
        let (marker, notes) = task.notes();
        if marker != Some(key) {
            return Ok(cleaned);
        }
        let Some(etag) = task.etag.as_deref() else {
            return Ok(cleaned);
        };
        let request = self
            .client
            .request(
                Method::PATCH,
                self.url(&binding.container, &[&binding.remote]),
            )
            .json(&json!({"notes":notes}));
        let result = self
            .client
            .json::<RemoteTask>("clear Task creation marker", with_etag(request, Some(etag)))
            .await;
        match result {
            Ok(stripped) => {
                // A different ETag includes a phone edit that still needs to be pulled.
                if binding.etag == task.etag {
                    cleaned.etag = stripped.etag;
                }
                Ok(cleaned)
            }
            Err(error) if client::missing(&error) => Ok(cleaned),
            Err(error) => Err(error),
        }
    }

    pub async fn update(
        &self,
        binding: &Binding,
        item: &Item,
        parent: Option<&str>,
    ) -> Result<Option<Binding>> {
        let url = self.url(&binding.container, &[&binding.remote]);
        let body = payload(item)?;
        let mut etag = binding.etag.clone();
        for _ in 0..2 {
            let request = self.client.request(Method::PATCH, url.clone()).json(&body);
            match self
                .client
                .json::<RemoteTask>("patch task", with_etag(request, etag.as_deref()))
                .await
            {
                Ok(task) => {
                    let task = if task.parent.as_deref() != parent {
                        let mut request = self.client.request(
                            Method::POST,
                            self.url(&binding.container, &[&binding.remote, "move"]),
                        );
                        if let Some(parent) = parent {
                            request = request.query(&[("parent", parent)]);
                        }
                        self.client
                            .json("move task", with_etag(request, task.etag.as_deref()))
                            .await?
                    } else {
                        task
                    };
                    return Ok(Some(task.binding(item, &binding.container)));
                }
                Err(error) if client::missing(&error) => return Ok(None),
                Err(error) if client::status(&error) == Some(StatusCode::PRECONDITION_FAILED) => {
                    let remote = self.get(&binding.container, &binding.remote).await?;
                    let Some(remote) = remote.filter(|value| !value.deleted) else {
                        return Ok(None);
                    };
                    etag = remote.etag;
                }
                Err(error) => return Err(error),
            }
        }
        anyhow::bail!("Google Task kept changing during push")
    }

    pub async fn delete(&self, binding: &Binding) -> Result<()> {
        let url = self.url(&binding.container, &[&binding.remote]);
        let mut etag = binding.etag.clone();
        for _ in 0..2 {
            match self
                .client
                .send(
                    "delete task",
                    with_etag(
                        self.client.request(Method::DELETE, url.clone()),
                        etag.as_deref(),
                    ),
                )
                .await
            {
                Ok(_) => return Ok(()),
                Err(error) if client::missing(&error) => return Ok(()),
                Err(error) if client::status(&error) == Some(StatusCode::PRECONDITION_FAILED) => {
                    let remote = self.get(&binding.container, &binding.remote).await?;
                    let Some(remote) = remote.filter(|value| !value.deleted) else {
                        return Ok(());
                    };
                    etag = remote.etag;
                }
                Err(error) => return Err(error),
            }
        }
        anyhow::bail!("Google Task kept changing during deletion")
    }

    pub async fn pull(&self, db: &Db, slug: &str, container: &str) -> Result<()> {
        let channel = Channel::get(db, PROVIDER, container)?;
        let start = db::now_ms();
        let full = channel.cursor.is_none()
            || channel
                .last_full_ms
                .is_none_or(|last| start - last >= time::DAY_MS);
        let next = time::text(start - 60_000)?;
        let cursor = if full {
            None
        } else {
            channel.cursor.as_deref()
        };
        let mut tasks = self.pages(container, cursor).await?;
        tasks.sort_by_key(|task| (task.deleted, task.parent.is_some()));
        let seen: HashSet<_> = if full {
            tasks.iter().map(|task| task.id.clone()).collect()
        } else {
            HashSet::new()
        };
        for tasks in tasks.chunks(24) {
            db.write(|tx| {
                for task in tasks {
                    self.apply(tx, slug, container, task)?;
                }
                Ok(())
            })?;
            tokio::task::yield_now().await;
        }
        db.write(|tx| {
            if full {
                for binding in store::missing(tx, PROVIDER, container, &seen)? {
                    store::cancelled(tx, &binding)?;
                }
            }
            channel.update(tx, Some(&next), full)
        })?;
        Ok(())
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        slug: &str,
        container: &str,
        remote: &RemoteTask,
    ) -> error::Result<()> {
        let binding = Binding::for_remote(tx, PROVIDER, container, &remote.id)?;
        if let Some(binding) = &binding
            && binding.skip(tx, remote.etag.as_deref())?
        {
            return Ok(());
        }
        let (marker, notes) = remote.notes();
        if binding.is_none()
            && let Some(marker) = marker
        {
            let pending: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sync_creates WHERE create_key=?1)",
                [marker],
                |r| r.get(0),
            )?;
            if pending {
                return Ok(());
            }
        }
        if remote.deleted {
            if let Some(binding) = binding.as_ref() {
                store::cancelled(tx, binding)?;
            }
            return Ok(());
        }
        let external = external_id(container, &remote.id);
        let old = match binding.as_ref() {
            Some(binding) => Todo::load(tx, &binding.id)?,
            None => Todo::by_external(tx, PROVIDER, &external)?,
        };
        let fields = remote_fields(tx, slug, container, old.as_ref(), remote, notes)?;
        let completed = remote.status.as_deref() == Some("completed");
        let completed_at = if completed {
            remote
                .completed
                .as_deref()
                .or(remote.updated.as_deref())
                .and_then(|at| at.parse::<jiff::Timestamp>().ok())
                .map(|at| at.as_millisecond())
                .or_else(|| old.as_ref().and_then(|todo| todo.completed_at_ms))
                .or_else(|| Some(db::now_ms()))
        } else {
            None
        };
        let status = if completed { "done" } else { "todo" };
        let todo = if let Some(old) = old {
            let mut todo = old.clone();
            todo.fields = fields;
            todo.status = status.into();
            todo.completed_at_ms = completed_at;
            if todo != old {
                todo.advance(tx)?;
                todo.save(tx)?;
                if old.fields.goal_id != todo.fields.goal_id || old.status != todo.status {
                    crate::tracking::touch_goal_if_some(
                        tx,
                        old.fields.goal_id.as_deref(),
                        todo.updated_at_ms,
                    )?;
                    if todo.fields.goal_id != old.fields.goal_id {
                        crate::tracking::touch_goal_if_some(
                            tx,
                            todo.fields.goal_id.as_deref(),
                            todo.updated_at_ms,
                        )?;
                    }
                }
            }
            todo
        } else {
            Todo::new(
                tx,
                NewTodo {
                    source_ref: None,
                    external_id: Some(external),
                    fields,
                },
                PROVIDER,
                status,
                completed_at,
            )?
        };
        let version = todo.version;
        let mut saved = Binding::local(
            &Item::Todo(Box::new(todo)),
            PROVIDER,
            container,
            remote.id.clone(),
            remote.etag.clone(),
        );
        saved.parent = remote.parent.clone();
        saved.task_marker = binding
            .and_then(|previous| previous.task_marker)
            .filter(|key| marker == Some(key.as_str()));
        saved.save(tx, version)
    }
}

fn remote_fields(
    tx: &Transaction<'_>,
    slug: &str,
    container: &str,
    old: Option<&Todo>,
    remote: &RemoteTask,
    notes: &str,
) -> error::Result<TodoFields> {
    let local = old.map(|item| &item.fields);
    let parent_id = if let Some(parent) = &remote.parent {
        match Binding::for_remote(tx, PROVIDER, container, parent)? {
            Some(binding) => Todo::load(tx, &binding.id)?
                .filter(|parent| {
                    parent.active()
                        && parent.fields.list_slug == slug
                        && parent.fields.parent_id.is_none()
                })
                .map(|parent| parent.id),
            None => None,
        }
    } else if let Some(parent) = local.and_then(|f| f.parent_id.as_ref()) {
        // Preserve a local parent residing on Calendar; its child has no Google Tasks parent.
        Todo::load(tx, parent)?
            .filter(|parent| parent.fields.due_at_ms.is_some() || parent.status == "tentative")
            .map(|parent| parent.id)
    } else {
        None
    };
    let date = remote
        .due
        .as_deref()
        .map(|value| time::date(value.get(..10).unwrap_or(value)))
        .transpose()?;
    let candidate = TodoFields {
        title: remote
            .title
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "(untitled)".into()),
        notes: notes.into(),
        list_slug: slug.into(),
        parent_id,
        due_date: date.map(|date| date.to_string()),
        due_at_ms: None,
        scheduled_event_id: local.and_then(|f| f.scheduled_event_id.clone()),
        goal_id: local.and_then(|f| f.goal_id.clone()),
        tracked_item_id: local.and_then(|f| f.tracked_item_id.clone()),
        priority: local.map(|f| f.priority).unwrap_or(2),
    };
    Ok(candidate)
}

fn payload(item: &Item) -> Result<Value> {
    let Item::Todo(todo) = item else {
        anyhow::bail!("Google Tasks only accepts todos");
    };
    let fields = &todo.fields;
    let due = fields
        .due_date
        .as_ref()
        .map(|date| format!("{date}T00:00:00.000Z"));
    let completed = todo.completed_at_ms.map(time::text).transpose()?;
    ensure!(
        fields.title.chars().count() <= 1024 && fields.notes.chars().count() <= 8192,
        "Google Task title or notes exceed the API limit"
    );
    Ok(json!({
        "title":fields.title, "notes":fields.notes, "due":due,
        "status":if todo.status == "done" { "completed" } else { "needsAction" },
        "completed":completed,
    }))
}
