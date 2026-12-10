use crate::{
    auth::Actor,
    db::{self, Db},
    error::{Error, Result},
    events::{self, Edit, idempotency_id, patch, priority, version},
    time,
    todos::Todo,
    tracking::TrackedItem,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, named_params, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

fn general() -> String {
    "general".into()
}

fn quarter() -> String {
    "quarter".into()
}

pub(crate) fn clean_optional_id(raw: Option<String>) -> Option<String> {
    raw.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

pub(crate) fn validate_custom_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::invalid(
            "id must contain 1..64 ASCII letters, digits, hyphens, or underscores",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Milestone {
    #[serde(default)]
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub target_date: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalFields {
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default = "general")]
    pub category: String,
    #[serde(default = "quarter")]
    pub horizon: String,
    #[serde(default)]
    pub target_date: Option<String>,
    #[serde(default)]
    pub milestones: Vec<Milestone>,
    #[serde(default)]
    pub progress_pct: Option<u8>,
    #[serde(default = "priority")]
    pub priority: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalStats {
    pub milestones_done: usize,
    pub milestones_total: usize,
    pub todos_done: usize,
    pub todos_total: usize,
    pub tracking_completed: usize,
    pub tracking_total: usize,
    pub computed_progress_pct: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    pub id: String,
    pub source: String,
    pub source_ref: Option<String>,
    pub external_id: Option<String>,
    #[serde(flatten)]
    pub fields: GoalFields,
    pub status: String,
    pub status_reason: Option<String>,
    pub completed_at_ms: Option<i64>,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub stats: GoalStats,
}

#[derive(Clone, Debug, Serialize)]
pub struct GoalDetail {
    #[serde(flatten)]
    pub goal: Goal,
    pub todos: Vec<Todo>,
    pub tracked_items: Vec<TrackedItem>,
}

#[derive(Debug, Deserialize)]
pub struct NewGoal {
    #[serde(default)]
    pub id: Option<String>,
    pub source_ref: Option<String>,
    pub external_id: Option<String>,
    #[serde(flatten)]
    pub fields: GoalFields,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalQuery {
    pub status: Option<String>,
    pub horizon: Option<String>,
    pub category: Option<String>,
    pub source: Option<String>,
    pub external_id: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GoalAction {
    pub version: i64,
    pub note: Option<String>,
    pub reason: Option<String>,
    pub milestone_id: Option<String>,
    #[serde(default)]
    pub patch: Map<String, Value>,
}

impl GoalFields {
    pub fn validate(&mut self) -> Result<()> {
        events::title(&self.title)?;
        self.title = self.title.trim().to_owned();
        if !matches!(
            self.category.as_str(),
            "class" | "deadline" | "meeting" | "contest" | "personal" | "infra" | "general"
        ) {
            return Err(Error::invalid("invalid goal category"));
        }
        if !matches!(
            self.horizon.as_str(),
            "short" | "quarter" | "semester" | "year" | "long_term"
        ) {
            return Err(Error::invalid("invalid goal horizon"));
        }
        if self.priority > 3 {
            return Err(Error::invalid("priority must be 0..3"));
        }
        if self.progress_pct.is_some_and(|pct| pct > 100) {
            return Err(Error::invalid("progress_pct must be 0..100"));
        }
        self.target_date = clean_optional_id(self.target_date.take());
        if let Some(date) = &self.target_date {
            time::date(date)?;
        }
        if self.milestones.len() > 64 {
            return Err(Error::invalid("expected at most 64 milestones"));
        }
        let mut seen = BTreeSet::new();
        for ms in &mut self.milestones {
            events::title(&ms.title)?;
            ms.title = ms.title.trim().to_owned();
            if ms.id.trim().is_empty() {
                ms.id = db::new_id();
            } else {
                ms.id = ms.id.trim().to_owned();
                validate_custom_id(&ms.id)?;
            }
            if !seen.insert(ms.id.clone()) {
                return Err(Error::invalid("duplicate milestone id"));
            }
            ms.target_date = clean_optional_id(ms.target_date.take());
            if let Some(date) = &ms.target_date {
                time::date(date)?;
            }
        }
        Ok(())
    }
}

impl Goal {
    fn base_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let milestones: Vec<Milestone> = db::decode(
            row.get("milestones_json")?,
            row.as_ref().column_index("milestones_json")?,
        )?;
        let fields = GoalFields {
            title: row.get("title")?,
            summary: row.get("summary")?,
            category: row.get("category")?,
            horizon: row.get("horizon")?,
            target_date: row.get("target_date")?,
            milestones,
            progress_pct: row.get("progress_pct")?,
            priority: row.get("priority")?,
        };
        let status: String = row.get("status")?;
        let stats = compute_stats(&fields, &status, (0, 0), (0, 0));
        Ok(Self {
            id: row.get("id")?,
            source: row.get("source")?,
            source_ref: row.get("source_ref")?,
            external_id: row.get("external_id")?,
            fields,
            status,
            status_reason: row.get("status_reason")?,
            completed_at_ms: row.get("completed_at_ms")?,
            version: row.get("version")?,
            created_at_ms: row.get("created_at_ms")?,
            updated_at_ms: row.get("updated_at_ms")?,
            stats,
        })
    }

    pub fn exists(conn: &Connection, id: &str) -> Result<bool> {
        Ok(conn
            .prepare_cached("SELECT 1 FROM goals WHERE id=?1")?
            .query_row([id], |_| Ok(true))
            .optional()?
            .unwrap_or(false))
    }

    pub fn load(conn: &Connection, id: &str) -> Result<Option<Self>> {
        let Some(mut goal) = conn
            .prepare_cached("SELECT * FROM goals WHERE id=?1")?
            .query_row([id], Self::base_row)
            .optional()?
        else {
            return Ok(None);
        };
        populate_single_stats(conn, &mut goal)?;
        Ok(Some(goal))
    }

    pub fn get(conn: &Connection, id: &str) -> Result<Self> {
        Self::load(conn, id)?.ok_or(Error::NotFound("goal"))
    }

    pub fn by_external(conn: &Connection, source: &str, external_id: &str) -> Result<Option<Self>> {
        let Some(mut goal) = conn
            .prepare_cached("SELECT * FROM goals WHERE source=?1 AND external_id=?2")?
            .query_row([source, external_id], Self::base_row)
            .optional()?
        else {
            return Ok(None);
        };
        populate_single_stats(conn, &mut goal)?;
        Ok(Some(goal))
    }

    pub fn save(&self, tx: &Transaction<'_>) -> Result<()> {
        let f = &self.fields;
        let milestones_json = db::encode(&f.milestones)?;
        tx.prepare_cached(
            "INSERT INTO goals(
                id, source, external_id, source_ref, title, summary, category, horizon,
                target_date, milestones_json, progress_pct, status, status_reason,
                priority, completed_at_ms, version, created_at_ms, updated_at_ms
             )
             VALUES (
                :id, :source, :external, :ref, :title, :summary, :category, :horizon,
                :target_date, :milestones, :progress_pct, :status, :status_reason,
                :priority, :completed, :version, :created, :updated
             )
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                summary = excluded.summary,
                category = excluded.category,
                horizon = excluded.horizon,
                target_date = excluded.target_date,
                milestones_json = excluded.milestones_json,
                progress_pct = excluded.progress_pct,
                status = excluded.status,
                status_reason = excluded.status_reason,
                priority = excluded.priority,
                completed_at_ms = excluded.completed_at_ms,
                version = excluded.version,
                updated_at_ms = excluded.updated_at_ms",
        )?
        .execute(named_params! {
            ":id": self.id,
            ":source": self.source,
            ":external": self.external_id,
            ":ref": self.source_ref,
            ":title": f.title,
            ":summary": f.summary,
            ":category": f.category,
            ":horizon": f.horizon,
            ":target_date": f.target_date,
            ":milestones": milestones_json,
            ":progress_pct": f.progress_pct,
            ":status": self.status,
            ":status_reason": self.status_reason,
            ":priority": f.priority,
            ":completed": self.completed_at_ms,
            ":version": self.version,
            ":created": self.created_at_ms,
            ":updated": self.updated_at_ms,
        })?;
        Ok(())
    }

    pub fn advance(&mut self, tx: &Transaction<'_>) -> Result<()> {
        self.version += 1;
        self.updated_at_ms = db::change_time(tx)?;
        Ok(())
    }
}

fn compute_stats(
    fields: &GoalFields,
    status: &str,
    (todos_done, todos_total): (usize, usize),
    (tracking_completed, tracking_total): (usize, usize),
) -> GoalStats {
    let milestones_total = fields.milestones.len();
    let milestones_done = fields.milestones.iter().filter(|m| m.done).count();
    let computed_progress_pct = if status == "completed" {
        fields.progress_pct.unwrap_or(100)
    } else if let Some(explicit) = fields.progress_pct {
        explicit
    } else {
        let total = milestones_total + todos_total + tracking_total;
        let done = milestones_done + todos_done + tracking_completed;
        done.saturating_mul(100)
            .saturating_add(total / 2)
            .checked_div(total)
            .map_or(0, |pct| pct.min(100) as u8)
    };
    GoalStats {
        milestones_done,
        milestones_total,
        todos_done,
        todos_total,
        tracking_completed,
        tracking_total,
        computed_progress_pct,
    }
}

fn populate_single_stats(conn: &Connection, goal: &mut Goal) -> Result<()> {
    let todos: (i64, i64) = conn.query_row(
        "SELECT coalesce(sum(status='done'), 0), count(*)
         FROM todos WHERE goal_id=?1 AND status IN ('todo', 'done')",
        [&goal.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let tracking: (i64, i64) = conn.query_row(
        "SELECT coalesce(sum(status='completed'), 0), count(*)
         FROM tracked_items WHERE goal_id=?1 AND status IN ('active', 'paused', 'completed')",
        [&goal.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    goal.stats = compute_stats(
        &goal.fields,
        &goal.status,
        (todos.0.max(0) as usize, todos.1.max(0) as usize),
        (tracking.0.max(0) as usize, tracking.1.max(0) as usize),
    );
    Ok(())
}

pub(crate) fn populate_batch_stats(conn: &Connection, goals: &mut [Goal]) -> Result<()> {
    if goals.is_empty() {
        return Ok(());
    }
    let mut todo_counts: HashMap<String, (usize, usize)> = HashMap::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT goal_id, coalesce(sum(status='done'), 0), count(*)
             FROM todos
             WHERE goal_id IS NOT NULL AND status IN ('todo', 'done')
             GROUP BY goal_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as usize,
                row.get::<_, i64>(2)?.max(0) as usize,
            ))
        })?;
        for row in rows {
            let (gid, done, total) = row?;
            todo_counts.insert(gid, (done, total));
        }
    }
    let mut track_counts: HashMap<String, (usize, usize)> = HashMap::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT goal_id, coalesce(sum(status='completed'), 0), count(*)
             FROM tracked_items
             WHERE goal_id IS NOT NULL AND status IN ('active', 'paused', 'completed')
             GROUP BY goal_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?.max(0) as usize,
                row.get::<_, i64>(2)?.max(0) as usize,
            ))
        })?;
        for row in rows {
            let (gid, done, total) = row?;
            track_counts.insert(gid, (done, total));
        }
    }
    for goal in goals {
        let tc = todo_counts.get(&goal.id).copied().unwrap_or((0, 0));
        let kc = track_counts.get(&goal.id).copied().unwrap_or((0, 0));
        goal.stats = compute_stats(&goal.fields, &goal.status, tc, kc);
    }
    Ok(())
}

pub fn create(db: &Db, mut request: NewGoal, actor: Actor) -> Result<Goal> {
    request.external_id = idempotency_id(request.external_id)?;
    let custom_id = clean_optional_id(request.id);
    if let Some(id) = &custom_id {
        validate_custom_id(id)?;
    }
    db.write(|tx| {
        if let Some(key) = &request.external_id
            && let Some(previous) = Goal::by_external(tx, actor.source(), key)?
        {
            return Ok(previous);
        }
        if let Some(id) = &custom_id
            && Goal::exists(tx, id)?
        {
            return Err(Error::conflict(format!("goal `{id}` already exists")));
        }
        request.fields.validate()?;
        let now = db::change_time(tx)?;
        let stats = compute_stats(&request.fields, "active", (0, 0), (0, 0));
        let goal = Goal {
            id: custom_id.unwrap_or_else(db::new_id),
            source: actor.source().into(),
            source_ref: clean_optional_id(request.source_ref),
            external_id: request.external_id,
            fields: request.fields,
            status: "active".into(),
            status_reason: None,
            completed_at_ms: None,
            version: 1,
            created_at_ms: now,
            updated_at_ms: now,
            stats,
        };
        goal.save(tx)?;
        Ok(goal)
    })
}

pub fn detail(conn: &Connection, id: &str) -> Result<GoalDetail> {
    let goal = Goal::get(conn, id)?;
    let todos = crate::todos::list(
        conn,
        &crate::todos::TodoQuery {
            status: Some("active".into()),
            goal_id: Some(id.to_owned()),
            ..Default::default()
        },
    )?;
    let tracked_items = crate::tracking::list(
        conn,
        &crate::tracking::TrackingQuery {
            status: Some("open".into()),
            goal_id: Some(id.to_owned()),
            ..Default::default()
        },
    )?;
    Ok(GoalDetail {
        goal,
        todos,
        tracked_items,
    })
}

pub fn edit(db: &Db, id: &str, edit: Edit) -> Result<Goal> {
    db.write(|tx| {
        let old = Goal::get(tx, id)?;
        version(edit.version, old.version)?;
        let mut new = old.clone();
        new.fields = patch(&old.fields, edit.fields)?;
        new.fields.validate()?;
        if new.fields == old.fields {
            return Ok(old);
        }
        new.advance(tx)?;
        new.save(tx)?;
        populate_single_stats(tx, &mut new)?;
        Ok(new)
    })
}

pub fn action(db: &Db, id: &str, action: &str, request: GoalAction) -> Result<Goal> {
    db.write(|tx| {
        let old = Goal::get(tx, id)?;
        version(request.version, old.version)?;
        let mut new = old.clone();
        let reason = clean_optional_id(request.reason.or(request.note));
        if !request.patch.is_empty() {
            new.fields = patch(&old.fields, request.patch)?;
            new.fields.validate()?;
        }
        match action {
            "toggle_milestone" => {
                let mid = request
                    .milestone_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::invalid("milestone_id is required"))?;
                let ms = new
                    .fields
                    .milestones
                    .iter_mut()
                    .find(|m| m.id == mid)
                    .ok_or(Error::NotFound("milestone"))?;
                ms.done = !ms.done;
            }
            "complete" => match old.status.as_str() {
                "active" | "paused" => {
                    new.status = "completed".into();
                    new.completed_at_ms = Some(db::now_ms());
                    new.status_reason = reason;
                }
                _ => {
                    return Err(Error::conflict(format!(
                        "cannot complete a {} goal",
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
                        "cannot pause a {} goal",
                        old.status
                    )));
                }
            },
            "reopen" | "resume" => match old.status.as_str() {
                "paused" | "completed" | "archived" => {
                    new.status = "active".into();
                    new.completed_at_ms = None;
                    new.status_reason = reason;
                }
                _ => {
                    return Err(Error::conflict(format!(
                        "cannot {action} a {} goal",
                        old.status
                    )));
                }
            },
            "archive" => match old.status.as_str() {
                "active" | "paused" | "completed" => {
                    new.status = "archived".into();
                    if reason.is_some() {
                        new.status_reason = reason;
                    }
                }
                _ => {
                    return Err(Error::conflict(format!(
                        "cannot archive a {} goal",
                        old.status
                    )));
                }
            },
            _ => return Err(Error::NotFound("goal action")),
        }
        if new.fields == old.fields
            && new.status == old.status
            && new.status_reason == old.status_reason
            && new.completed_at_ms == old.completed_at_ms
        {
            return Ok(old);
        }
        new.advance(tx)?;
        new.save(tx)?;
        populate_single_stats(tx, &mut new)?;
        Ok(new)
    })
}

pub fn list(conn: &Connection, query: &GoalQuery) -> Result<Vec<Goal>> {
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
        "open" | "all" | "active" | "paused" | "completed" | "archived"
    ) {
        return Err(Error::invalid("invalid goal status"));
    }
    let mut goals: Vec<Goal> = conn
        .prepare_cached(
            "SELECT * FROM goals
             WHERE (?1='all' OR status=?1 OR (?1='open' AND status IN ('active', 'paused', 'completed')))
               AND (?2 IS NULL OR horizon=?2)
               AND (?3 IS NULL OR category=?3)
               AND (?4 IS NULL OR source=?4)
               AND (?5 IS NULL OR external_id=?5)
             ORDER BY
               CASE status
                 WHEN 'active' THEN 0
                 WHEN 'paused' THEN 1
                 WHEN 'completed' THEN 2
                 ELSE 3
               END,
               target_date IS NULL,
               target_date ASC,
               priority DESC,
               updated_at_ms DESC,
               id ASC",
        )?
        .query_map(
            params![
                status,
                query.horizon,
                query.category,
                query.source,
                query.external_id
            ],
            Goal::base_row,
        )?
        .collect::<rusqlite::Result<_>>()?;
    populate_batch_stats(conn, &mut goals)?;
    Ok(goals)
}

pub fn changed_since(conn: &Connection, since: i64) -> Result<Vec<Goal>> {
    let mut goals: Vec<Goal> = conn
        .prepare_cached("SELECT * FROM goals WHERE updated_at_ms>?1 ORDER BY updated_at_ms, id")?
        .query_map([since], Goal::base_row)?
        .collect::<rusqlite::Result<_>>()?;
    populate_batch_stats(conn, &mut goals)?;
    Ok(goals)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_fields(milestones_done: usize, milestones_total: usize, progress_pct: Option<u8>) -> GoalFields {
        let milestones = (0..milestones_total)
            .map(|i| Milestone {
                id: format!("ms_{i}"),
                title: format!("Milestone {i}"),
                done: i < milestones_done,
                target_date: None,
            })
            .collect();
        GoalFields {
            title: "Test Goal".into(),
            summary: String::new(),
            category: general(),
            horizon: quarter(),
            target_date: None,
            milestones,
            progress_pct,
            priority: 2,
        }
    }

    #[test]
    fn compute_stats_handles_zero_total_rounding_and_explicit_overrides() {
        // Empty goal (0/0) -> checked_div returns None -> 0%
        let empty = compute_stats(&sample_fields(0, 0, None), "active", (0, 0), (0, 0));
        assert_eq!(empty.computed_progress_pct, 0);

        // Rounding boundaries: 1/3 -> 33%, 2/3 -> 67%, 3/3 -> 100%
        let one_third = compute_stats(&sample_fields(1, 1, None), "active", (0, 1), (0, 1));
        assert_eq!(one_third.computed_progress_pct, 33);

        let two_thirds = compute_stats(&sample_fields(1, 1, None), "active", (1, 1), (0, 1));
        assert_eq!(two_thirds.computed_progress_pct, 67);

        let full = compute_stats(&sample_fields(1, 1, None), "active", (1, 1), (1, 1));
        assert_eq!(full.computed_progress_pct, 100);

        // Clamping when done exceeds total or explicit override is present
        let clamped = compute_stats(&sample_fields(0, 0, None), "active", (5, 2), (0, 0));
        assert_eq!(clamped.computed_progress_pct, 100);

        let explicit_zero = compute_stats(&sample_fields(1, 1, Some(0)), "active", (1, 1), (1, 1));
        assert_eq!(explicit_zero.computed_progress_pct, 0);

        let completed_default = compute_stats(&sample_fields(0, 2, None), "completed", (0, 1), (0, 0));
        assert_eq!(completed_default.computed_progress_pct, 100);

        let completed_explicit = compute_stats(&sample_fields(0, 2, Some(85)), "completed", (0, 1), (0, 0));
        assert_eq!(completed_explicit.computed_progress_pct, 85);
    }
}
