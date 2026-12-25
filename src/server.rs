use crate::{
    access::{self, CallbackQuery, LoginQuery},
    auth::Actor,
    config::Config,
    db::{self, Db},
    error::{Error, Result},
    events::{self, Action, Edit, EventQuery, NewEvent},
    goals::{self, GoalAction, GoalQuery, NewGoal},
    ics, mcp, sync,
    todos::{self, NewTodo, TodoQuery},
    tracking::{
        self, DetailQuery, NewTrackedItem, NewTrackedUpdate, SyncTrackedRequest, TrackingAction,
        TrackingQuery,
    },
    views::{self, AgendaQuery, ReminderQuery},
    web,
};
use anyhow::Context;
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, FromRequest, Path, RawQuery, Request, State, rejection::JsonRejection,
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event as SseEvent, KeepAlive},
    },
    routing::{get, post},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    convert::Infallible,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, UnixListener},
    sync::watch,
};

#[derive(Clone)]
pub struct App {
    pub db: Db,
    pub config: Arc<Config>,
    pub access: access::Service,
    pub sync: sync::Handle,
    stopping: watch::Sender<bool>,
}

impl App {
    pub fn new(db: Db, config: Config) -> anyhow::Result<(Self, Option<sync::Worker>)> {
        config.validate()?;
        let config = Arc::new(config);
        let access = access::Service::new(db.clone(), config.clone())?;
        let (sync, worker) = sync::Handle::new(db.clone(), config.clone())?;
        let (stopping, _) = watch::channel(false);
        Ok((
            Self {
                db,
                config,
                access,
                sync,
                stopping,
            },
            worker,
        ))
    }
}

pub fn router(app: App) -> Router {
    let api = Router::new()
        .route("/v1/agenda", get(agenda))
        .route("/v1/free-slots", get(free_slots))
        .route("/v1/reminders/due", get(reminders))
        .route("/v1/events", get(list_events).post(add_event))
        .route("/v1/events/proposals", post(propose_event))
        .route("/v1/events/{id}", get(event).patch(edit_event))
        .route("/v1/events/{id}/{action}", post(event_action))
        .route("/v1/todos", get(list_todos).post(add_todo))
        .route("/v1/todos/proposals", post(propose_todo))
        .route("/v1/todos/{id}", get(todo).patch(edit_todo))
        .route("/v1/todos/{id}/{action}", post(todo_action))
        .route("/v1/goals", get(list_goals).post(add_goal))
        .route("/v1/goals/{id}", get(goal).patch(edit_goal))
        .route("/v1/goals/{id}/{action}", post(goal_action))
        .route("/v1/tracking", get(list_tracking).post(add_tracking))
        .route("/v1/tracking/sync", post(sync_tracking))
        .route("/v1/tracking/{id}", get(tracked_item).patch(edit_tracking))
        .route("/v1/tracking/{id}/updates", post(add_tracking_update))
        .route("/v1/tracking/{id}/{action}", post(tracking_action))
        .route("/v1/sync", get(changes).post(sync_now))
        .route("/v1/workdays", get(list_workdays))
        .route("/v1/sync/stream", get(change_stream))
        .route("/v1/recurrence/expand", post(recurrence_expand))
        .route("/v1/recurrence/itip", post(recurrence_itip))
        .route("/v1/caldav/accounts", get(caldav_list_accounts).post(caldav_add_account))
        .route("/v1/caldav/reconcile", post(caldav_reconcile))
        .route("/v1/caldav/conflicts", get(caldav_conflicts))
        .route("/v1/caldav/subscriptions", get(caldav_list_subscriptions).post(caldav_add_subscription))
        .route("/v1/caldav/subscriptions/{id}/poll", post(caldav_poll_subscription))
        .route("/v1/scheduler/plan", post(scheduler_plan))
        .route("/v1/scheduler/commit", post(scheduler_commit))
        .route("/v1/scheduler/what-if", post(scheduler_what_if))
        .route("/v1/scheduler/habits", get(scheduler_list_habits).post(scheduler_add_habit))
        .route("/v1/scheduler/habits/{id}", axum::routing::delete(scheduler_delete_habit))
        .route("/v1/bridge/briefing/morning", get(bridge_morning_briefing))
        .route("/v1/bridge/briefing/evening", get(bridge_evening_briefing))
        .route("/v1/bridge/watchdog", post(bridge_watchdog))
        .route("/v1/bridge/context", get(bridge_temporal_context))
        .route("/v1/bridge/hub/ingest", post(bridge_hub_ingest))
        .route("/v1/bridge/wakeups", get(bridge_list_wakeups))
        .route("/v1/bridge/wakeups/{id}/ack", post(bridge_ack_wakeup))
        .route("/v1/bridge/commands", post(bridge_execute_commands))
        .route("/v1/analytics", get(analytics_report))
        .route("/v1/nl/parse", post(nl_parse_only))
        .route("/v1/nl/quick-add", post(nl_quick_add))
        .route("/v1/booking/links", get(booking_list_links).post(booking_add_link))
        .route("/v1/booking/links/{id}", axum::routing::delete(booking_remove_link))
        .route("/v1/freebusy/group-find", post(freebusy_group_find))
        .route("/v1/freebusy/export", get(freebusy_export))
        .route(
            "/v1/import/ics",
            post(import_ics).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route_layer(middleware::from_fn_with_state(app.clone(), authenticate_api));
    let mcp = Router::new()
        .route("/mcp", post(mcp::request))
        .route_layer(middleware::from_fn_with_state(
            app.clone(),
            authenticate_bearer,
        ));
    Router::new()
        .merge(api)
        .merge(mcp)
        .route("/", get(index_page))
        .route("/cal.css", get(web::css))
        .route("/cal.js", get(web::javascript))
        .route("/cal-mark.svg", get(web::mark))
        .route("/cal-backdrop.jpg", get(web::backdrop))
        .route("/book/{slug}", get(public_booking_page))
        .route("/book/{slug}/slots", get(public_booking_slots))
        .route("/book/{slug}/reserve", post(public_booking_reserve))
        .route("/book/{slug}/cancel", post(public_booking_cancel))
        .route("/auth/login", get(auth_login))
        .route("/auth/callback", get(auth_callback))
        .route("/auth/session", get(auth_session))
        .route("/auth/logout", post(auth_logout))
        .route("/healthz", get(health))
        .route("/ics/{token}/calendar.ics", get(feed))
        .route("/webhooks/google-cal", post(webhook))
        .fallback(|| async { Error::NotFound("endpoint") })
        .with_state(app)
}

async fn authenticate_bearer(
    State(app): State<App>,
    mut req: Request,
    next: Next,
) -> Result<Response> {
    let actor = app.config.tokens.authenticate(req.headers())?;
    req.extensions_mut().insert(actor);
    Ok(next.run(req).await)
}

async fn authenticate_api(
    State(app): State<App>,
    mut req: Request,
    next: Next,
) -> Result<Response> {
    let actor = if req.headers().contains_key(header::AUTHORIZATION) {
        app.config.tokens.authenticate(req.headers())?
    } else {
        app.access
            .authenticate_request(req.method(), req.headers())
            .await?
    };
    req.extensions_mut().insert(actor);
    Ok(next.run(req).await)
}

async fn index_page(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    if app.access.is_oidc_enabled() && app.access.verify_session(&headers).await?.is_none() {
        let location = app.access.login_redirect_path(&headers);
        let mut response = Response::new(axum::body::Body::empty());
        *response.status_mut() = StatusCode::FOUND;
        response
            .headers_mut()
            .insert(header::LOCATION, axum::http::HeaderValue::from_static(location));
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
        return Ok(response);
    }
    Ok(web::page().await.into_response())
}

async fn auth_login(State(app): State<App>, RawQuery(raw): RawQuery) -> Result<Response> {
    let query: LoginQuery = query(raw)?;
    app.access.start_login(query)
}

async fn auth_callback(
    State(app): State<App>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response> {
    let query: CallbackQuery = query(raw)?;
    app.access.callback(&headers, query).await
}

async fn auth_session(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    app.access.session_status(&headers).await
}

async fn auth_logout(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    app.access.logout(&headers).await
}

pub struct Input<T>(pub T);

impl<S, T> FromRequest<S> for Input<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Error;

    async fn from_request(req: Request, state: &S) -> Result<Self> {
        Json::<T>::from_request(req, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|error: JsonRejection| Error::invalid(error.body_text()))
    }
}

fn query<T: DeserializeOwned>(raw: Option<String>) -> Result<T> {
    serde_urlencoded::from_str(raw.as_deref().unwrap_or("")).map_err(Error::invalid)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkdayQuery {
    from: Option<String>,
    to: Option<String>,
}

async fn list_workdays(
    State(app): State<App>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let query: WorkdayQuery = query(raw)?;
    let days = app
        .db
        .run(move |db| {
            db.read(|conn| crate::workdays::range(conn, query.from.as_deref(), query.to.as_deref()))
        })
        .await?;
    Ok(Json(json!({ "days": days })))
}

async fn agenda(State(app): State<App>, RawQuery(raw): RawQuery) -> Result<impl IntoResponse> {
    let query: AgendaQuery = query(raw)?;
    Ok(Json(
        app.db
            .run(move |db| views::agenda(db, query, &app.config.timezone))
            .await?,
    ))
}

async fn free_slots(State(app): State<App>, RawQuery(raw): RawQuery) -> Result<impl IntoResponse> {
    let query: views::FreeSlotsQuery = query(raw)?;
    Ok(Json(
        app.db
            .run(move |db| views::free_slots(db, query, &app.config.timezone))
            .await?,
    ))
}

async fn reminders(State(app): State<App>, RawQuery(raw): RawQuery) -> Result<impl IntoResponse> {
    let query: ReminderQuery = query(raw)?;
    let items = app
        .db
        .run(move |db| views::reminders(db, query, &app.config.timezone, db::now_ms()))
        .await?;
    Ok(Json(json!({"reminders": items})))
}

async fn list_events(State(app): State<App>, RawQuery(raw): RawQuery) -> Result<impl IntoResponse> {
    let query: EventQuery = query(raw)?;
    let data = app
        .db
        .run(move |db| match (query.from_ms, query.to_ms) {
            (Some(from), Some(to)) => Ok(json!({"events": events::range(db, &query, from, to)?})),
            (None, None) => db.read(|conn| Ok(json!({"events": events::list(conn, &query)?}))),
            _ => Err(Error::invalid(
                "from_ms and to_ms must be supplied together",
            )),
        })
        .await?;
    Ok(Json(data))
}

async fn event(State(app): State<App>, Path(id): Path<String>) -> Result<impl IntoResponse> {
    Ok(Json(
        app.db
            .run(move |db| db.read(|conn| events::Event::get(conn, &id)))
            .await?,
    ))
}

fn idempotency(headers: &HeaderMap) -> Result<Option<String>> {
    headers
        .get("idempotency-key")
        .map(|header| header.to_str().map(str::to_owned).map_err(Error::invalid))
        .transpose()
}

async fn add_event(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Input(input): Input<NewEvent>,
) -> Result<impl IntoResponse> {
    create_event(app, actor, headers, input, false).await
}

async fn propose_event(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Input(input): Input<NewEvent>,
) -> Result<impl IntoResponse> {
    create_event(app, actor, headers, input, true).await
}

async fn create_event(
    app: App,
    actor: Actor,
    headers: HeaderMap,
    mut input: NewEvent,
    proposal: bool,
) -> Result<impl IntoResponse> {
    input.external_id = input.external_id.or(idempotency(&headers)?);
    let event = app
        .db
        .run(move |db| events::create(db, input, actor, proposal, &app.config.timezone))
        .await?;
    app.sync.changed();
    Ok((StatusCode::CREATED, Json(event)))
}

async fn edit_event(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Input(input): Input<Edit>,
) -> Result<impl IntoResponse> {
    let key = idempotency(&headers)?;
    let event = app
        .db
        .run(move |db| events::edit(db, &id, input, actor, &app.config.timezone, key.as_deref()))
        .await?;
    app.sync.changed();
    Ok(Json(event))
}

async fn event_action(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path((id, action)): Path<(String, String)>,
    headers: HeaderMap,
    Input(input): Input<Action>,
) -> Result<impl IntoResponse> {
    let key = idempotency(&headers)?;
    let event = app
        .db
        .run(move |db| {
            events::action(
                db,
                &id,
                &action,
                input,
                actor,
                &app.config.timezone,
                key.as_deref(),
            )
        })
        .await?;
    app.sync.changed();
    Ok(Json(event))
}

async fn list_todos(State(app): State<App>, RawQuery(raw): RawQuery) -> Result<impl IntoResponse> {
    let query: TodoQuery = query(raw)?;
    let todos = app
        .db
        .run(move |db| db.read(|conn| todos::list(conn, &query)))
        .await?;
    Ok(Json(json!({"todos": todos})))
}

async fn todo(State(app): State<App>, Path(id): Path<String>) -> Result<impl IntoResponse> {
    Ok(Json(
        app.db
            .run(move |db| db.read(|conn| todos::Todo::get(conn, &id)))
            .await?,
    ))
}

async fn add_todo(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Input(input): Input<NewTodo>,
) -> Result<impl IntoResponse> {
    create_todo(app, actor, headers, input, false).await
}

async fn propose_todo(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Input(input): Input<NewTodo>,
) -> Result<impl IntoResponse> {
    create_todo(app, actor, headers, input, true).await
}

async fn create_todo(
    app: App,
    actor: Actor,
    headers: HeaderMap,
    mut input: NewTodo,
    proposal: bool,
) -> Result<impl IntoResponse> {
    input.external_id = input.external_id.or(idempotency(&headers)?);
    let todo = app
        .db
        .run(move |db| todos::create(db, input, actor, proposal, &app.config.google.task_lists))
        .await?;
    app.sync.changed();
    Ok((StatusCode::CREATED, Json(todo)))
}

async fn edit_todo(
    State(app): State<App>,
    Path(id): Path<String>,
    Input(input): Input<Edit>,
) -> Result<impl IntoResponse> {
    let todo = app
        .db
        .run(move |db| todos::edit(db, &id, input, &app.config.google.task_lists))
        .await?;
    app.sync.changed();
    Ok(Json(todo))
}

async fn todo_action(
    State(app): State<App>,
    Path((id, action)): Path<(String, String)>,
    Input(input): Input<Action>,
) -> Result<impl IntoResponse> {
    let todo = app
        .db
        .run(move |db| todos::action(db, &id, &action, input, &app.config.google.task_lists))
        .await?;
    app.sync.changed();
    Ok(Json(todo))
}

async fn list_goals(State(app): State<App>, RawQuery(raw): RawQuery) -> Result<impl IntoResponse> {
    let query: GoalQuery = query(raw)?;
    let goals = app
        .db
        .run(move |db| db.read(|conn| goals::list(conn, &query)))
        .await?;
    Ok(Json(json!({"goals": goals})))
}

async fn goal(State(app): State<App>, Path(id): Path<String>) -> Result<impl IntoResponse> {
    Ok(Json(
        app.db
            .run(move |db| db.read(|conn| goals::detail(conn, &id)))
            .await?,
    ))
}

async fn add_goal(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Input(mut input): Input<NewGoal>,
) -> Result<impl IntoResponse> {
    input.external_id = input.external_id.or(idempotency(&headers)?);
    let created = app
        .db
        .run(move |db| goals::create(db, input, actor))
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn edit_goal(
    State(app): State<App>,
    Path(id): Path<String>,
    Input(input): Input<Edit>,
) -> Result<impl IntoResponse> {
    let updated = app.db.run(move |db| goals::edit(db, &id, input)).await?;
    Ok(Json(updated))
}

async fn goal_action(
    State(app): State<App>,
    Path((id, action)): Path<(String, String)>,
    Input(input): Input<GoalAction>,
) -> Result<impl IntoResponse> {
    let updated = app
        .db
        .run(move |db| goals::action(db, &id, &action, input))
        .await?;
    Ok(Json(updated))
}

async fn list_tracking(
    State(app): State<App>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let query: TrackingQuery = query(raw)?;
    let items = app
        .db
        .run(move |db| db.read(|conn| tracking::list(conn, &query)))
        .await?;
    Ok(Json(json!({"items": items})))
}

async fn tracked_item(
    State(app): State<App>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let query: DetailQuery = query(raw)?;
    Ok(Json(
        app.db
            .run(move |db| db.read(|conn| tracking::detail(conn, &id, query)))
            .await?,
    ))
}

async fn add_tracking(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Input(mut input): Input<NewTrackedItem>,
) -> Result<impl IntoResponse> {
    input.external_id = input.external_id.or(idempotency(&headers)?);
    let created = app
        .db
        .run(move |db| tracking::create(db, input, actor))
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn edit_tracking(
    State(app): State<App>,
    Path(id): Path<String>,
    Input(input): Input<Edit>,
) -> Result<impl IntoResponse> {
    let updated = app.db.run(move |db| tracking::edit(db, &id, input)).await?;
    Ok(Json(updated))
}

async fn add_tracking_update(
    State(app): State<App>,
    Path(id): Path<String>,
    Input(input): Input<NewTrackedUpdate>,
) -> Result<impl IntoResponse> {
    let (item, update, created) = app
        .db
        .run(move |db| tracking::append_update(db, &id, input))
        .await?;
    let code = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        code,
        Json(json!({
            "item": item,
            "update": update,
            "deduplicated": !created,
        })),
    ))
}

async fn tracking_action(
    State(app): State<App>,
    Path((id, action)): Path<(String, String)>,
    Input(input): Input<TrackingAction>,
) -> Result<impl IntoResponse> {
    let updated = app
        .db
        .run(move |db| tracking::action(db, &id, &action, input))
        .await?;
    Ok(Json(updated))
}

async fn sync_tracking(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Input(input): Input<SyncTrackedRequest>,
) -> Result<impl IntoResponse> {
    let result = app
        .db
        .run(move |db| tracking::sync_from_agent(db, input, actor))
        .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangesQuery {
    updated_since_ms: i64,
}

async fn changes(State(app): State<App>, RawQuery(raw): RawQuery) -> Result<impl IntoResponse> {
    let query: ChangesQuery = query(raw)?;
    Ok(Json(
        app.db
            .run(move |db| views::changes(db, query.updated_since_ms))
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StreamQuery {
    updated_since_ms: Option<i64>,
}

async fn change_stream(
    State(app): State<App>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<impl IntoResponse> {
    let query: StreamQuery = query(raw)?;
    let last_id = headers
        .get("last-event-id")
        .map(|header| {
            header
                .to_str()
                .map_err(Error::invalid)?
                .parse::<i64>()
                .map_err(Error::invalid)
        })
        .transpose()?;
    let cursor = last_id.or(query.updated_since_ms);
    if cursor.is_some_and(|value| value < 0) {
        return Err(Error::invalid("event cursor must be nonnegative"));
    }
    let stream = futures_util::stream::unfold(
        (app.db.subscribe(), app.stopping.subscribe(), cursor),
        |(mut changes, mut stopping, last)| async move {
            loop {
                if *stopping.borrow() {
                    return None;
                }
                let cursor = *changes.borrow_and_update();
                if Some(cursor) != last {
                    let event = SseEvent::default()
                        .event("change")
                        .id(cursor.to_string())
                        .data(json!({"cursor_ms": cursor}).to_string());
                    return Some((
                        Ok::<_, Infallible>(event),
                        (changes, stopping, Some(cursor)),
                    ));
                }
                tokio::select! {
                    result = changes.changed() => result.ok()?,
                    result = stopping.changed() => result.ok()?,
                }
            }
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn sync_now(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
) -> Result<impl IntoResponse> {
    actor.human()?;
    app.sync.now(&app.db).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"queued":true}))))
}

async fn health(State(app): State<App>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let health = app.sync.health(&app.db).await?;
    let google_state = health.state();
    let authed = app.config.tokens.authenticate(&headers).is_ok()
        || app.access.verify_session(&headers).await?.is_some();
    let google = if authed {
        let mut value =
            serde_json::to_value(health).map_err(|error| Error::Internal(error.into()))?;
        value["status"] = json!(google_state);
        value
    } else {
        json!({"status":google_state, "enabled":health.enabled})
    };
    Ok(Json(json!({"status":"ok","google":google})))
}

async fn webhook(State(app): State<App>, headers: HeaderMap) -> Result<StatusCode> {
    app.sync.webhook(&app.db, &headers).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportQuery {
    source: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportJson {
    source: Option<String>,
    ics: String,
}

async fn import_ics(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<impl IntoResponse> {
    actor.human()?;
    let query: ImportQuery = query(raw)?;
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|mime| mime.to_str().ok())
        .is_some_and(|mime| mime.split(';').next() == Some("application/json"));
    let input = if is_json {
        serde_json::from_slice::<ImportJson>(&bytes).map_err(Error::invalid)?
    } else {
        ImportJson {
            source: None,
            ics: String::from_utf8(bytes.to_vec()).map_err(Error::invalid)?,
        }
    };
    let source = query
        .source
        .or(input.source)
        .unwrap_or_else(|| "school_ics".into());
    let result = app
        .db
        .run(move |db| ics::import(db, &input.ics, &source, &app.config.timezone))
        .await?;
    app.sync.changed();
    Ok(Json(result))
}

async fn feed(State(app): State<App>, Path(token): Path<String>) -> Result<impl IntoResponse> {
    app.config.tokens.feed(&token)?;
    let calendar = app.db.run(ics::export).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/calendar; charset=utf-8"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        calendar,
    ))
}

async fn recurrence_expand(
    State(app): State<App>,
    Input(input): Input<crate::recurrence::ExpandRequest>,
) -> Result<impl IntoResponse> {
    let report = app
        .db
        .run(move |db| crate::recurrence::handle_expand(db, input, &app.config.timezone))
        .await?;
    Ok(Json(report))
}

async fn recurrence_itip(
    State(app): State<App>,
    Input(input): Input<crate::recurrence::ItipBatchRequest>,
) -> Result<impl IntoResponse> {
    Ok(Json(crate::recurrence::handle_itip_batch(
        input,
        &app.config.timezone,
    )?))
}

async fn caldav_list_accounts(State(app): State<App>) -> Result<impl IntoResponse> {
    let accounts = app.db.run(crate::caldav_sync::list_accounts).await?;
    Ok(Json(json!({ "accounts": accounts })))
}

async fn caldav_add_account(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Input(input): Input<crate::caldav_sync::NewCalDavAccount>,
) -> Result<impl IntoResponse> {
    actor.human()?;
    let created = app
        .db
        .run(move |db| crate::caldav_sync::create_account(db, input))
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn caldav_reconcile(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Input(input): Input<crate::caldav_sync::ReconcileCollectionRequest>,
) -> Result<impl IntoResponse> {
    actor.human()?;
    let resp = app
        .db
        .run(move |db| crate::caldav_sync::handle_reconcile_payload(db, input, &app.config.timezone))
        .await?;
    app.sync.changed();
    Ok(Json(resp))
}

async fn caldav_conflicts(State(app): State<App>) -> Result<impl IntoResponse> {
    let conflicts = app
        .db
        .run(|db| crate::caldav_sync::list_conflicts(db, 100))
        .await?;
    Ok(Json(json!({ "conflicts": conflicts })))
}

async fn caldav_list_subscriptions(State(app): State<App>) -> Result<impl IntoResponse> {
    let subs = app.db.run(crate::caldav_sync::list_subscriptions).await?;
    Ok(Json(json!({ "subscriptions": subs })))
}

async fn caldav_add_subscription(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Input(input): Input<crate::caldav_sync::NewIcalSubscription>,
) -> Result<impl IntoResponse> {
    actor.human()?;
    let sub = app
        .db
        .run(move |db| crate::caldav_sync::register_subscription(db, input))
        .await?;
    Ok((StatusCode::CREATED, Json(sub)))
}

async fn caldav_poll_subscription(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    actor.human()?;
    let outcome =
        crate::caldav_sync::poll_subscription_http(&app.db, &id, &app.config.timezone).await?;
    app.sync.changed();
    Ok(Json(outcome))
}

async fn scheduler_plan(
    State(app): State<App>,
    Input(input): Input<crate::auto_scheduler::PlanScheduleRequest>,
) -> Result<impl IntoResponse> {
    let plan = app
        .db
        .run(move |db| crate::auto_scheduler::build_plan_from_db(db, input, &app.config.timezone))
        .await?;
    Ok(Json(plan))
}

async fn scheduler_commit(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Input(input): Input<crate::auto_scheduler::CommitScheduleRequest>,
) -> Result<impl IntoResponse> {
    let (plan, committed) = app
        .db
        .run(move |db| {
            crate::auto_scheduler::build_and_commit_from_db(db, input, actor, &app.config.timezone)
        })
        .await?;
    app.sync.changed();
    Ok((
        StatusCode::CREATED,
        Json(json!({ "plan": plan, "committed": committed })),
    ))
}

async fn scheduler_what_if(
    State(app): State<App>,
    Input(input): Input<crate::auto_scheduler::WhatIfRequest>,
) -> Result<impl IntoResponse> {
    let report = app
        .db
        .run(move |db| crate::auto_scheduler::run_what_if_from_db(db, input, &app.config.timezone))
        .await?;
    Ok(Json(report))
}

async fn scheduler_list_habits(State(app): State<App>) -> Result<impl IntoResponse> {
    let habits = app
        .db
        .run(|db| crate::auto_scheduler::list_habits(db, false))
        .await?;
    Ok(Json(json!({ "habits": habits })))
}

async fn scheduler_add_habit(
    State(app): State<App>,
    Input(input): Input<crate::auto_scheduler::NewHabitRequest>,
) -> Result<impl IntoResponse> {
    let habit = app
        .db
        .run(move |db| crate::auto_scheduler::create_habit(db, input))
        .await?;
    Ok((StatusCode::CREATED, Json(habit)))
}

async fn scheduler_delete_habit(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    app.db
        .run(move |db| crate::auto_scheduler::delete_habit(db, &id))
        .await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn bridge_morning_briefing(
    State(app): State<App>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let q: crate::agent_bridge::BriefingQuery = query(raw)?;
    let briefing = app
        .db
        .run(move |db| {
            crate::agent_bridge::generate_briefing(
                db,
                crate::agent_bridge::BriefingEdition::Morning,
                q,
                &app.config.timezone,
                db::now_ms(),
            )
        })
        .await?;
    Ok(Json(briefing))
}

async fn bridge_evening_briefing(
    State(app): State<App>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let q: crate::agent_bridge::BriefingQuery = query(raw)?;
    let briefing = app
        .db
        .run(move |db| {
            crate::agent_bridge::generate_briefing(
                db,
                crate::agent_bridge::BriefingEdition::Evening,
                q,
                &app.config.timezone,
                db::now_ms(),
            )
        })
        .await?;
    Ok(Json(briefing))
}

async fn bridge_watchdog(
    State(app): State<App>,
    Input(input): Input<crate::agent_bridge::WatchdogScanOptions>,
) -> Result<impl IntoResponse> {
    let report = app
        .db
        .run(move |db| crate::agent_bridge::run_watchdog_scan(db, input, &app.config.timezone))
        .await?;
    Ok(Json(report))
}

async fn bridge_temporal_context(
    State(app): State<App>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let q: crate::agent_bridge::TemporalContextQuery = query(raw)?;
    let ctx = app
        .db
        .run(move |db| {
            crate::agent_bridge::build_temporal_prompt_context(db, q, &app.config.timezone)
        })
        .await?;
    Ok(Json(ctx))
}

async fn bridge_hub_ingest(
    State(app): State<App>,
    Input(input): Input<crate::agent_bridge::HubBatchIngestRequest>,
) -> Result<impl IntoResponse> {
    let report = app
        .db
        .run(move |db| {
            crate::agent_bridge::ingest_hub_events_batch(
                db,
                &input.consumer_key,
                &input.events,
                &app.config.timezone,
                &app.config.google.task_lists,
            )
        })
        .await?;
    app.sync.changed();
    Ok(Json(report))
}

async fn bridge_list_wakeups(
    State(app): State<App>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let q: crate::agent_bridge::WakeupListQuery = query(raw)?;
    let payload = app
        .db
        .run(move |db| {
            let items = crate::agent_bridge::list_due_wakeups(
                db,
                db::now_ms(),
                q.limit.unwrap_or(50),
            )?;
            let stats = crate::agent_bridge::outbox_stats(db)?;
            Ok(json!({ "wakeups": items, "stats": stats }))
        })
        .await?;
    Ok(Json(payload))
}

async fn bridge_ack_wakeup(
    State(app): State<App>,
    Path(id): Path<String>,
    Input(body): Input<crate::agent_bridge::WakeupAckBody>,
) -> Result<impl IntoResponse> {
    let updated = app
        .db
        .run(move |db| match body.snooze_mins {
            Some(mins) => crate::agent_bridge::snooze_wakeup(db, &id, mins),
            None => crate::agent_bridge::ack_wakeup(db, &id),
        })
        .await?;
    Ok(Json(updated))
}

async fn bridge_execute_commands(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Input(input): Input<crate::agent_bridge::AgentCommandBatchRequest>,
) -> Result<impl IntoResponse> {
    let resp = app
        .db
        .run(move |db| {
            crate::agent_bridge::execute_agent_command_batch(
                db,
                input,
                actor,
                &app.config.timezone,
                &app.config.google.task_lists,
            )
        })
        .await?;
    app.sync.changed();
    Ok(Json(resp))
}

async fn analytics_report(
    State(app): State<App>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let q: crate::analytics_booking::AnalyticsQuery = query(raw)?;
    let report = app
        .db
        .run(move |db| crate::analytics_booking::compute_time_analytics(db, q, &app.config.timezone))
        .await?;
    Ok(Json(report))
}

async fn nl_parse_only(
    State(app): State<App>,
    Input(input): Input<crate::analytics_booking::NlParseRequest>,
) -> Result<impl IntoResponse> {
    let tz = input
        .timezone
        .as_deref()
        .unwrap_or(&app.config.timezone);
    let now_ms = input.reference_now_ms.unwrap_or_else(db::now_ms);
    let parsed = crate::analytics_booking::parse_natural_language(&input.input, tz, now_ms)?;
    Ok(Json(parsed))
}

async fn nl_quick_add(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Input(mut input): Input<crate::analytics_booking::NlQuickAddRequest>,
) -> Result<impl IntoResponse> {
    if actor == Actor::Agent {
        input.as_proposal = true;
    }
    let resp = app
        .db
        .run(move |db| {
            crate::analytics_booking::quick_add_natural_language(
                db,
                input,
                actor,
                &app.config.timezone,
                &app.config.google.task_lists,
            )
        })
        .await?;
    app.sync.changed();
    Ok((StatusCode::CREATED, Json(resp)))
}

async fn booking_list_links(State(app): State<App>) -> Result<impl IntoResponse> {
    let links = app
        .db
        .run(crate::analytics_booking::list_booking_links)
        .await?;
    Ok(Json(json!({ "links": links })))
}

async fn booking_add_link(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Input(input): Input<crate::analytics_booking::NewBookingLink>,
) -> Result<impl IntoResponse> {
    actor.human()?;
    let link = app
        .db
        .run(move |db| crate::analytics_booking::create_booking_link(db, input))
        .await?;
    Ok((StatusCode::CREATED, Json(link)))
}

async fn booking_remove_link(
    State(app): State<App>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    actor.human()?;
    app.db
        .run(move |db| crate::analytics_booking::delete_booking_link(db, &id))
        .await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn freebusy_group_find(
    State(app): State<App>,
    Input(input): Input<crate::analytics_booking::GroupMeetingQuery>,
) -> Result<impl IntoResponse> {
    let rep = app
        .db
        .run(move |db| {
            crate::analytics_booking::find_group_meeting_slots(db, input, &app.config.timezone)
        })
        .await?;
    Ok(Json(rep))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FreeBusyExportQuery {
    from_ms: i64,
    to_ms: i64,
    organizer_email: Option<String>,
}

async fn freebusy_export(
    State(app): State<App>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let q: FreeBusyExportQuery = query(raw)?;
    let ics_body = app
        .db
        .run(move |db| {
            crate::analytics_booking::export_host_vfreebusy_ics(
                db,
                q.from_ms,
                q.to_ms,
                q.organizer_email.as_deref(),
            )
        })
        .await?;
    Ok((
        [(header::CONTENT_TYPE, "text/calendar; charset=utf-8")],
        ics_body,
    ))
}

async fn public_booking_page(
    State(app): State<App>,
    Path(slug): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let q: crate::analytics_booking::PublicSlotsQuery = query(raw)?;
    let manifest = app
        .db
        .run(move |db| {
            crate::analytics_booking::compute_bookable_slots(
                db,
                &slug,
                q,
                &app.config.timezone,
                db::now_ms(),
            )
        })
        .await?;
    let html = crate::analytics_booking::render_public_booking_html(&manifest);
    Ok((
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    ))
}

async fn public_booking_slots(
    State(app): State<App>,
    Path(slug): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<impl IntoResponse> {
    let q: crate::analytics_booking::PublicSlotsQuery = query(raw)?;
    let manifest = app
        .db
        .run(move |db| {
            crate::analytics_booking::compute_bookable_slots(
                db,
                &slug,
                q,
                &app.config.timezone,
                db::now_ms(),
            )
        })
        .await?;
    Ok(Json(manifest))
}

async fn public_booking_reserve(
    State(app): State<App>,
    Path(slug): Path<String>,
    Input(input): Input<crate::analytics_booking::ReserveSlotRequest>,
) -> Result<impl IntoResponse> {
    let confirmation = app
        .db
        .run(move |db| {
            crate::analytics_booking::reserve_public_slot(
                db,
                &slug,
                input,
                &app.config.timezone,
                db::now_ms(),
            )
        })
        .await?;
    app.sync.changed();
    Ok((StatusCode::CREATED, Json(confirmation)))
}

async fn public_booking_cancel(
    State(app): State<App>,
    Path(slug): Path<String>,
    Input(input): Input<crate::analytics_booking::CancelBookingRequest>,
) -> Result<impl IntoResponse> {
    app.db
        .run(move |db| crate::analytics_booking::cancel_public_booking(db, &slug, input))
        .await?;
    app.sync.changed();
    Ok(Json(json!({ "cancelled": true })))
}

struct SocketGuard {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path).is_ok_and(|meta| {
            meta.file_type().is_socket() && meta.dev() == self.device && meta.ino() == self.inode
        }) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub async fn serve(config: Config) -> anyhow::Result<()> {
    let listen = config
        .listen
        .context("listen address must be explicitly set in cal.toml for `serve`")?;
    for path in [&config.database, &config.socket] {
        if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
    }
    let mut lock_path = config.database.as_os_str().to_owned();
    lock_path.push(".daemon.lock");
    let lock = db::lock_file(&PathBuf::from(lock_path))?;
    lock.try_lock()
        .context("another aumn-cal daemon uses this database")?;
    let tcp = TcpListener::bind(listen)
        .await
        .context("bind HTTP listener")?;
    let socket = config.socket.clone();
    match std::fs::symlink_metadata(&socket) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            match std::os::unix::net::UnixStream::connect(&socket) {
                Ok(_) => anyhow::bail!("Unix socket is already serving {}", socket.display()),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(&socket)?
                }
                Err(error) => return Err(error).context("probe existing Unix socket"),
            }
        }
        Ok(_) => anyhow::bail!("Unix socket path is occupied by a different file"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect Unix socket"),
    }
    let uds = UnixListener::bind(&socket).context("bind Unix listener")?;
    let sock_meta = std::fs::symlink_metadata(&socket).context("stat bound Unix socket")?;
    let _socket = SocketGuard {
        path: socket.clone(),
        device: sock_meta.dev(),
        inode: sock_meta.ino(),
    };
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660))?;

    let db = Db::open(&config.database)?;
    let (app, worker) = App::new(db, config)?;
    let (app_db, app_config) = (app.db.clone(), app.config.clone());
    let stop = app.stopping.clone();
    let mut service1 = stop.subscribe();
    let mut service2 = stop.subscribe();
    let router = router(app);
    let worker = worker.map(sync::Worker::spawn);
    let workdays = crate::workdays::spawn(
        app_db,
        app_config.workdays.clone(),
        app_config.timezone.clone(),
    )?;
    tracing::info!(listen=%tcp.local_addr()?, socket=%socket.display(), "aumn-cal listening");
    let signal = tokio::spawn(async move {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
        stop.send_replace(true);
        Ok::<_, std::io::Error>(())
    });
    let result = tokio::try_join!(
        axum::serve(tcp, router.clone()).with_graceful_shutdown(async move {
            let _ = service1.wait_for(|stop| *stop).await;
        }),
        axum::serve(uds, router).with_graceful_shutdown(async move {
            let _ = service2.wait_for(|stop| *stop).await;
        }),
    );
    signal.abort();
    if let Some(worker) = worker {
        worker.abort();
    }
    if let Some(workdays) = workdays {
        workdays.abort();
    }
    result?;
    Ok(())
}
