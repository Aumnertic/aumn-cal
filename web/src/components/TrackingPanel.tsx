import { useEffect, useMemo, useRef, useState } from "react";
import { api } from "../api";
import { setState, useCal } from "../store";
import {
  inspectEvent,
  inspectEventById,
  inspectGoal,
  inspectTodo,
  inspectTracking,
  loadTrackingDetail,
} from "../actions";
import { dueLabel, localParts, relativeDay, toEv } from "../time";
import type { CalEvent, Ev, Todo, TrackedItem } from "../types";
import { PRIORITY_LABEL } from "./categories";
import {
  ArrowUpRight,
  Check,
  Clock,
  LinkIcon,
  Search,
  Target,
  Timeline,
} from "./Icons";

const STATUS_FILTERS: { value: string; label: string }[] = [
  { value: "active", label: "进行中" },
  { value: "paused", label: "已暂停" },
  { value: "completed", label: "已结项" },
  { value: "all", label: "全部" },
];

const STATUS_TEXT: Record<string, string> = {
  active: "进行中",
  paused: "已暂停",
  completed: "已结项",
  cancelled: "已取消",
};

const REASON_LABEL: Record<string, string> = {
  completed: "结项说明",
  paused: "暂停原因",
  cancelled: "取消原因",
};

function trackingSearchHaystack(item: TrackedItem) {
  return `${item.title}\n${item.current_state}\n${item.background}\n${item.status_reason ?? ""}\n${item.source_ref ?? ""}\n${item.id}`.toLowerCase();
}

export function TrackingPanel() {
  const items = useCal((s) => s.trackedItems);
  const goals = useCal((s) => s.goals);
  const events = useCal((s) => s.events);
  const todos = useCal((s) => s.todos);
  const todoProposals = useCal((s) => s.todoProposals);
  const selectedId = useCal((s) => s.selectedTrackingId);
  const detail = useCal((s) => s.trackingDetail);
  const loading = useCal((s) => s.trackingLoading);

  const [statusFilter, setStatusFilter] = useState<string>("active");
  const [goalFilter, setGoalFilter] = useState<string>("all");
  const [query, setQuery] = useState("");
  const [remoteLinkedEvent, setRemoteLinkedEvent] = useState<Ev | null>(null);
  const syncedTrackIdRef = useRef<string | null>(null);
  const detailScrollRef = useRef<HTMLDivElement>(null);

  const goalMap = useMemo(() => new Map(goals.map((g) => [g.id, g])), [goals]);
  const eventMap = useMemo(() => {
    const m = new Map<string, Ev>();
    for (const e of events) {
      if (!m.has(e.id)) m.set(e.id, e);
      m.set(e.key, e);
    }
    return m;
  }, [events]);

  useEffect(() => {
    if (!selectedId || syncedTrackIdRef.current === selectedId) return;
    const target = items.find((i) => i.id === selectedId);
    if (!target) return;
    syncedTrackIdRef.current = selectedId;
    if (statusFilter !== "all" && target.status !== statusFilter) {
      setStatusFilter(target.status);
    }
    if (goalFilter !== "all" && target.goal_id !== goalFilter) {
      setGoalFilter("all");
    }
    if (query.trim() && !trackingSearchHaystack(target).includes(query.trim().toLowerCase())) {
      setQuery("");
    }
  }, [selectedId, items, statusFilter, goalFilter, query]);

  const applyTrackingFilters = (nextStatus: string, nextGoal: string, nextQuery: string) => {
    setStatusFilter(nextStatus);
    setGoalFilter(nextGoal);
    setQuery(nextQuery);
    const q = nextQuery.trim().toLowerCase();
    const matching = items.filter((item) => {
      if (nextStatus !== "all" && item.status !== nextStatus) return false;
      if (nextGoal !== "all" && item.goal_id !== nextGoal) return false;
      if (q && !trackingSearchHaystack(item).includes(q)) return false;
      return true;
    });
    if (!matching.some((i) => i.id === selectedId)) {
      const nextId = matching[0]?.id ?? null;
      syncedTrackIdRef.current = nextId;
      setState({ selectedTrackingId: nextId });
      if (nextId) void loadTrackingDetail(nextId);
    }
  };

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return items.filter((item) => {
      if (statusFilter !== "all" && item.status !== statusFilter) return false;
      if (goalFilter !== "all" && item.goal_id !== goalFilter) return false;
      if (q && !trackingSearchHaystack(item).includes(q)) return false;
      return true;
    });
  }, [items, statusFilter, goalFilter, query]);

  const activeItem = useMemo(() => {
    const base = (selectedId ? items.find((i) => i.id === selectedId) : null) ?? filtered[0] ?? null;
    if (!base) return null;
    return detail && detail.id === base.id ? detail : base;
  }, [detail, items, filtered, selectedId]);

  useEffect(() => {
    detailScrollRef.current?.scrollTo({ top: 0 });
  }, [activeItem?.id]);

  useEffect(() => {
    if (!activeItem) return;
    if (!selectedId) {
      syncedTrackIdRef.current = activeItem.id;
      setState({ selectedTrackingId: activeItem.id });
    }
    if (detail?.id !== activeItem.id) {
      void loadTrackingDetail(activeItem.id);
    }
  }, [activeItem?.id, detail?.id, selectedId]);

  useEffect(() => {
    const eid = activeItem?.event_id;
    if (!eid || events.some((e) => e.key === eid || e.id === eid)) {
      setRemoteLinkedEvent(null);
      return;
    }
    const baseId = eid.includes(":") ? eid.split(":")[0] : eid;
    const occMs = eid.includes(":") ? Number(eid.split(":")[1]) : NaN;
    let cancelled = false;
    api<CalEvent>(`/v1/events/${encodeURIComponent(baseId)}`)
      .then((ev) => {
        if (cancelled) return;
        if (ev.status === "cancelled" || ev.status === "dismissed") {
          setRemoteLinkedEvent(null);
          return;
        }
        if (Number.isFinite(occMs) && !ev.all_day) {
          const duration = Math.max(0, ev.end_at_ms - ev.start_at_ms);
          setRemoteLinkedEvent(
            toEv({
              ...ev,
              occurrence_id: eid,
              start_at_ms: occMs,
              end_at_ms: occMs + duration,
            }),
          );
          return;
        }
        setRemoteLinkedEvent(toEv(ev));
      })
      .catch(() => {
        if (!cancelled) setRemoteLinkedEvent(null);
      });
    return () => {
      cancelled = true;
    };
  }, [activeItem?.event_id, events]);

  const linkedTodos = useMemo(() => {
    if (!activeItem) return [];
    const merged: Todo[] = [];
    const seen = new Set<string>();
    for (const t of [...todoProposals, ...todos]) {
      if (t.status === "cancelled" || t.status === "dismissed") continue;
      if (
        (t.tracked_item_id === activeItem.id || (activeItem.todo_id && t.id === activeItem.todo_id)) &&
        !seen.has(t.id)
      ) {
        seen.add(t.id);
        merged.push(t);
      }
    }
    return merged;
  }, [todos, todoProposals, activeItem]);

  const linkedGoal = activeItem?.goal_id ? goalMap.get(activeItem.goal_id) : undefined;
  const linkedEvent = useMemo(() => {
    const eid = activeItem?.event_id;
    if (!eid) return undefined;
    const direct = events.find((e) => e.key === eid || e.id === eid);
    if (direct) return direct;
    if (remoteLinkedEvent && (remoteLinkedEvent.key === eid || remoteLinkedEvent.id === eid)) {
      return remoteLinkedEvent;
    }
    return undefined;
  }, [activeItem?.event_id, events, remoteLinkedEvent]);
  const timeline = detail && activeItem && detail.id === activeItem.id ? detail.updates : [];

  const counts = useMemo(
    () => ({
      active: items.filter((i) => i.status === "active").length,
      paused: items.filter((i) => i.status === "paused").length,
      completed: items.filter((i) => i.status === "completed").length,
      all: items.length,
    }),
    [items],
  );

  const lastStamp = activeItem
    ? localParts(activeItem.last_effective_at_ms ?? activeItem.updated_at_ms)
    : null;
  const completedStamp =
    activeItem?.completed_at_ms != null ? localParts(activeItem.completed_at_ms) : null;

  return (
    <section className="workspace-panel tracking-board" aria-label="跟踪事项态势看板">
      <aside className="board-list-col">
        <header className="board-col-head">
          <div className="search-box">
            <Search />
            <input
              value={query}
              onChange={(e) => applyTrackingFilters(statusFilter, goalFilter, e.target.value)}
              placeholder="搜索跟踪事项、结论或背景…"
              aria-label="搜索跟踪事项"
            />
            {query && (
              <button
                type="button"
                className="clear-btn"
                onClick={() => applyTrackingFilters(statusFilter, goalFilter, "")}
                aria-label="清除搜索"
              >
                ×
              </button>
            )}
          </div>
          <div className="filter-pills" role="tablist" aria-label="跟踪状态筛选">
            {STATUS_FILTERS.map((f) => (
              <button
                key={f.value}
                type="button"
                className="mini-pill"
                aria-selected={statusFilter === f.value}
                onClick={() => applyTrackingFilters(f.value, goalFilter, query)}
              >
                {f.label}
                <span>{counts[f.value as keyof typeof counts] ?? 0}</span>
              </button>
            ))}
          </div>
          {goals.length > 0 && (
            <select
              className="goal-select"
              aria-label="按目标筛选"
              value={goalFilter}
              onChange={(e) => applyTrackingFilters(statusFilter, e.target.value, query)}
            >
              <option value="all">全部目标归属</option>
              {goals.map((g) => (
                <option key={g.id} value={g.id}>
                  目标：{g.title}
                </option>
              ))}
            </select>
          )}
        </header>

        <div className="board-list-scroll">
          {filtered.length === 0 ? (
            <div className="board-empty-list">
              <Timeline />
              <p>{query ? "没有匹配的跟踪事项" : "当前筛选下暂无事项"}</p>
              {items.length === 0 && <small>可在对话中让 Agent 建立或跟进开放事项</small>}
            </div>
          ) : (
            <ul className="board-cards">
              {filtered.map((item) => {
                const goal = item.goal_id ? goalMap.get(item.goal_id) : undefined;
                const ts = localParts(item.last_effective_at_ms ?? item.updated_at_ms);
                const selected = activeItem?.id === item.id;
                return (
                  <li key={item.id}>
                    <button
                      type="button"
                      className="board-item-card"
                      data-selected={selected}
                      data-status={item.status}
                      onClick={() => inspectTracking(item.id, true)}
                    >
                      <div className="bcard-head">
                        <span className="status-pill" data-status={item.status}>
                          {STATUS_TEXT[item.status] ?? item.status}
                        </span>
                        {item.priority >= 3 && <span className="prio-badge urgent">紧急</span>}
                        <span className="bcard-seq">#{item.update_count} 条进展</span>
                      </div>
                      <h3 className="bcard-title">{item.title}</h3>
                      <p className="bcard-state">{item.current_state || "暂无结论"}</p>
                      <div className="bcard-foot">
                        <span>{relativeDay(ts.date)} {ts.time}</span>
                        {goal && (
                          <span className="side-goal-tag" data-category={goal.category}>
                            {goal.title}
                          </span>
                        )}
                      </div>
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </aside>

      <div className="board-detail-col">
        {!activeItem ? (
          <div className="board-detail-empty">
            <Timeline />
            {items.length === 0 ? (
              <>
                <h2>跨会话事项跟踪看板</h2>
                <p>持续呈现未闭环开放问题的最新结论、状态原因与来源证据时间线。可在对话中让 Agent 建立或跟进跟踪事项。</p>
              </>
            ) : (
              <>
                <h2>{query ? "没有匹配的跟踪事项" : "当前筛选下暂无跟踪事项"}</h2>
                <p>可切换左侧状态、目标归属或清除搜索条件查看已有事项。</p>
              </>
            )}
          </div>
        ) : (
          <div className="detail-scroll" ref={detailScrollRef}>
            <header className="detail-head">
              <div className="detail-badges">
                <span className="status-pill" data-status={activeItem.status}>
                  {STATUS_TEXT[activeItem.status] ?? activeItem.status}
                </span>
                <span className="meta-tag">优先级 · {PRIORITY_LABEL[activeItem.priority] ?? "普通"}</span>
                {activeItem.source === "agent" && <span className="meta-tag agent">Agent 同步</span>}
                {activeItem.source_ref && (
                  <span className="meta-tag" title="建项来源">
                    {activeItem.source_ref}
                  </span>
                )}
                <span className="meta-id" title="跟踪项 ID">{activeItem.id}</span>
              </div>

              <div className="detail-title-row">
                <h2>{activeItem.title}</h2>
                {lastStamp && (
                  <span className="detail-updated">
                    最近进展 {relativeDay(lastStamp.date)} {lastStamp.time}
                  </span>
                )}
              </div>

              <div className="current-state-banner">
                <span className="banner-label">当前最新结论</span>
                <p>{activeItem.current_state || "等待后续进展"}</p>
              </div>

              {(activeItem.status_reason || completedStamp) && (
                <div className="status-reason-box" data-status={activeItem.status}>
                  <span className="reason-label">
                    {REASON_LABEL[activeItem.status] ?? "状态原因"}
                  </span>
                  <div className="reason-body">
                    {activeItem.status_reason && <p>{activeItem.status_reason}</p>}
                    {completedStamp && (
                      <small>结项时间：{completedStamp.date} {completedStamp.time}</small>
                    )}
                  </div>
                </div>
              )}

              {(activeItem.background || linkedGoal || linkedEvent || activeItem.refs.length > 0) && (
                <div className="detail-context-box">
                  {activeItem.background && <p className="detail-bg">{activeItem.background}</p>}
                  {(linkedGoal || linkedEvent || activeItem.refs.length > 0) && (
                    <div className="context-links">
                      {linkedGoal && (
                        <button
                          type="button"
                          className="entity-pill goal lg"
                          data-category={linkedGoal.category}
                          onClick={() => inspectGoal(linkedGoal.id, true)}
                        >
                          <Target />
                          <span>归属目标：{linkedGoal.title}</span>
                          <ArrowUpRight />
                        </button>
                      )}
                      {linkedEvent && (
                        <button
                          type="button"
                          className="entity-pill event lg"
                          data-category={linkedEvent.category}
                          onClick={() => inspectEvent(linkedEvent)}
                        >
                          <Clock />
                          <span>关联日程：{linkedEvent.title}（{linkedEvent.start.date}）</span>
                          <ArrowUpRight />
                        </button>
                      )}
                      {activeItem.refs.map((ref) =>
                        /^https?:\/\//i.test(ref) ? (
                          <a
                            key={ref}
                            href={ref}
                            target="_blank"
                            rel="noreferrer noopener"
                            className="ref-chip link"
                          >
                            <LinkIcon />
                            <span>{ref}</span>
                            <ArrowUpRight />
                          </a>
                        ) : (
                          <span key={ref} className="ref-chip">
                            <LinkIcon />
                            <span>{ref}</span>
                          </span>
                        ),
                      )}
                    </div>
                  )}
                </div>
              )}
            </header>

            <section className="detail-section">
              <div className="section-head">
                <h3>
                  <Check /> 关联待办行动<span>{linkedTodos.length}</span>
                </h3>
              </div>
              {linkedTodos.length === 0 ? (
                <p className="section-empty">暂无关联的待办行动</p>
              ) : (
                <ul className="linked-todo-list">
                  {linkedTodos.map((t) => {
                    const done = t.status === "done";
                    const tentative = t.status === "tentative";
                    const dl = dueLabel(t);
                    return (
                      <li key={t.id}>
                        <button
                          type="button"
                          className="linked-todo-nav"
                          data-done={done}
                          onClick={() => inspectTodo(t.id)}
                        >
                          {tentative ? (
                            <span className="proposal-ring" aria-label="待确认提案" />
                          ) : (
                            <span
                              className="ro-check"
                              data-done={done}
                              aria-label={done ? "已完成" : "待办"}
                            >
                              {done && <Check />}
                            </span>
                          )}
                          {t.priority >= 3 && !done && <span className="prio-badge urgent">紧急</span>}
                          {tentative && <span className="prio-badge proposal">待确认</span>}
                          <span className="linked-todo-name">{t.title}</span>
                          {dl && <small className="linked-todo-due">{dl}</small>}
                          <span className="gtr-jump">
                            定位待办 <ArrowUpRight />
                          </span>
                        </button>
                      </li>
                    );
                  })}
                </ul>
              )}
            </section>

            <section className="detail-section">
              <div className="section-head">
                <h3>
                  <Timeline /> 进展时间线<span>{activeItem.update_count}</span>
                </h3>
                {loading && <span className="loading-hint">同步中…</span>}
              </div>
              {timeline.length === 0 && !loading ? (
                <p className="section-empty">尚无进展时间线记录</p>
              ) : (
                <ol className="timeline-list">
                  {timeline.map((upd, idx) => {
                    const eff = localParts(upd.effective_at_ms);
                    const rec = localParts(upd.created_at_ms);
                    const backdated = Math.abs(upd.created_at_ms - upd.effective_at_ms) > 600_000;
                    const linkedUpdEvent = upd.source_event_id ? eventMap.get(upd.source_event_id) : undefined;
                    return (
                      <li key={upd.id} className="timeline-node" data-latest={idx === 0}>
                        <div className="tl-rail">
                          <span className="tl-dot" />
                        </div>
                        <div className="tl-card">
                          <div className="tl-meta">
                            <span className="tl-seq">#{upd.seq}</span>
                            <strong className="tl-title">{upd.title}</strong>
                            <time className="tl-time" title="实际生效时间">
                              {eff.date} {eff.time}
                            </time>
                          </div>
                          <p className="tl-state">{upd.current_state}</p>
                          {upd.description && <p className="tl-desc">{upd.description}</p>}
                          {(upd.source_kind || upd.source_ref || upd.source_event_id || backdated) && (
                            <div className="tl-provenance">
                              {upd.source_kind && <span className="tl-kind">{upd.source_kind}</span>}
                              {upd.source_ref && <span className="tl-ref">来源：{upd.source_ref}</span>}
                              {upd.source_event_id && (
                                <button
                                  type="button"
                                  className="tl-event-link"
                                  onClick={() => void inspectEventById(upd.source_event_id!)}
                                >
                                  <Clock />
                                  <span>
                                    {linkedUpdEvent
                                      ? `日程：${linkedUpdEvent.title}`
                                      : "跳转关联日程"}
                                  </span>
                                  <ArrowUpRight />
                                </button>
                              )}
                              {backdated && (
                                <span className="tl-recorded">
                                  记录于 {rec.date} {rec.time}
                                </span>
                              )}
                            </div>
                          )}
                        </div>
                      </li>
                    );
                  })}
                </ol>
              )}
              {detail?.id === activeItem.id && detail.has_more && detail.next_cursor && (
                <button
                  type="button"
                  className="btn ghost sm load-more-btn"
                  disabled={loading}
                  onClick={() => void loadTrackingDetail(activeItem.id, detail.next_cursor!)}
                >
                  加载更早进展记录
                </button>
              )}
            </section>
          </div>
        )}
      </div>
    </section>
  );
}
