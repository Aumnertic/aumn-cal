use crate::{
    auth::Actor,
    db,
    error::{Error, Result},
    events::{self, Action, Edit, EventQuery},
    goals::{self, GoalAction},
    server::App,
    todos,
    tracking::{self, DetailQuery, NewTrackedUpdate, TrackingAction},
    views,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

pub async fn request(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    if let Some(origin) = headers.get("origin")
        && !origin
            .to_str()
            .ok()
            .is_some_and(|origin| app.config.mcp_origins.iter().any(|value| value == origin))
    {
        return Error::Forbidden.into_response();
    }
    if let Some(protocol) = headers.get("mcp-protocol-version")
        && !protocol
            .to_str()
            .ok()
            .is_some_and(|version| PROTOCOLS.contains(&version))
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(failure(
                Value::Null,
                -32600,
                "Unsupported MCP protocol version",
            )),
        )
            .into_response();
    }
    let message: Value = match serde_json::from_slice(&bytes) {
        Ok(message) => message,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(failure(Value::Null, -32700, "Parse error")),
            )
                .into_response();
        }
    };
    let id = message.get("id").cloned();
    if message["jsonrpc"] != "2.0"
        || id
            .as_ref()
            .is_some_and(|id| !(id.is_string() || id.is_i64() || id.is_u64()))
        || (message.get("method").and_then(Value::as_str).is_none()
            && !(message.get("result").is_some() || message.get("error").is_some()))
    {
        return Json(failure(Value::Null, -32600, "Invalid Request")).into_response();
    }
    let (Some(method), Some(id)) = (message.get("method").and_then(Value::as_str), id) else {
        return StatusCode::ACCEPTED.into_response();
    };
    let params = &message["params"];
    let value = match method {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|value| PROTOCOLS.contains(value))
                .unwrap_or(PROTOCOLS[0]);
            json!({"protocolVersion":version,"serverInfo":{"name":"aumn-cal","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}}})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Json(failure(id, -32602, "Tool name is required")).into_response();
            };
            if !TOOLS.iter().any(|(tool, _)| *tool == name) {
                return Json(failure(id, -32602, "Unknown tool")).into_response();
            }
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match invoke(app, actor, name.into(), args).await {
                Ok(value) => {
                    json!({"isError":false,"structuredContent":value,"content":[{"type":"text","text":value.to_string()}]})
                }
                Err(error) => {
                    let message = if let Error::Internal(error) = error {
                        tracing::error!(%error, "MCP tool failed");
                        "internal server error".into()
                    } else {
                        error.to_string()
                    };
                    json!({"isError":true,"content":[{"type":"text","text":message}]})
                }
            }
        }
        _ => return Json(failure(id, -32601, "Method not found")).into_response(),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":value})).into_response()
}

fn failure(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

const TOOLS: &[(&str, &str)] = &[
    (
        "agenda",
        "Read the confirmed agenda and optionally include todos. Defaults to today in the configured time zone.",
    ),
    (
        "free_slots",
        "Read maximal gaps between confirmed calendar events in [from_ms, to_ms), up to 366 days. Includes all-day events as busy; ignores todos and zero-duration events. Calendar coverage only, not guaranteed availability.",
    ),
    (
        "reminders",
        "List reminders whose trigger falls within the next few minutes.",
    ),
    (
        "events",
        "List events, or expand occurrences in a half-open epoch-millisecond window.",
    ),
    ("todos", "List personal todos by status or list."),
    ("add_event", "Add a confirmed calendar event."),
    (
        "propose_event",
        "Create a tentative calendar event awaiting confirmation.",
    ),
    ("add_todo", "Add a personal todo."),
    (
        "propose_todo",
        "Create a tentative todo awaiting confirmation.",
    ),
    (
        "event_action",
        "Apply a version-checked edit, confirm, dismiss, cancel, or restore to an event.",
    ),
    (
        "todo_action",
        "Apply a version-checked edit, confirm, complete, reopen, cancel, or dismiss to a todo.",
    ),
    (
        "goals",
        "List goals with milestone, todo, and tracking progress rollups.",
    ),
    (
        "get_goal",
        "Read a goal together with its linked todos and tracked items.",
    ),
    ("add_goal", "Create an active long-horizon goal."),
    (
        "goal_action",
        "Apply a version-checked edit, complete, pause, reopen, archive, or toggle_milestone to a goal.",
    ),
    (
        "tracking",
        "List or search cross-session tracked items.",
    ),
    (
        "get_tracking",
        "Read a tracked item and its chronological progress timeline.",
    ),
    (
        "add_tracking",
        "Create a tracked item with its initial timeline entry.",
    ),
    (
        "append_tracking_update",
        "Append a deduplicated progress entry to a tracked item timeline.",
    ),
    (
        "tracking_action",
        "Apply a version-checked edit, complete, pause, reopen, or cancel to a tracked item.",
    ),
    (
        "morning_briefing",
        "Generate a structured and Markdown morning executive briefing covering workday status, today's agenda, conflicts, focus slots, urgent todos, active goals, and stalled tracking.",
    ),
    (
        "evening_briefing",
        "Generate an evening wrap-up briefing summarizing completed todos, pending proposals, active goal rollups, and tomorrow's first commitment.",
    ),
    (
        "deadline_watchdog",
        "Scan upcoming/overdue deadlines (T-72h/24h/4h/1h), schedule overlaps, behind-pace goals, and stalled tracked items.",
    ),
    (
        "temporal_context",
        "Compile a KV-cache-friendly token-budgeted <temporal_context> system-prompt grounding block.",
    ),
    (
        "auto_schedule_plan",
        "Run the constraint-based DAG + circadian focus time-blocking solver across unscheduled todos, habits, and free slots.",
    ),
    (
        "auto_schedule_what_if",
        "Simulate hypothetical extra tasks or meetings and synthesize overload remediation options.",
    ),
    (
        "expand_recurrence",
        "Expand an RFC 5545/7529 recurring event or raw VCALENDAR across [from_ms, to_ms).",
    ),
    (
        "pending_wakeups",
        "List pending proactive wakeup envelopes queued for aumn-agent.",
    ),
    (
        "resolve_wakeup",
        "Acknowledge or snooze a proactive wakeup envelope by wakeup_id.",
    ),
    (
        "time_analytics",
        "Compute focus-health score, category breakdown, Shannon context-switch entropy, back-to-back meeting fatigue chains, after-hours encroachment, and SVG chart over [from_ms, to_ms).",
    ),
    (
        "parse_natural_language",
        "Parse free-form English or Chinese natural-language event/todo/recurrence input without mutating the database.",
    ),
    (
        "quick_add_natural",
        "Parse and persist a natural-language event or todo (either confirmed or as a tentative proposal).",
    ),
    (
        "create_booking_link",
        "Create a public availability booking link with buffers, notice rules, and daily booking caps.",
    ),
    (
        "group_find_slots",
        "Find timezone-fair group meeting slots across the local host and multi-timezone external participants (supports RFC 5545 VFREEBUSY).",
    ),
];

fn tools() -> Vec<Value> {
    TOOLS.iter().map(|(name, description)| {
        let (properties, required) = match *name {
            "agenda" => (json!({"from_ms":{"type":"integer"},"to_ms":{"type":"integer"},"include_todos":{"type":"boolean"}}), vec![]),
            "free_slots" => (json!({
                "from_ms":{"type":"integer","description":"Inclusive start in epoch milliseconds"},
                "to_ms":{"type":"integer","description":"Exclusive end in epoch milliseconds"},
                "min_mins":{"type":"integer","minimum":1,"maximum":1440,"default":30}
            }), vec!["from_ms", "to_ms"]),
            "reminders" => (json!({"within_mins":{"type":"integer","minimum":0,"maximum":1440}}), vec![]),
            "events" => (json!({"from_ms":{"type":"integer"},"to_ms":{"type":"integer"},"status":{"type":"string"},
                "source":{"type":"string"},"external_id":{"type":"string"}}), vec![]),
            "todos" => (json!({"status":{"type":"string"},"list_slug":{"type":"string"},"parent_id":{"type":"string"},
                "goal_id":{"type":"string"},"tracked_item_id":{"type":"string"},
                "source":{"type":"string"},"external_id":{"type":"string"}}), vec![]),
            "add_event" | "propose_event" => (
                json!({"title":{"type":"string"},"description":{"type":"string"},"location":{"type":"string"},
                  "start_at_ms":{"type":"integer"},"end_at_ms":{"type":"integer"},"all_day":{"type":"boolean"},
                  "start_date":{"type":"string","format":"date"},"end_date":{"type":"string","format":"date"},
                  "category":{"type":"string"},"event_kind":{"enum":["span","deadline","reminder"]},"timezone":{"type":"string"},
                  "rrule":{"type":"string"},"reminders":{"type":"array","items":{"type":"integer","minimum":0}},
                  "source_ref":{"type":"string"},"external_id":{"type":"string"},"priority":{"type":"integer","minimum":0,"maximum":3},
                  "confidence":{"type":"number","minimum":0,"maximum":1}}),
                vec!["title"],
            ),
            "add_todo" | "propose_todo" => (
                json!({"title":{"type":"string"},"notes":{"type":"string"},"due_date":{"type":"string","format":"date"},
                  "due_at_ms":{"type":"integer"},"parent_id":{"type":"string"},"list_slug":{"type":"string"},
                  "scheduled_event_id":{"type":"string"},"goal_id":{"type":"string"},"tracked_item_id":{"type":"string"},
                  "source_ref":{"type":"string"},"external_id":{"type":"string"},
                  "priority":{"type":"integer","minimum":0,"maximum":3}}),
                vec!["title"],
            ),
            "event_action" | "todo_action" => {
                let actions = if *name == "event_action" {
                    vec!["edit","confirm","dismiss","cancel","restore"]
                } else { vec!["edit","confirm","complete","reopen","cancel","dismiss"] };
                (json!({"id":{"type":"string"},"version":{"type":"integer","minimum":1},
                  "action":{"enum":actions},"patch":{"type":"object"},"note":{"type":"string"}}),
                 vec!["id","version","action"])
            }
            "goals" => (
                json!({"status":{"type":"string"},"horizon":{"type":"string"},"category":{"type":"string"},
                  "source":{"type":"string"},"external_id":{"type":"string"}}),
                vec![],
            ),
            "get_goal" => (json!({"id":{"type":"string"}}), vec!["id"]),
            "add_goal" => (
                json!({"id":{"type":"string"},"title":{"type":"string"},"summary":{"type":"string"},
                  "category":{"type":"string"},"horizon":{"enum":["short","quarter","semester","year","long_term"]},
                  "target_date":{"type":"string","format":"date"},
                  "milestones":{"type":"array","items":{"type":"object"}},
                  "progress_pct":{"type":"integer","minimum":0,"maximum":100},
                  "priority":{"type":"integer","minimum":0,"maximum":3},
                  "source_ref":{"type":"string"},"external_id":{"type":"string"}}),
                vec!["title"],
            ),
            "goal_action" => (
                json!({"id":{"type":"string"},"version":{"type":"integer","minimum":1},
                  "action":{"enum":["edit","complete","pause","reopen","resume","archive","toggle_milestone"]},
                  "milestone_id":{"type":"string"},"patch":{"type":"object"},"note":{"type":"string"},"reason":{"type":"string"}}),
                vec!["id","version","action"],
            ),
            "tracking" => (
                json!({"status":{"type":"string"},"goal_id":{"type":"string"},"q":{"type":"string"},
                  "source":{"type":"string"},"external_id":{"type":"string"}}),
                vec![],
            ),
            "get_tracking" => (
                json!({"id":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":200},"cursor":{"type":"string"}}),
                vec!["id"],
            ),
            "add_tracking" => (
                json!({"id":{"type":"string"},"title":{"type":"string"},"background":{"type":"string"},
                  "current_state":{"type":"string"},"initial_description":{"type":"string"},
                  "effective_at_ms":{"type":"integer"},"goal_id":{"type":"string"},
                  "event_id":{"type":"string"},"todo_id":{"type":"string"},
                  "refs":{"type":"array","items":{"type":"string"}},
                  "priority":{"type":"integer","minimum":0,"maximum":3},
                  "source_kind":{"type":"string"},"source_event_id":{"type":"string"},
                  "source_ref":{"type":"string"},"external_id":{"type":"string"}}),
                vec!["title"],
            ),
            "append_tracking_update" => (
                json!({"item_id":{"type":"string"},"id":{"type":"string"},"title":{"type":"string"},
                  "current_state":{"type":"string"},"description":{"type":"string"},
                  "effective_at_ms":{"type":"integer"},"source_kind":{"type":"string"},
                  "source_event_id":{"type":"string"},"source_ref":{"type":"string"},"notified":{"type":"boolean"}}),
                vec!["item_id","current_state"],
            ),
            "tracking_action" => (
                json!({"id":{"type":"string"},"version":{"type":"integer","minimum":1},
                  "action":{"enum":["edit","complete","close","pause","reopen","resume","cancel"]},
                  "patch":{"type":"object"},"note":{"type":"string"},"reason":{"type":"string"}}),
                vec!["id","version","action"],
            ),
            "morning_briefing" | "evening_briefing" => (
                json!({"date":{"type":"string","format":"date"},
                  "min_focus_slot_mins":{"type":"integer","minimum":15,"maximum":480},
                  "stalled_tracking_days":{"type":"integer","minimum":1,"maximum":90}}),
                vec![],
            ),
            "deadline_watchdog" => (
                json!({"horizon_hours":{"type":"integer","minimum":1,"maximum":336},
                  "stalled_tracking_days":{"type":"integer","minimum":1,"maximum":90},
                  "enqueue_outbox":{"type":"boolean"},
                  "now_ms":{"type":"integer"}}),
                vec![],
            ),
            "temporal_context" => (
                json!({"max_tokens":{"type":"integer","minimum":120,"maximum":8000},
                  "lookahead_hours":{"type":"integer","minimum":4,"maximum":168},
                  "include_proposals":{"type":"boolean"},
                  "now_ms":{"type":"integer"},
                  "cache_bucket_mins":{"type":"integer","minimum":1,"maximum":60}}),
                vec![],
            ),
            "auto_schedule_plan" => (
                json!({"from_ms":{"type":"integer"},"to_ms":{"type":"integer"},
                  "include_unscheduled_todos":{"type":"boolean"},
                  "default_todo_duration_mins":{"type":"integer","minimum":10,"maximum":480},
                  "include_stored_habits":{"type":"boolean"},
                  "extra_tasks":{"type":"array","items":{"type":"object"}}}),
                vec!["from_ms","to_ms"],
            ),
            "auto_schedule_what_if" => (
                json!({"from_ms":{"type":"integer"},"to_ms":{"type":"integer"},
                  "include_unscheduled_todos":{"type":"boolean"},
                  "hypothetical":{"type":"object"}}),
                vec!["from_ms","to_ms","hypothetical"],
            ),
            "expand_recurrence" => (
                json!({"event_id":{"type":"string"},"ics":{"type":"string"},
                  "from_ms":{"type":"integer"},"to_ms":{"type":"integer"},
                  "max_instances":{"type":"integer","minimum":1,"maximum":10000},
                  "include_cancelled":{"type":"boolean"}}),
                vec!["from_ms","to_ms"],
            ),
            "pending_wakeups" => (
                json!({"limit":{"type":"integer","minimum":1,"maximum":200}}),
                vec![],
            ),
            "resolve_wakeup" => (
                json!({"wakeup_id":{"type":"string"},"snooze_mins":{"type":"integer","minimum":1,"maximum":10080}}),
                vec!["wakeup_id"],
            ),
            "time_analytics" => (
                json!({"from_ms":{"type":"integer"},"to_ms":{"type":"integer"},
                  "workday_start_hour":{"type":"integer","minimum":0,"maximum":22},
                  "workday_end_hour":{"type":"integer","minimum":1,"maximum":24},
                  "min_focus_block_mins":{"type":"integer","minimum":15,"maximum":480}}),
                vec!["from_ms","to_ms"],
            ),
            "parse_natural_language" => (
                json!({"input":{"type":"string"},"timezone":{"type":"string"},"reference_now_ms":{"type":"integer"}}),
                vec!["input"],
            ),
            "quick_add_natural" => (
                json!({"input":{"type":"string"},"timezone":{"type":"string"},
                  "reference_now_ms":{"type":"integer"},"as_proposal":{"type":"boolean"},
                  "list_slug":{"type":"string"}}),
                vec!["input"],
            ),
            "create_booking_link" => (
                json!({"slug":{"type":"string"},"title":{"type":"string"},"description":{"type":"string"},
                  "location":{"type":"string"},"category":{"type":"string"},
                  "duration_mins":{"type":"integer","minimum":10,"maximum":480},
                  "slot_step_mins":{"type":"integer","minimum":5,"maximum":240},
                  "buffer_before_mins":{"type":"integer","minimum":0},"buffer_after_mins":{"type":"integer","minimum":0},
                  "min_notice_mins":{"type":"integer","minimum":0},"max_advance_days":{"type":"integer","minimum":1,"maximum":365},
                  "max_bookings_per_day":{"type":"integer","minimum":1},"auto_confirm":{"type":"boolean"}}),
                vec!["slug","title","duration_mins"],
            ),
            "group_find_slots" => (
                json!({"from_ms":{"type":"integer"},"to_ms":{"type":"integer"},
                  "duration_mins":{"type":"integer","minimum":10,"maximum":480},
                  "step_mins":{"type":"integer","minimum":5,"maximum":120},
                  "include_local_host":{"type":"boolean"},
                  "participants":{"type":"array","items":{"type":"object"}},
                  "max_suggestions":{"type":"integer","minimum":1,"maximum":50}}),
                vec!["from_ms","to_ms","duration_mins"],
            ),
            _ => unreachable!(),
        };
        json!({"name":name, "description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})
    }).collect()
}

#[derive(Deserialize)]
struct ActionArguments {
    id: String,
    action: String,
    #[serde(flatten)]
    request: Action,
}

#[derive(Deserialize)]
struct IdArg {
    id: String,
}

#[derive(Deserialize)]
struct TrackingDetailArgs {
    id: String,
    #[serde(flatten)]
    query: DetailQuery,
}

#[derive(Deserialize)]
struct GoalActionArgs {
    id: String,
    action: String,
    #[serde(flatten)]
    request: GoalAction,
}

#[derive(Deserialize)]
struct TrackingActionArgs {
    id: String,
    action: String,
    #[serde(flatten)]
    request: TrackingAction,
}

#[derive(Deserialize)]
struct AppendUpdateArgs {
    item_id: String,
    #[serde(flatten)]
    update: NewTrackedUpdate,
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(Error::invalid)
}

fn encode<T: serde::Serialize>(value: T) -> Result<Value> {
    serde_json::to_value(value).map_err(|error| Error::Internal(error.into()))
}

async fn invoke(app: App, actor: Actor, name: String, args: Value) -> Result<Value> {
    if !args.is_object() {
        return Err(Error::invalid("tool arguments must be an object"));
    }
    let mutable = matches!(
        name.as_str(),
        "add_event"
            | "propose_event"
            | "add_todo"
            | "propose_todo"
            | "event_action"
            | "todo_action"
            | "quick_add_natural"
    );
    let data = app
        .db
        .run(move |db| {
            let zone = &app.config.timezone;
            let lists = &app.config.google.task_lists;
            match name.as_str() {
                "agenda" => encode(views::agenda(db, decode(args)?, zone)?),
                "free_slots" => encode(views::free_slots(db, decode(args)?, zone)?),
                "reminders" => Ok(
                    json!({"reminders":views::reminders(db, decode(args)?, zone, db::now_ms())?}),
                ),
                "events" => {
                    let query: EventQuery = decode(args)?;
                    match (query.from_ms, query.to_ms) {
                        (Some(from), Some(to)) => {
                            Ok(json!({"events":events::range(db, &query, from, to)?}))
                        }
                        (None, None) => {
                            db.read(|conn| Ok(json!({"events":events::list(conn, &query)?})))
                        }
                        _ => Err(Error::invalid(
                            "from_ms and to_ms must be supplied together",
                        )),
                    }
                }
                "todos" => db.read(|conn| Ok(json!({"todos":todos::list(conn, &decode(args)?)?}))),
                "add_event" | "propose_event" => encode(events::create(
                    db,
                    decode(args)?,
                    actor,
                    name == "propose_event",
                    zone,
                )?),
                "add_todo" | "propose_todo" => encode(todos::create(
                    db,
                    decode(args)?,
                    actor,
                    name == "propose_todo",
                    lists,
                )?),
                "event_action" | "todo_action" => {
                    let ActionArguments {
                        id,
                        action,
                        request,
                    } = decode(args)?;
                    if action == "edit" {
                        let edit = Edit {
                            version: request.version,
                            fields: request.patch,
                        };
                        if name == "event_action" {
                            encode(events::edit(db, &id, edit, actor, zone, None)?)
                        } else {
                            encode(todos::edit(db, &id, edit, lists)?)
                        }
                    } else if name == "event_action" {
                        encode(events::action(
                            db, &id, &action, request, actor, zone, None,
                        )?)
                    } else {
                        encode(todos::action(db, &id, &action, request, lists)?)
                    }
                }
                "goals" => db.read(|conn| Ok(json!({"goals": goals::list(conn, &decode(args)?)?}))),
                "get_goal" => {
                    let IdArg { id } = decode(args)?;
                    db.read(|conn| encode(goals::detail(conn, &id)?))
                }
                "add_goal" => encode(goals::create(db, decode(args)?, actor)?),
                "goal_action" => {
                    let GoalActionArgs {
                        id,
                        action,
                        request,
                    } = decode(args)?;
                    if action == "edit" {
                        encode(goals::edit(
                            db,
                            &id,
                            Edit {
                                version: request.version,
                                fields: request.patch,
                            },
                        )?)
                    } else {
                        encode(goals::action(db, &id, &action, request)?)
                    }
                }
                "tracking" => {
                    db.read(|conn| Ok(json!({"items": tracking::list(conn, &decode(args)?)?})))
                }
                "get_tracking" => {
                    let TrackingDetailArgs { id, query } = decode(args)?;
                    db.read(|conn| encode(tracking::detail(conn, &id, query)?))
                }
                "add_tracking" => encode(tracking::create(db, decode(args)?, actor)?),
                "append_tracking_update" => {
                    let AppendUpdateArgs { item_id, update } = decode(args)?;
                    let (item, upd, created) = tracking::append_update(db, &item_id, update)?;
                    Ok(json!({"item": item, "update": upd, "deduplicated": !created}))
                }
                "tracking_action" => {
                    let TrackingActionArgs {
                        id,
                        action,
                        request,
                    } = decode(args)?;
                    if action == "edit" {
                        encode(tracking::edit(
                            db,
                            &id,
                            Edit {
                                version: request.version,
                                fields: request.patch,
                            },
                        )?)
                    } else {
                        encode(tracking::action(db, &id, &action, request)?)
                    }
                }
                "morning_briefing" => encode(crate::agent_bridge::generate_briefing(
                    db,
                    crate::agent_bridge::BriefingEdition::Morning,
                    decode(args)?,
                    zone,
                    db::now_ms(),
                )?),
                "evening_briefing" => encode(crate::agent_bridge::generate_briefing(
                    db,
                    crate::agent_bridge::BriefingEdition::Evening,
                    decode(args)?,
                    zone,
                    db::now_ms(),
                )?),
                "deadline_watchdog" => encode(crate::agent_bridge::run_watchdog_scan(
                    db,
                    decode(args)?,
                    zone,
                )?),
                "temporal_context" => encode(crate::agent_bridge::build_temporal_prompt_context(
                    db,
                    decode(args)?,
                    zone,
                )?),
                "auto_schedule_plan" => encode(crate::auto_scheduler::build_plan_from_db(
                    db,
                    decode(args)?,
                    zone,
                )?),
                "auto_schedule_what_if" => encode(crate::auto_scheduler::run_what_if_from_db(
                    db,
                    decode(args)?,
                    zone,
                )?),
                "expand_recurrence" => encode(crate::recurrence::handle_expand(
                    db,
                    decode(args)?,
                    zone,
                )?),
                "pending_wakeups" => {
                    let q: crate::agent_bridge::WakeupListQuery = decode(args)?;
                    let list = crate::agent_bridge::list_due_wakeups(
                        db,
                        db::now_ms(),
                        q.limit.unwrap_or(50),
                    )?;
                    Ok(json!({ "wakeups": list, "stats": crate::agent_bridge::outbox_stats(db)? }))
                }
                "resolve_wakeup" => {
                    #[derive(Deserialize)]
                    struct ResolveArgs {
                        wakeup_id: String,
                        snooze_mins: Option<u32>,
                    }
                    let r: ResolveArgs = decode(args)?;
                    let updated = match r.snooze_mins {
                        Some(m) => crate::agent_bridge::snooze_wakeup(db, &r.wakeup_id, m)?,
                        None => crate::agent_bridge::ack_wakeup(db, &r.wakeup_id)?,
                    };
                    encode(updated)
                }
                "time_analytics" => encode(crate::analytics_booking::compute_time_analytics(
                    db,
                    decode(args)?,
                    zone,
                )?),
                "parse_natural_language" => {
                    let req: crate::analytics_booking::NlParseRequest = decode(args)?;
                    let tz = req.timezone.as_deref().unwrap_or(zone);
                    let now_ms = req.reference_now_ms.unwrap_or_else(db::now_ms);
                    encode(crate::analytics_booking::parse_natural_language(
                        &req.input, tz, now_ms,
                    )?)
                }
                "quick_add_natural" => {
                    let mut req: crate::analytics_booking::NlQuickAddRequest = decode(args)?;
                    if actor == Actor::Agent {
                        req.as_proposal = true;
                    }
                    encode(crate::analytics_booking::quick_add_natural_language(
                        db, req, actor, zone, lists,
                    )?)
                }
                "create_booking_link" => {
                    actor.human()?;
                    encode(crate::analytics_booking::create_booking_link(
                        db,
                        decode(args)?,
                    )?)
                }
                "group_find_slots" => encode(crate::analytics_booking::find_group_meeting_slots(
                    db,
                    decode(args)?,
                    zone,
                )?),
                _ => Err(Error::NotFound("tool")),
            }
        })
        .await?;
    if mutable {
        app.sync.changed();
    }
    Ok(data)
}
