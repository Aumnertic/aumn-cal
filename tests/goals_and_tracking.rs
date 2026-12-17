use aumn_cal::{
    auth::Tokens,
    config::Config,
    db::Db,
    server::{self, App},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use std::{
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tower::ServiceExt;

fn options() -> Config {
    Config {
        tokens: Tokens {
            human: Some("human-test".into()),
            agent: Some("agent-test".into()),
            ics: Some("feed-test".into()),
        },
        mcp_origins: vec!["https://cal.example.test".into()],
        ..Config::default()
    }
}

fn server() -> (Db, Router) {
    let db = Db::open(":memory:".as_ref()).unwrap();
    let (app, worker) = App::new(db.clone(), options()).unwrap();
    assert!(worker.is_none());
    (db, server::router(app))
}

async fn send_keyed(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    input: Value,
    key: Option<&str>,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    if let Some(key) = key {
        builder = builder.header("idempotency-key", key);
    }
    let request = builder.body(Body::from(input.to_string())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    (
        response.status(),
        to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
}

async fn json_at(
    app: &Router,
    method: &str,
    path: &str,
    token: &str,
    data: Value,
    status: u16,
) -> Value {
    let (got, reply) = send_keyed(app, method, path, token, data, None).await;
    assert_eq!(
        got.as_u16(),
        status,
        "{method} {path}: {}",
        String::from_utf8_lossy(&reply)
    );
    serde_json::from_slice(&reply).unwrap()
}

fn outbox_kinds(db: &Db) -> Vec<String> {
    db.read(|conn| {
        Ok(conn
            .prepare("SELECT local_kind FROM sync_outbox ORDER BY id")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

#[tokio::test]
async fn goals_milestones_and_cross_entity_progress_rollups() {
    let (db, app) = server();

    // 1. Create a goal with two milestones (0/2 done -> 0%) and verify idempotency key replay.
    let payload = json!({
        "title": "美赛冲刺与论文定稿",
        "summary": "完成建模模板、两轮模拟赛与最终排版清单",
        "category": "contest",
        "horizon": "quarter",
        "target_date": "2027-02-10",
        "priority": 3,
        "milestones": [
            {"id": "ms_1", "title": "完成第一轮模拟赛", "done": false, "target_date": "2027-01-15"},
            {"title": "LaTeX 模板验收", "done": false}
        ]
    });
    let (st1, b1) = send_keyed(
        &app,
        "POST",
        "/v1/goals",
        "human-test",
        payload.clone(),
        Some("goal-idem-1"),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED);
    let goal: Value = serde_json::from_slice(&b1).unwrap();
    let gid = goal["id"].as_str().unwrap();
    assert_eq!(goal["stats"]["milestones_total"], 2);
    assert_eq!(goal["stats"]["milestones_done"], 0);
    assert_eq!(goal["stats"]["computed_progress_pct"], 0);
    assert!(!goal["milestones"][1]["id"].as_str().unwrap().is_empty());

    let (st2, b2) = send_keyed(
        &app,
        "POST",
        "/v1/goals",
        "human-test",
        payload,
        Some("goal-idem-1"),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED);
    let replay: Value = serde_json::from_slice(&b2).unwrap();
    assert_eq!(replay["id"], gid);

    // 2. Toggle milestone 1 -> 50%; verify optimistic lock conflict (409) and unknown milestone (404).
    let toggled = json_at(
        &app,
        "POST",
        &format!("/v1/goals/{gid}/toggle_milestone"),
        "human-test",
        json!({"version": 1, "milestone_id": "ms_1"}),
        200,
    )
    .await;
    assert_eq!(toggled["version"], 2);
    assert_eq!(toggled["stats"]["milestones_done"], 1);
    assert_eq!(toggled["stats"]["computed_progress_pct"], 50);

    let conflict = json_at(
        &app,
        "POST",
        &format!("/v1/goals/{gid}/toggle_milestone"),
        "human-test",
        json!({"version": 1, "milestone_id": "ms_1"}),
        409,
    )
    .await;
    assert_eq!(conflict["error"]["current_version"], 2);

    json_at(
        &app,
        "POST",
        &format!("/v1/goals/{gid}/toggle_milestone"),
        "human-test",
        json!({"version": 2, "milestone_id": "ms_nonexistent"}),
        404,
    )
    .await;

    // 3. Link a todo + tracked item to this goal -> total items = 2 milestones + 1 todo + 1 track = 4 (1/4 = 25%).
    let todo = json_at(
        &app,
        "POST",
        "/v1/todos",
        "human-test",
        json!({"title": "整理历年 O 奖论文库", "goal_id": gid, "priority": 3}),
        201,
    )
    .await;
    let tid = todo["id"].as_str().unwrap();

    let trk = json_at(
        &app,
        "POST",
        "/v1/tracking",
        "human-test",
        json!({
            "title": "美赛报名缴费通道开放跟进",
            "goal_id": gid,
            "todo_id": tid,
            "current_state": "学院通知下周一开放缴费"
        }),
        201,
    )
    .await;
    let trk_id = trk["id"].as_str().unwrap();

    let detail = json_at(&app, "GET", &format!("/v1/goals/{gid}"), "human-test", Value::Null, 200).await;
    assert_eq!(detail["todos"].as_array().unwrap().len(), 1);
    assert_eq!(detail["tracked_items"].as_array().unwrap().len(), 1);
    assert_eq!(detail["stats"]["todos_total"], 1);
    assert_eq!(detail["stats"]["tracking_total"], 1);
    assert_eq!(detail["stats"]["computed_progress_pct"], 25);

    // 4. Complete todo & tracked item -> 3/4 = 75%!
    let sync_before = json_at(&app, "GET", "/v1/sync?updated_since_ms=0", "human-test", Value::Null, 200).await;
    let cursor_before = sync_before["cursor_ms"].as_i64().unwrap();

    json_at(
        &app,
        "POST",
        &format!("/v1/todos/{tid}/complete"),
        "human-test",
        json!({"version": 1}),
        200,
    )
    .await;
    json_at(
        &app,
        "POST",
        &format!("/v1/tracking/{trk_id}/complete"),
        "human-test",
        json!({"version": 1, "reason": "已完成报名缴费"}),
        200,
    )
    .await;

    let detail_after = json_at(&app, "GET", &format!("/v1/goals/{gid}"), "human-test", Value::Null, 200).await;
    assert_eq!(detail_after["stats"]["todos_done"], 1);
    assert_eq!(detail_after["stats"]["tracking_completed"], 1);
    assert_eq!(detail_after["stats"]["computed_progress_pct"], 75);

    // Incremental /v1/sync must include the touched Goal with updated 75% stats without bumping goal.version!
    let delta = json_at(
        &app,
        "GET",
        &format!("/v1/sync?updated_since_ms={cursor_before}"),
        "human-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(delta["goals"][0]["id"], gid);
    assert_eq!(delta["goals"][0]["version"], 2);
    assert_eq!(delta["goals"][0]["stats"]["computed_progress_pct"], 75);

    // 5. Pause -> Complete -> Archive -> Reopen lifecycle & verify sync_outbox NEVER contains 'goal' or 'tracking'.
    let paused = json_at(
        &app,
        "POST",
        &format!("/v1/goals/{gid}/pause"),
        "human-test",
        json!({"version": 2, "reason": "期末周暂缓"}),
        200,
    )
    .await;
    assert_eq!(paused["status"], "paused");
    assert_eq!(paused["status_reason"], "期末周暂缓");
    let completed = json_at(
        &app,
        "POST",
        &format!("/v1/goals/{gid}/complete"),
        "human-test",
        json!({"version": 3}),
        200,
    )
    .await;
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["status_reason"], Value::Null);
    assert_eq!(completed["stats"]["computed_progress_pct"], 100);

    let kinds = outbox_kinds(&db);
    assert!(kinds.iter().all(|k| k == "todo" || k == "event"), "unexpected outbox kinds: {kinds:?}");
}

#[tokio::test]
async fn tracking_timeline_backfill_dedup_pagination_and_agent_sync() {
    let (_db, app) = server();

    let t0 = 1_796_800_000_000i64;
    let created = json_at(
        &app,
        "POST",
        "/v1/tracking",
        "human-test",
        json!({
            "id": "trk_paper_review",
            "title": "论文审稿状态追踪",
            "background": "投递至系统会议，关注 rebuttal 窗口",
            "current_state": "Under Review",
            "effective_at_ms": t0,
            "refs": ["GOAL.md", "memory/papers.md"]
        }),
        201,
    )
    .await;
    assert_eq!(created["id"], "trk_paper_review");
    assert_eq!(created["update_count"], 1);

    // Append a newer update (t0 + 120s) -> becomes current_state.
    let newer = json_at(
        &app,
        "POST",
        "/v1/tracking/trk_paper_review/updates",
        "human-test",
        json!({
            "title": "收到审稿意见",
            "current_state": "Rebuttal 阶段开放，周五截止",
            "description": "三位审稿人评分均偏正向",
            "effective_at_ms": t0 + 120_000,
            "source_kind": "inbox",
            "source_event_id": "mail_88",
            "source_ref": "HotCRP 邮件通知"
        }),
        201,
    )
    .await;
    assert_eq!(newer["deduplicated"], false);
    assert_eq!(newer["item"]["current_state"], "Rebuttal 阶段开放，周五截止");

    // Duplicate (source_kind, source_event_id) returns 200 deduplicated=true without bumping version!
    let dup = json_at(
        &app,
        "POST",
        "/v1/tracking/trk_paper_review/updates",
        "human-test",
        json!({
            "title": "重复投递",
            "current_state": "不应覆盖",
            "effective_at_ms": t0 + 999_000,
            "source_kind": "inbox",
            "source_event_id": "mail_88"
        }),
        200,
    )
    .await;
    assert_eq!(dup["deduplicated"], true);
    assert_eq!(dup["item"]["update_count"], 2);
    assert_eq!(dup["item"]["current_state"], "Rebuttal 阶段开放，周五截止");

    // Out-of-order historical backfill (t0 - 60s) must NOT regress current_state!
    let backfill = json_at(
        &app,
        "POST",
        "/v1/tracking/trk_paper_review/updates",
        "human-test",
        json!({
            "title": "投稿确认回执",
            "current_state": "已完成 PDF 提交",
            "effective_at_ms": t0 - 60_000,
            "source_kind": "inbox",
            "source_event_id": "mail_12"
        }),
        201,
    )
    .await;
    assert_eq!(backfill["item"]["current_state"], "Rebuttal 阶段开放，周五截止");
    assert_eq!(backfill["item"]["update_count"], 3);

    // Cursor pagination (limit=2 -> page 1 has 2 items + next_cursor; page 2 has the backfilled oldest entry).
    let page1 = json_at(
        &app,
        "GET",
        "/v1/tracking/trk_paper_review?limit=2",
        "human-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(page1["updates"].as_array().unwrap().len(), 2);
    assert_eq!(page1["has_more"], true);
    assert_eq!(page1["updates"][0]["title"], "收到审稿意见");
    let cursor = page1["next_cursor"].as_str().unwrap();

    let page2 = json_at(
        &app,
        "GET",
        &format!("/v1/tracking/trk_paper_review?limit=2&cursor={cursor}"),
        "human-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(page2["updates"].as_array().unwrap().len(), 1);
    assert_eq!(page2["has_more"], false);
    assert_eq!(page2["updates"][0]["title"], "投稿确认回执");

    // Closing blocks new updates until reopened.
    let closed = json_at(
        &app,
        "POST",
        "/v1/tracking/trk_paper_review/complete",
        "human-test",
        json!({"version": backfill["item"]["version"], "reason": "录用通知已出"}),
        200,
    )
    .await;
    assert_eq!(closed["status"], "completed");
    json_at(
        &app,
        "POST",
        "/v1/tracking/trk_paper_review/updates",
        "human-test",
        json!({"current_state": "不应写入已结项"}),
        409,
    )
    .await;

    // Agent mirror endpoint (`/v1/tracking/sync`): tolerates missing FKs, preserves local Goal linkage, and prevents stale clobber.
    let goal = json_at(
        &app,
        "POST",
        "/v1/goals",
        "human-test",
        json!({"title": "服务器稳定性治理", "category": "infra"}),
        201,
    )
    .await;
    let gid = goal["id"].as_str().unwrap();

    let synced1 = json_at(
        &app,
        "POST",
        "/v1/tracking/sync",
        "agent-test",
        json!({
            "item": {
                "item_id": "trk_agent_mirror_1",
                "title": "东京机账单核查",
                "background": "核查流量费用异常",
                "current_state": "等待账单出账",
                "status": "active",
                "cal_event_id": "missing_event_id",
                "cal_todo_id": "missing_todo_id",
                "created_at_ms": t0,
                "updated_at_ms": t0 + 1_000
            },
            "updates": [
                {
                    "update_id": "upd_agent_1",
                    "seq": 1,
                    "title": "初始状态",
                    "current_state": "等待账单出账",
                    "effective_at_ms": t0
                }
            ]
        }),
        200,
    )
    .await;
    assert_eq!(synced1["changed"], true);
    assert_eq!(synced1["item"]["event_id"], Value::Null);
    assert_eq!(synced1["item"]["todo_id"], Value::Null);

    // Re-sending identical sync payload is a pure no-op (`changed: false`).
    let synced_noop = json_at(
        &app,
        "POST",
        "/v1/tracking/sync",
        "agent-test",
        json!({
            "item": {
                "item_id": "trk_agent_mirror_1",
                "title": "东京机账单核查",
                "background": "核查流量费用异常",
                "current_state": "等待账单出账",
                "status": "active",
                "updated_at_ms": t0 + 1_000
            },
            "updates": [
                {
                    "update_id": "upd_agent_1",
                    "seq": 1,
                    "title": "初始状态",
                    "current_state": "等待账单出账",
                    "effective_at_ms": t0
                }
            ]
        }),
        200,
    )
    .await;
    assert_eq!(synced_noop["changed"], false);

    // User links `trk_agent_mirror_1` to `goal` in the Web UI (`PATCH`).
    let patched = json_at(
        &app,
        "PATCH",
        "/v1/tracking/trk_agent_mirror_1",
        "human-test",
        json!({"version": synced1["item"]["version"], "goal_id": gid}),
        200,
    )
    .await;
    assert_eq!(patched["goal_id"], gid);

    // Agent later pushes a new timeline update without knowing `goal_id`: `goal_id` is preserved and update merges!
    let future_ts = aumn_cal::db::now_ms() + 60_000;
    let synced2 = json_at(
        &app,
        "POST",
        "/v1/tracking/sync",
        "agent-test",
        json!({
            "item": {
                "item_id": "trk_agent_mirror_1",
                "title": "东京机账单核查",
                "background": "核查流量费用异常",
                "current_state": "账单正常，无需操作",
                "status": "active",
                "refs": ["memory/infra.md"],
                "updated_at_ms": future_ts
            },
            "updates": [
                {
                    "update_id": "upd_agent_2",
                    "seq": 2,
                    "title": "账单出炉",
                    "current_state": "账单正常，无需操作",
                    "effective_at_ms": future_ts
                }
            ]
        }),
        200,
    )
    .await;
    assert_eq!(synced2["changed"], true);
    assert_eq!(synced2["item"]["goal_id"], gid);
    assert_eq!(synced2["item"]["current_state"], "账单正常，无需操作");
    assert_eq!(synced2["item"]["update_count"], 2);
    assert_eq!(synced2["item"]["refs"], json!(["memory/infra.md"]));

    // Web UI edits title & pauses item (advancing LWW baseline to `max(now, future_ts + 1)`).
    let web_paused = json_at(
        &app,
        "POST",
        "/v1/tracking/trk_agent_mirror_1/pause",
        "human-test",
        json!({
            "version": synced2["item"]["version"],
            "reason": "网页端手动暂停",
            "patch": {"title": "东京机账单核查（网页修订）"}
        }),
        200,
    )
    .await;
    assert_eq!(web_paused["status"], "paused");
    assert_eq!(web_paused["title"], "东京机账单核查（网页修订）");

    // Stale agent payload #1 (`t0 + 2_000 < future_ts + 1`) appends a timeline entry:
    // must append the timeline update WITHOUT lowering LWW baseline, followed by stale payload #2 (`t0 + 5_000`)
    // which must STILL NOT clobber the Web UI pause or title!
    let stale1 = json_at(
        &app,
        "POST",
        "/v1/tracking/sync",
        "agent-test",
        json!({
            "item": {
                "item_id": "trk_agent_mirror_1",
                "title": "过期标题1",
                "status": "active",
                "updated_at_ms": t0 + 2_000
            },
            "updates": [
                {
                    "update_id": "upd_agent_late_1",
                    "title": "在途工兵补交线索",
                    "current_state": "在途历史线索",
                    "effective_at_ms": t0 + 500
                }
            ]
        }),
        200,
    )
    .await;
    assert_eq!(stale1["item"]["status"], "paused");
    assert_eq!(stale1["item"]["title"], "东京机账单核查（网页修订）");
    assert_eq!(stale1["item"]["update_count"], 3);

    let stale2 = json_at(
        &app,
        "POST",
        "/v1/tracking/sync",
        "agent-test",
        json!({
            "item": {
                "item_id": "trk_agent_mirror_1",
                "title": "过期标题2（不应覆盖网页编辑）",
                "status": "active",
                "updated_at_ms": t0 + 5_000
            },
            "updates": []
        }),
        200,
    )
    .await;
    assert_eq!(stale2["changed"], false);
    assert_eq!(stale2["item"]["status"], "paused");
    assert_eq!(stale2["item"]["title"], "东京机账单核查（网页修订）");

    // Newer agent payload (`future_ts + 10_000`) explicitly unlinks `goal_id`, clears `refs`, and reopens (`status: "active"`),
    // which must clear `goal_id`, clear `refs`, and clear stale `status_reason`!
    let reopened = json_at(
        &app,
        "POST",
        "/v1/tracking/sync",
        "agent-test",
        json!({
            "item": {
                "item_id": "trk_agent_mirror_1",
                "title": "东京机账单核查（重新激活）",
                "background": "核查流量费用异常",
                "status": "active",
                "status_reason": null,
                "goal_id": null,
                "refs": [],
                "updated_at_ms": future_ts + 10_000
            },
            "updates": []
        }),
        200,
    )
    .await;
    assert_eq!(reopened["changed"], true);
    assert_eq!(reopened["item"]["status"], "active");
    assert_eq!(reopened["item"]["status_reason"], Value::Null);
    assert_eq!(reopened["item"]["goal_id"], Value::Null);
    assert_eq!(reopened["item"]["refs"], json!([]));

    // Regression: Web UI `append_update` advances LWW baseline AND empty-`updates` `/v1/tracking/sync`
    // must NEVER overwrite `current_state` when timeline entries exist!
    let web_upd = json_at(
        &app,
        "POST",
        "/v1/tracking/trk_agent_mirror_1/updates",
        "human-test",
        json!({
            "title": "网页端最新结论",
            "current_state": "网页端核查完毕，无需补缴",
            "effective_at_ms": future_ts + 20_000
        }),
        201,
    )
    .await;
    assert_eq!(web_upd["item"]["current_state"], "网页端核查完毕，无需补缴");

    let empty_upds_sync = json_at(
        &app,
        "POST",
        "/v1/tracking/sync",
        "agent-test",
        json!({
            "item": {
                "item_id": "trk_agent_mirror_1",
                "title": "东京机账单核查（重新激活）",
                "background": "核查流量费用异常",
                "current_state": "不应覆盖已有时间线的顶层结论",
                "status": "active",
                "updated_at_ms": future_ts + 50_000
            },
            "updates": []
        }),
        200,
    )
    .await;
    assert_eq!(empty_upds_sync["changed"], false);
    assert_eq!(
        empty_upds_sync["item"]["current_state"],
        "网页端核查完毕，无需补缴"
    );

    // Regression: Cross-item `update_id` collision on `/v1/tracking/sync` must reject with 409 Conflict
    // instead of silently skipping the update!
    json_at(
        &app,
        "POST",
        "/v1/tracking/sync",
        "agent-test",
        json!({
            "item": {
                "item_id": "trk_agent_mirror_2",
                "title": "另一项独立跟踪",
                "status": "active",
                "updated_at_ms": future_ts + 60_000
            },
            "updates": [
                {
                    "update_id": "upd_agent_1",
                    "title": "跨事项冲突 ID",
                    "current_state": "冲突状态",
                    "effective_at_ms": future_ts + 60_000
                }
            ]
        }),
        409,
    )
    .await;

    // Regression: Pause with reason -> Complete without reason must clear stale pause `status_reason`!
    let paused_with_reason = json_at(
        &app,
        "POST",
        "/v1/tracking/trk_agent_mirror_1/pause",
        "human-test",
        json!({
            "version": empty_upds_sync["item"]["version"],
            "reason": "临时挂起原因"
        }),
        200,
    )
    .await;
    assert_eq!(paused_with_reason["status_reason"], "临时挂起原因");
    let completed_no_reason = json_at(
        &app,
        "POST",
        "/v1/tracking/trk_agent_mirror_1/complete",
        "human-test",
        json!({"version": paused_with_reason["version"]}),
        200,
    )
    .await;
    assert_eq!(completed_no_reason["status"], "completed");
    assert_eq!(completed_no_reason["status_reason"], Value::Null);

    // Regression: `TrackingQuery.q` escapes literal `%` and `_` wildcards!
    json_at(
        &app,
        "POST",
        "/v1/tracking",
        "human-test",
        json!({
            "id": "trkXwildcard",
            "title": "100 items processed",
            "current_state": "done"
        }),
        201,
    )
    .await;
    json_at(
        &app,
        "POST",
        "/v1/tracking",
        "human-test",
        json!({
            "id": "trk_wildcard",
            "title": "进度 100% 达成",
            "current_state": "done"
        }),
        201,
    )
    .await;
    let q_underscore = json_at(
        &app,
        "GET",
        "/v1/tracking?status=all&q=trk_wildcard",
        "human-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(q_underscore["items"].as_array().unwrap().len(), 1);
    assert_eq!(q_underscore["items"][0]["id"], "trk_wildcard");

    let q_percent = json_at(
        &app,
        "GET",
        "/v1/tracking?status=all&q=100%25",
        "human-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(q_percent["items"].as_array().unwrap().len(), 1);
    assert_eq!(q_percent["items"][0]["id"], "trk_wildcard");
}

struct Guard(Child);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn mcp_cli_web_bundle_and_v3_migration_end_to_end() {
    // 1. Test upgrading an on-disk v3 SQLite database to v4 preserving pre-existing data.
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("legacy_v3.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(include_str!("../migrations/0001_init.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../migrations/0002_sync_recovery.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../migrations/0003_web_sessions.sql"))
            .unwrap();
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute(
            "INSERT INTO todos(id,list_slug,source,title,notes,status,priority,version,created_at_ms,updated_at_ms)
             VALUES ('todo_v3','inbox','manual','v3 legacy todo','','todo',2,1,100,100)",
            [],
        )
        .unwrap();
    }
    let upgraded = Db::open(&db_path).unwrap();
    let schema_ver: u32 = upgraded
        .read(|conn| Ok(conn.pragma_query_value(None, "user_version", |r| r.get(0))?))
        .unwrap();
    assert_eq!(schema_ver, 5);
    let (app_state, _) = App::new(upgraded, options()).unwrap();
    let app = server::router(app_state);

    let legacy_todos = json_at(&app, "GET", "/v1/todos", "human-test", Value::Null, 200).await;
    assert_eq!(legacy_todos["todos"][0]["id"], "todo_v3");
    assert_eq!(legacy_todos["todos"][0]["goal_id"], Value::Null);
    assert_eq!(legacy_todos["todos"][0]["tracked_item_id"], Value::Null);

    // 2. Verify embedded Web UI bundle serves Goal & Tracking panels.
    let js_resp = app
        .clone()
        .oneshot(Request::builder().uri("/cal.js").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(js_resp.status(), StatusCode::OK);
    let js_bytes = to_bytes(js_resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let js_text = String::from_utf8_lossy(&js_bytes);
    assert!(js_text.contains("目标面板") && js_text.contains("事项跟踪"));

    // 3. Verify MCP tools for Goals & Tracking.
    let mcp_list = json_at(
        &app,
        "POST",
        "/mcp",
        "agent-test",
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        200,
    )
    .await;
    let tool_names: Vec<&str> = mcp_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "goals",
        "get_goal",
        "add_goal",
        "goal_action",
        "tracking",
        "get_tracking",
        "add_tracking",
        "append_tracking_update",
        "tracking_action",
    ] {
        assert!(tool_names.contains(&expected), "missing MCP tool {expected}");
    }

    let mcp_goal = json_at(
        &app,
        "POST",
        "/mcp",
        "agent-test",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "add_goal",
                "arguments": {"title": "MCP 长期目标", "horizon": "semester"}
            }
        }),
        200,
    )
    .await;
    let mcp_gid = mcp_goal["result"]["structuredContent"]["id"].as_str().unwrap();

    let mcp_trk = json_at(
        &app,
        "POST",
        "/mcp",
        "agent-test",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "add_tracking",
                "arguments": {"title": "MCP 跟踪项", "goal_id": mcp_gid, "current_state": "已建项"}
            }
        }),
        200,
    )
    .await;
    let mcp_tid = mcp_trk["result"]["structuredContent"]["id"].as_str().unwrap();

    let mcp_upd = json_at(
        &app,
        "POST",
        "/mcp",
        "agent-test",
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "append_tracking_update",
                "arguments": {"item_id": mcp_tid, "current_state": "最新 MCP 进展"}
            }
        }),
        200,
    )
    .await;
    assert_eq!(
        mcp_upd["result"]["structuredContent"]["item"]["current_state"],
        "最新 MCP 进展"
    );

    // 4. Verify real CLI binary over UDS for goals, tracking, and linked todos.
    let socket = temp.path().join("cal_cli.sock");
    let cli_db = temp.path().join("cal_cli.db");
    let config_path = temp.path().join("cal.toml");
    std::fs::write(
        &config_path,
        format!(
            "listen = \"127.0.0.1:0\"\nsocket = {:?}\ndatabase = {:?}\n",
            socket.to_str().unwrap(),
            cli_db.to_str().unwrap()
        ),
    )
    .unwrap();
    let bin = env!("CARGO_BIN_EXE_aumn-cal");
    let make_cmd = || {
        let mut cmd = Command::new(bin);
        cmd.arg("--config")
            .arg(&config_path)
            .env_remove("AUMN_CAL_PROFILE")
            .env_remove("AUMN_CAL_PROFILES_DIR")
            .env_remove("AUMN_CAL_CONFIG")
            .env_remove("AUMN_CAL_URL")
            .env_remove("AUMN_CAL_SOCKET")
            .env("AUMN_CAL_HUMAN_TOKEN", "human-test")
            .env("AUMN_CAL_TOKEN", "human-test");
        cmd
    };
    let _daemon = Guard(
        make_cmd()
            .arg("serve")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(Instant::now() <= deadline, "UDS socket did not appear");
        std::thread::sleep(Duration::from_millis(15));
    }
    let run_cli = |args: &[&str]| -> Value {
        let out = make_cmd().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "CLI {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let cli_goal = run_cli(&[
        "add-goal",
        "--title",
        "CLI 年度目标",
        "--horizon",
        "year",
        "--target-date",
        "2027-12-31",
        "--json",
    ]);
    let cli_gid = cli_goal["id"].as_str().unwrap();

    let cli_trk = run_cli(&[
        "add-tracking",
        "--title",
        "CLI 跟踪事项",
        "--goal-id",
        cli_gid,
        "--state",
        "第一阶段启动",
        "--json",
    ]);
    let cli_tid = cli_trk["id"].as_str().unwrap();

    let cli_upd = run_cli(&[
        "track-update",
        cli_tid,
        "--state",
        "第二阶段推进中",
        "--title",
        "阶段二",
        "--json",
    ]);
    assert_eq!(cli_upd["item"]["current_state"], "第二阶段推进中");

    let cli_todo = run_cli(&[
        "add-todo",
        "--title",
        "CLI 关联待办",
        "--goal-id",
        cli_gid,
        "--tracked-item-id",
        cli_tid,
        "--json",
    ]);
    assert_eq!(cli_todo["goal_id"], cli_gid);
    assert_eq!(cli_todo["tracked_item_id"], cli_tid);

    let done_trk = run_cli(&[
        "complete",
        cli_tid,
        "--kind",
        "tracking",
        "--reason",
        "CLI 验收完成",
        "--json",
    ]);
    assert_eq!(done_trk["status"], "completed");
    assert_eq!(done_trk["status_reason"], "CLI 验收完成");
}

#[tokio::test]
async fn unchanged_agent_snapshot_advances_only_the_private_watermark() {
    let (_, app) = server();
    let sync = |title: &str, at: i64, updates: Value| {
        json_at(
            &app,
            "POST",
            "/v1/tracking/sync",
            "agent-test",
            json!({"item": {"id": "trk_watermark", "title": title, "updated_at_ms": at}, "updates": updates}),
            200,
        )
    };
    let first = sync("Current", 100, json!([])).await;
    let cursor = first["item"]["updated_at_ms"].as_i64().unwrap();

    // Snapshot 300 has no visible changes, but makes a delayed edit at 200 obsolete.
    for (title, at) in [
        ("Current", 300),
        ("Stale", 200),
        ("Conflicting replay", 300),
    ] {
        let replay = sync(title, at, json!([])).await;
        assert_eq!(replay["changed"], false);
        assert_eq!(replay["item"], first["item"]);
    }
    let delta = json_at(
        &app,
        "GET",
        &format!("/v1/sync?updated_since_ms={cursor}"),
        "human-test",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(delta["cursor_ms"], cursor);
    assert_eq!(delta["tracked_items"], json!([]));

    // Unseen timeline entries still backfill, without accepting stale metadata.
    let late = sync(
        "Stale",
        250,
        json!([{
            "id": "upd_late", "title": "History", "current_state": "Backfill",
            "effective_at_ms": 125
        }]),
    )
    .await;
    assert_eq!(late["changed"], true);
    assert_eq!(late["item"]["title"], "Current");
    assert_eq!(late["item"]["update_count"], 1);
    assert_eq!(late["item"]["version"], 2);
    assert_eq!(sync("Stale", 275, json!([])).await["changed"], false);

    // Never store a timestamp that would overflow on the next local edit.
    json_at(
        &app,
        "POST",
        "/v1/tracking/sync",
        "agent-test",
        json!({"item":{"id":"trk_watermark", "title":"Current", "updated_at_ms":i64::MAX}}),
        400,
    )
    .await;
    let fresh = sync("Fresh", 400, json!([])).await;
    assert_eq!(fresh["item"]["title"], "Fresh");
    assert_eq!(fresh["item"]["version"], 3);
}
