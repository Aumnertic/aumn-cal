use crate::{
    auth::Actor,
    db,
    error::{Error, Result},
    events::{self, Action, Edit, EventQuery},
    server::App,
    todos, views,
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
];

fn tools() -> Vec<Value> {
    TOOLS.iter().map(|(name, description)| {
        let (properties, required) = match *name {
            "agenda" => (json!({"from_ms":{"type":"integer"},"to_ms":{"type":"integer"},"include_todos":{"type":"boolean"}}), vec![]),
            "reminders" => (json!({"within_mins":{"type":"integer","minimum":0,"maximum":1440}}), vec![]),
            "events" => (json!({"from_ms":{"type":"integer"},"to_ms":{"type":"integer"},"status":{"type":"string"},
                "source":{"type":"string"},"external_id":{"type":"string"}}), vec![]),
            "todos" => (json!({"status":{"type":"string"},"list_slug":{"type":"string"},"parent_id":{"type":"string"},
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
                  "scheduled_event_id":{"type":"string"},"source_ref":{"type":"string"},"external_id":{"type":"string"},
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
    );
    let data = app
        .db
        .run(move |db| {
            let zone = &app.config.timezone;
            match name.as_str() {
                "agenda" => encode(views::agenda(db, decode(args)?, zone)?),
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
                            encode(todos::edit(db, &id, edit)?)
                        }
                    } else if name == "event_action" {
                        encode(events::action(
                            db, &id, &action, request, actor, zone, None,
                        )?)
                    } else {
                        encode(todos::action(db, &id, &action, request)?)
                    }
                }
                _ => Err(Error::NotFound("tool")),
            }
        })
        .await?;
    if mutable {
        app.sync.changed();
    }
    Ok(data)
}
