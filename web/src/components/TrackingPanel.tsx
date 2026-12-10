import { useEffect, useMemo, useRef, useState } from "react";
import { AnimatePresence, motion } from "motion/react";
import { api } from "../api";
import { setState, useCal } from "../store";
import {
  appendTrackingUpdate,
  inspectGoal,
  inspectTracking,
  loadTrackingDetail,
  openTodoEditor,
  openTrackingEditor,
  quickAddTodo,
  selectDay,
  toggleTodo,
  transitionTracking,
} from "../actions";
import { dueLabel, instant, localParts, relativeDay, toEv } from "../time";
import type { CalEvent, Ev, TrackedItem } from "../types";
import { PRIORITY_LABEL } from "./categories";
import { Checkbox } from "./Checkbox";
import {
  Check,
  Clock,
  Edit,
  LinkIcon,
  Pause,
  Plus,
  Reopen,
  Search,
  Target,
  Timeline,
  Trash,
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

function UpdateComposer({ item }: { item: TrackedItem }) {
  const [stateText, setStateText] = useState("");
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [showAdv, setShowAdv] = useState(false);
  const [effDate, setEffDate] = useState("");
  const [effTime, setEffTime] = useState("");
  const [sourceRef, setSourceRef] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  if (item.status === "completed" || item.status === "cancelled") {
    return (
      <div className="composer-closed">
        <span>
          该事项已结项{item.status_reason ? `（${item.status_reason}）` : ""}。如需补充进展，可先重新开启。
        </span>
      </div>
    );
  }

  const submit = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (busy || !stateText.trim()) return;
    setError("");
    let effective_at_ms: number | undefined;
    try {
      if (effDate || effTime) {
        if (!effDate) throw new Error("填写生效时间时请同时选择日期。");
        effective_at_ms = instant(effDate, effTime || "00:00");
      }
    } catch (err) {
      setError((err as Error).message);
      return;
    }
    setBusy(true);
    const ok = await appendTrackingUpdate(item.id, {
      current_state: stateText,
      title: title || undefined,
      description: description || undefined,
      effective_at_ms,
      source_ref: sourceRef || undefined,
    });
    setBusy(false);
    if (ok) {
      setStateText("");
      setTitle("");
      setDescription("");
      setEffDate("");
      setEffTime("");
      setSourceRef("");
      setShowAdv(false);
    }
  };

  return (
    <form
      className="track-composer"
      onSubmit={submit}
      onKeyDown={(e) => {
        if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
          e.preventDefault();
          void submit();
        }
      }}
    >
      <div className="composer-top">
        <input
          className="composer-state"
          value={stateText}
          onChange={(e) => setStateText(e.target.value)}
          placeholder="记录最新结论或当前进展（必填，⌘↵ 提交）"
          aria-label="最新结论"
          disabled={busy}
        />
        <button type="submit" className="btn primary sm" disabled={busy || !stateText.trim()}>
          追加进展
        </button>
      </div>
      <div className="composer-sub">
        <input
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          placeholder="简短节点标题（可选，如：报名顺延至周日）"
          aria-label="进展标题"
          disabled={busy}
        />
        <button
          type="button"
          className="text-link"
          onClick={() => setShowAdv((v) => !v)}
        >
          {showAdv ? "收起详情" : "+ 备注 / 历史时间 / 来源"}
        </button>
      </div>
      <AnimatePresence initial={false}>
        {showAdv && (
          <motion.div
            className="composer-adv"
            initial={{ height: 0, opacity: 0 }}
            animate={{ height: "auto", opacity: 1 }}
            exit={{ height: 0, opacity: 0 }}
            transition={{ duration: 0.16 }}
          >
            <textarea
              rows={2}
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder="详细说明或上下文摘录（可选）"
            />
            <div className="composer-adv-row">
              <label className="mini-field">
                <span>实际生效日期（支持补录旧进展）</span>
                <div className="pair">
                  <input type="date" value={effDate} onChange={(e) => setEffDate(e.target.value)} />
                  <input type="time" value={effTime} onChange={(e) => setEffTime(e.target.value)} />
                </div>
              </label>
              <label className="mini-field">
                <span>来源引用</span>
                <input
                  value={sourceRef}
                  onChange={(e) => setSourceRef(e.target.value)}
                  placeholder="如：竞赛群 张老师 14:20"
                />
              </label>
            </div>
          </motion.div>
        )}
      </AnimatePresence>
      {error && <p className="form-error">{error}</p>}
    </form>
  );
}

export function TrackingPanel() {
  const items = useCal((s) => s.trackedItems);
  const goals = useCal((s) => s.goals);
  const events = useCal((s) => s.events);
  const todos = useCal((s) => s.todos);
  const selectedId = useCal((s) => s.selectedTrackingId);
  const detail = useCal((s) => s.trackingDetail);
  const loading = useCal((s) => s.trackingLoading);

  const [statusFilter, setStatusFilter] = useState<string>("active");
  const [goalFilter, setGoalFilter] = useState<string>("all");
  const [query, setQuery] = useState("");
  const [closingReason, setClosingReason] = useState<string | null>(null);
  const [newTodoTitle, setNewTodoTitle] = useState("");
  const [remoteLinkedEvent, setRemoteLinkedEvent] = useState<Ev | null>(null);
  const syncedTrackIdRef = useRef<string | null>(null);

  const goalMap = useMemo(() => new Map(goals.map((g) => [g.id, g])), [goals]);
  const eventMap = useMemo(() => new Map(events.map((e) => [e.id, e])), [events]);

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
    if (query.trim()) {
      const q = query.trim().toLowerCase();
      const hay = `${target.title}\n${target.current_state}\n${target.background}\n${target.id}`.toLowerCase();
      if (!hay.includes(q)) setQuery("");
    }
  }, [selectedId, items, statusFilter, goalFilter, query]);

  const applyTrackingFilters = (nextStatus: string, nextGoal: string, nextQuery: string) => {
    setStatusFilter(nextStatus);
    setGoalFilter(nextGoal);
    setQuery(nextQuery);
    setClosingReason(null);
    const q = nextQuery.trim().toLowerCase();
    const matching = items.filter((item) => {
      if (nextStatus !== "all" && item.status !== nextStatus) return false;
      if (nextGoal !== "all" && item.goal_id !== nextGoal) return false;
      if (q) {
        const hay = `${item.title}\n${item.current_state}\n${item.background}\n${item.id}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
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
      if (q) {
        const hay = `${item.title}\n${item.current_state}\n${item.background}\n${item.id}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [items, statusFilter, goalFilter, query]);

  const activeItem = useMemo(() => {
    const base = (selectedId ? items.find((i) => i.id === selectedId) : null) ?? filtered[0] ?? null;
    if (!base) return null;
    return detail && detail.id === base.id ? detail : base;
  }, [detail, items, filtered, selectedId]);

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
    if (!eid || eventMap.has(eid)) {
      setRemoteLinkedEvent(null);
      return;
    }
    let cancelled = false;
    api<CalEvent>(`/v1/events/${encodeURIComponent(eid)}`)
      .then((ev) => {
        if (!cancelled) setRemoteLinkedEvent(toEv(ev));
      })
      .catch(() => {
        if (!cancelled) setRemoteLinkedEvent(null);
      });
    return () => {
      cancelled = true;
    };
  }, [activeItem?.event_id, eventMap]);

  const linkedTodos = useMemo(() => {
    if (!activeItem) return [];
    return todos.filter(
      (t) => t.tracked_item_id === activeItem.id || (activeItem.todo_id && t.id === activeItem.todo_id),
    );
  }, [todos, activeItem]);

  const linkedGoal = activeItem?.goal_id ? goalMap.get(activeItem.goal_id) : undefined;
  const linkedEvent = activeItem?.event_id
    ? eventMap.get(activeItem.event_id) ?? (remoteLinkedEvent?.id === activeItem.event_id ? remoteLinkedEvent : undefined)
    : undefined;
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

  const handleAddLinkedTodo = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeItem || !newTodoTitle.trim()) return;
    if (
      await quickAddTodo(newTodoTitle, {
        tracked_item_id: activeItem.id,
        goal_id: activeItem.goal_id,
      })
    ) {
      setNewTodoTitle("");
    }
  };

  return (
    <section className="workspace-panel tracking-board" aria-label="跟踪事项面板">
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
              <button
                type="button"
                className="btn ghost sm"
                onClick={() =>
                  openTrackingEditor(null, goalFilter !== "all" ? { goal_id: goalFilter } : undefined)
                }
              >
                <Plus />新建跟踪项
              </button>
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
                      onClick={() => {
                        setClosingReason(null);
                        inspectTracking(item.id, true);
                      }}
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
                <h2>跨会话事项跟踪账本</h2>
                <p>记录尚未闭环的开放问题、关键时间线与来源证据，与 Agent 后台核查实时互通。</p>
                <button type="button" className="btn primary" onClick={() => openTrackingEditor(null)}>
                  <Plus />建立第一个跟踪项
                </button>
              </>
            ) : (
              <>
                <h2>{query ? "没有匹配的跟踪事项" : "当前筛选下暂无跟踪事项"}</h2>
                <p>可切换左侧状态筛选或清除搜索条件查看已有事项。</p>
                <button type="button" className="btn ghost" onClick={() => openTrackingEditor(null)}>
                  <Plus />新建跟踪项
                </button>
              </>
            )}
          </div>
        ) : (
          <div className="detail-scroll">
            <header className="detail-head">
              <div className="detail-badges">
                <span className="status-pill" data-status={activeItem.status}>
                  {STATUS_TEXT[activeItem.status] ?? activeItem.status}
                </span>
                <span className="meta-tag">优先级 · {PRIORITY_LABEL[activeItem.priority] ?? "普通"}</span>
                {activeItem.source === "agent" && <span className="meta-tag agent">Agent 同步</span>}
                <span className="meta-id" title="跟踪项 ID">{activeItem.id}</span>
              </div>
              <div className="detail-title-row">
                <h2>{activeItem.title}</h2>
                <div className="detail-actions">
                  <button
                    type="button"
                    className="btn ghost sm"
                    onClick={() => openTrackingEditor(activeItem)}
                  >
                    <Edit />编辑
                  </button>
                  {activeItem.status === "active" && (
                    <>
                      <button
                        type="button"
                        className="btn ghost sm"
                        onClick={() => void transitionTracking(activeItem, "pause")}
                      >
                        <Pause />暂停
                      </button>
                      <button
                        type="button"
                        className="btn primary sm"
                        onClick={() => setClosingReason((r) => (r === null ? "" : null))}
                      >
                        <Check />结项
                      </button>
                    </>
                  )}
                  {activeItem.status === "paused" && (
                    <>
                      <button
                        type="button"
                        className="btn ghost sm"
                        onClick={() => void transitionTracking(activeItem, "reopen")}
                      >
                        <Reopen />继续跟进
                      </button>
                      <button
                        type="button"
                        className="btn primary sm"
                        onClick={() => setClosingReason((r) => (r === null ? "" : null))}
                      >
                        <Check />结项
                      </button>
                    </>
                  )}
                  {(activeItem.status === "completed" || activeItem.status === "cancelled") && (
                    <button
                      type="button"
                      className="btn ghost sm"
                      onClick={() => void transitionTracking(activeItem, "reopen")}
                    >
                      <Reopen />重新开启
                    </button>
                  )}
                  <button
                    type="button"
                    className="icon-btn sm danger"
                    title="移除该跟踪项"
                    aria-label="移除该跟踪项"
                    onClick={() => {
                      if (confirm(`移除跟踪项「${activeItem.title}」？`)) {
                        void transitionTracking(activeItem, "cancel");
                      }
                    }}
                  >
                    <Trash />
                  </button>
                </div>
              </div>

              {closingReason !== null && (
                <form
                  className="close-reason-bar"
                  onSubmit={(e) => {
                    e.preventDefault();
                    void transitionTracking(activeItem, "complete", closingReason);
                    setClosingReason(null);
                  }}
                >
                  <input
                    value={closingReason}
                    onChange={(e) => setClosingReason(e.target.value)}
                    placeholder="填写结项原因或最终结论（可选，如：已完成报名提交）"
                    autoFocus
                  />
                  <button type="button" className="btn ghost sm" onClick={() => setClosingReason(null)}>
                    取消
                  </button>
                  <button type="submit" className="btn primary sm">
                    确认结项
                  </button>
                </form>
              )}

              <div className="current-state-banner">
                <span className="banner-label">当前最新结论</span>
                <p>{activeItem.current_state || "等待后续进展"}</p>
              </div>

              {(activeItem.background || linkedGoal || linkedEvent || activeItem.refs.length > 0) && (
                <div className="detail-context-box">
                  {activeItem.background && <p className="detail-bg">{activeItem.background}</p>}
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
                      </button>
                    )}
                    {linkedEvent && (
                      <button
                        type="button"
                        className="entity-pill event lg"
                        data-category={linkedEvent.category}
                        onClick={() => selectDay(linkedEvent.start.date)}
                      >
                        <Clock />
                        <span>关联日程：{linkedEvent.title}（{linkedEvent.start.date}）</span>
                      </button>
                    )}
                    {activeItem.refs.map((ref) => (
                      <span key={ref} className="ref-chip">
                        <LinkIcon />
                        {ref}
                      </span>
                    ))}
                  </div>
                </div>
              )}
            </header>

            <section className="detail-section">
              <div className="section-head">
                <h3>关联待办行动<span>{linkedTodos.length}</span></h3>
              </div>
              {linkedTodos.length > 0 && (
                <ul className="linked-todo-list">
                  {linkedTodos.map((t) => {
                    const done = t.status === "done";
                    const dl = dueLabel(t);
                    return (
                      <li key={t.id} className="linked-todo-row" data-done={done}>
                        <Checkbox
                          checked={done}
                          onChange={() => toggleTodo(t)}
                          label={done ? `重开 ${t.title}` : `完成 ${t.title}`}
                        />
                        <button type="button" className="linked-todo-title" onClick={() => openTodoEditor(t)}>
                          <span>{t.title}</span>
                          {dl && <small>{dl}</small>}
                        </button>
                      </li>
                    );
                  })}
                </ul>
              )}
              <form className="inline-add-row" onSubmit={handleAddLinkedTodo}>
                <Plus />
                <input
                  value={newTodoTitle}
                  onChange={(e) => setNewTodoTitle(e.target.value)}
                  placeholder="围绕该跟踪事项拆解一条具体待办，回车添加…"
                />
              </form>
            </section>

            <section className="detail-section">
              <div className="section-head">
                <h3>进展时间线<span>{activeItem.update_count}</span></h3>
                {loading && <span className="loading-hint">同步中…</span>}
              </div>
              <UpdateComposer item={activeItem} />
              <ol className="timeline-list">
                {timeline.map((upd, idx) => {
                  const eff = localParts(upd.effective_at_ms);
                  return (
                    <li key={upd.id} className="timeline-node" data-latest={idx === 0}>
                      <div className="tl-rail">
                        <span className="tl-dot" />
                      </div>
                      <div className="tl-card">
                        <div className="tl-meta">
                          <span className="tl-seq">#{upd.seq}</span>
                          <strong className="tl-title">{upd.title}</strong>
                          <time className="tl-time">
                            {eff.date} {eff.time}
                          </time>
                        </div>
                        <p className="tl-state">{upd.current_state}</p>
                        {upd.description && <p className="tl-desc">{upd.description}</p>}
                        {(upd.source_ref || upd.source_kind) && (
                          <div className="tl-provenance">
                            {upd.source_kind && <span className="tl-kind">{upd.source_kind}</span>}
                            {upd.source_ref && <span>{upd.source_ref}</span>}
                          </div>
                        )}
                      </div>
                    </li>
                  );
                })}
              </ol>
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
