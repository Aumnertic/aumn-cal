import { useEffect, useMemo, useRef, useState } from "react";
import { motion } from "motion/react";
import { setState, useCal } from "../store";
import { inspectGoal, inspectTodo, inspectTracking } from "../actions";
import { dayLabel, dueLabel, localParts, relativeDay, today } from "../time";
import type { Goal, Todo } from "../types";
import { CATEGORY_LABEL, HORIZONS, HORIZON_LABEL, PRIORITY_LABEL } from "./categories";
import { ArrowUpRight, Check, Flag, Search, Target, Timeline } from "./Icons";

const GOAL_STATUS_FILTERS: { value: string; label: string }[] = [
  { value: "active", label: "进行中" },
  { value: "paused", label: "已暂停" },
  { value: "completed", label: "已达成" },
  { value: "archived", label: "已归档" },
  { value: "all", label: "全部" },
];

const GOAL_STATUS_TEXT: Record<string, string> = {
  active: "进行中",
  paused: "已暂停",
  completed: "已达成",
  archived: "已归档",
};

const GOAL_REASON_LABEL: Record<string, string> = {
  completed: "达成说明",
  paused: "暂停原因",
  archived: "归档说明",
};

function targetCountdown(targetDate: string | null, status: string) {
  if (!targetDate) return "";
  if (status === "completed" || status === "archived") return `目标日 ${dayLabel(targetDate)}`;
  const nowDay = today();
  const diff = Math.round(
    (Date.parse(`${targetDate}T00:00:00Z`) - Date.parse(`${nowDay}T00:00:00Z`)) / 86_400_000,
  );
  if (diff === 0) return "今天到期";
  if (diff > 0) return `${dayLabel(targetDate)} · 剩 ${diff} 天`;
  return `${dayLabel(targetDate)} · 超期 ${Math.abs(diff)} 天`;
}

function goalSearchHaystack(g: Goal) {
  const ms = g.milestones.map((m) => m.title).join("\n");
  return `${g.title}\n${g.summary}\n${g.status_reason ?? ""}\n${ms}\n${g.id}`.toLowerCase();
}

export function GoalPanel() {
  const goals = useCal((s) => s.goals);
  const todos = useCal((s) => s.todos);
  const todoProposals = useCal((s) => s.todoProposals);
  const trackedItems = useCal((s) => s.trackedItems);
  const selectedId = useCal((s) => s.selectedGoalId);

  const [statusFilter, setStatusFilter] = useState<string>("active");
  const [horizonFilter, setHorizonFilter] = useState<string>("all");
  const [query, setQuery] = useState("");
  const syncedGoalIdRef = useRef<string | null>(null);
  const detailScrollRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!selectedId || syncedGoalIdRef.current === selectedId) return;
    const target = goals.find((g) => g.id === selectedId);
    if (!target) return;
    syncedGoalIdRef.current = selectedId;
    if (statusFilter !== "all" && target.status !== statusFilter) {
      setStatusFilter(target.status);
    }
    if (horizonFilter !== "all" && target.horizon !== horizonFilter) {
      setHorizonFilter("all");
    }
    if (query.trim() && !goalSearchHaystack(target).includes(query.trim().toLowerCase())) {
      setQuery("");
    }
  }, [selectedId, goals, statusFilter, horizonFilter, query]);

  const applyFilters = (nextStatus: string, nextHorizon: string, nextQuery: string) => {
    setStatusFilter(nextStatus);
    setHorizonFilter(nextHorizon);
    setQuery(nextQuery);
    const q = nextQuery.trim().toLowerCase();
    const matching = goals.filter((g) => {
      if (nextStatus !== "all" && g.status !== nextStatus) return false;
      if (nextHorizon !== "all" && g.horizon !== nextHorizon) return false;
      if (q && !goalSearchHaystack(g).includes(q)) return false;
      return true;
    });
    if (!matching.some((g) => g.id === selectedId)) {
      const nextId = matching[0]?.id ?? null;
      syncedGoalIdRef.current = nextId;
      setState({ selectedGoalId: nextId });
    }
  };

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return goals.filter((g) => {
      if (statusFilter !== "all" && g.status !== statusFilter) return false;
      if (horizonFilter !== "all" && g.horizon !== horizonFilter) return false;
      if (q && !goalSearchHaystack(g).includes(q)) return false;
      return true;
    });
  }, [goals, statusFilter, horizonFilter, query]);

  const activeGoal: Goal | null = useMemo(() => {
    return (selectedId ? goals.find((g) => g.id === selectedId) : null) ?? filtered[0] ?? null;
  }, [goals, filtered, selectedId]);

  useEffect(() => {
    detailScrollRef.current?.scrollTo({ top: 0 });
  }, [activeGoal?.id]);

  const linkedTodos = useMemo(() => {
    if (!activeGoal) return [];
    const merged: Todo[] = [];
    const seen = new Set<string>();
    for (const t of [...todoProposals, ...todos]) {
      if (t.goal_id === activeGoal.id && !seen.has(t.id)) {
        seen.add(t.id);
        merged.push(t);
      }
    }
    return merged;
  }, [todos, todoProposals, activeGoal]);

  const linkedTracking = useMemo(() => {
    if (!activeGoal) return [];
    return trackedItems.filter((t) => t.goal_id === activeGoal.id);
  }, [trackedItems, activeGoal]);

  const summary = useMemo(() => {
    const active = goals.filter((g) => g.status === "active");
    const avg =
      active.length > 0
        ? Math.round(
            active.reduce((acc, g) => acc + g.stats.computed_progress_pct, 0) / active.length,
          )
        : 0;
    return {
      activeCount: active.length,
      completedCount: goals.filter((g) => g.status === "completed").length,
      avgPct: avg,
      counts: {
        active: active.length,
        paused: goals.filter((g) => g.status === "paused").length,
        completed: goals.filter((g) => g.status === "completed").length,
        archived: goals.filter((g) => g.status === "archived").length,
        all: goals.length,
      },
    };
  }, [goals]);

  const nowDay = today();
  const updatedStamp = activeGoal ? localParts(activeGoal.updated_at_ms) : null;
  const completedStamp =
    activeGoal?.completed_at_ms != null ? localParts(activeGoal.completed_at_ms) : null;

  return (
    <section className="workspace-panel goal-board" aria-label="目标态势看板">
      <aside className="board-list-col">
        <header className="board-col-head">
          <div className="goal-rollup-strip">
            <div>
              <strong>{summary.activeCount}</strong>
              <span>进行中目标</span>
            </div>
            <div>
              <strong>{summary.avgPct}%</strong>
              <span>平均达成度</span>
            </div>
            <div>
              <strong>{summary.completedCount}</strong>
              <span>已达成</span>
            </div>
          </div>
          <div className="search-box">
            <Search />
            <input
              value={query}
              onChange={(e) => applyFilters(statusFilter, horizonFilter, e.target.value)}
              placeholder="搜索目标、说明或里程碑…"
              aria-label="搜索目标"
            />
            {query && (
              <button
                type="button"
                className="clear-btn"
                onClick={() => applyFilters(statusFilter, horizonFilter, "")}
                aria-label="清除搜索"
              >
                ×
              </button>
            )}
          </div>
          <div className="filter-pills" role="tablist" aria-label="目标状态筛选">
            {GOAL_STATUS_FILTERS.map((f) => (
              <button
                key={f.value}
                type="button"
                className="mini-pill"
                aria-selected={statusFilter === f.value}
                onClick={() => applyFilters(f.value, horizonFilter, query)}
              >
                {f.label}
                <span>{summary.counts[f.value as keyof typeof summary.counts] ?? 0}</span>
              </button>
            ))}
          </div>
          <select
            className="goal-select"
            aria-label="按时间维度筛选"
            value={horizonFilter}
            onChange={(e) => applyFilters(statusFilter, e.target.value, query)}
          >
            <option value="all">全部周期维度</option>
            {HORIZONS.map((h) => (
              <option key={h.value} value={h.value}>
                周期：{h.label}
              </option>
            ))}
          </select>
        </header>

        <div className="board-list-scroll">
          {filtered.length === 0 ? (
            <div className="board-empty-list">
              <Target />
              <p>{query ? "没有匹配的目标" : "当前筛选下暂无目标"}</p>
              {goals.length === 0 && <small>可在对话中让 Agent 创建或拆解阶段目标</small>}
            </div>
          ) : (
            <ul className="board-cards">
              {filtered.map((goal) => {
                const pct = goal.stats.computed_progress_pct;
                const selected = activeGoal?.id === goal.id;
                const cd = targetCountdown(goal.target_date, goal.status);
                return (
                  <li key={goal.id}>
                    <button
                      type="button"
                      className="board-item-card goal-list-card"
                      data-category={goal.category}
                      data-selected={selected}
                      onClick={() => inspectGoal(goal.id, true)}
                    >
                      <div className="bcard-head">
                        <span className="goal-cat-pill">
                          <i />
                          {CATEGORY_LABEL[goal.category] ?? "目标"} · {HORIZON_LABEL[goal.horizon] ?? goal.horizon}
                        </span>
                        {(statusFilter === "all" || goal.status !== "active") && (
                          <span className="status-pill" data-status={goal.status}>
                            {GOAL_STATUS_TEXT[goal.status] ?? goal.status}
                          </span>
                        )}
                        <span className="bcard-pct">{pct}%</span>
                      </div>
                      <h3 className="bcard-title">{goal.title}</h3>
                      <span className="goal-bar">
                        <motion.span initial={false} animate={{ scaleX: pct / 100 }} />
                      </span>
                      <div className="bcard-foot">
                        <span>{cd || GOAL_STATUS_TEXT[goal.status]}</span>
                        <span>
                          {goal.stats.milestones_done}/{goal.stats.milestones_total} 里程碑 · {goal.stats.todos_done}/{goal.stats.todos_total} 待办 · {goal.stats.tracking_completed}/{goal.stats.tracking_total} 跟踪
                        </span>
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
        {!activeGoal ? (
          <div className="board-detail-empty">
            <Target />
            {goals.length === 0 ? (
              <>
                <h2>目标与关键进展看板</h2>
                <p>汇总阶段目标、关键里程碑、关联跟踪事项与日常待办的整体推进态势。可在对话中让 Agent 创建或更新目标。</p>
              </>
            ) : (
              <>
                <h2>{query ? "没有匹配的目标" : "当前筛选下暂无目标"}</h2>
                <p>可切换左侧状态、时间周期维度或清除搜索条件查看已有目标。</p>
              </>
            )}
          </div>
        ) : (
          <div className="detail-scroll" ref={detailScrollRef} data-category={activeGoal.category}>
            <header className="detail-head">
              <div className="detail-badges">
                <span className="status-pill" data-status={activeGoal.status}>
                  {GOAL_STATUS_TEXT[activeGoal.status] ?? activeGoal.status}
                </span>
                <span className="goal-cat-pill">
                  <i />
                  {CATEGORY_LABEL[activeGoal.category] ?? "目标"}
                </span>
                <span className="meta-tag">{HORIZON_LABEL[activeGoal.horizon] ?? activeGoal.horizon}</span>
                <span className="meta-tag">优先级 · {PRIORITY_LABEL[activeGoal.priority] ?? "普通"}</span>
                {activeGoal.target_date && (
                  <span className="meta-tag">{targetCountdown(activeGoal.target_date, activeGoal.status)}</span>
                )}
                {activeGoal.source === "agent" && <span className="meta-tag agent">Agent 同步</span>}
                {activeGoal.source_ref && (
                  <span className="meta-tag" title="来源引用">
                    {activeGoal.source_ref}
                  </span>
                )}
                <span className="meta-id" title="目标 ID">{activeGoal.id}</span>
              </div>

              <div className="detail-title-row">
                <h2>{activeGoal.title}</h2>
                {updatedStamp && (
                  <span className="detail-updated">
                    更新于 {relativeDay(updatedStamp.date)} {updatedStamp.time}
                  </span>
                )}
              </div>

              {(activeGoal.status_reason || completedStamp) && (
                <div className="status-reason-box" data-status={activeGoal.status}>
                  <span className="reason-label">
                    {GOAL_REASON_LABEL[activeGoal.status] ?? "状态备注"}
                  </span>
                  <div className="reason-body">
                    {activeGoal.status_reason && <p>{activeGoal.status_reason}</p>}
                    {completedStamp && (
                      <small>达成时间：{completedStamp.date} {completedStamp.time}</small>
                    )}
                  </div>
                </div>
              )}

              {activeGoal.summary && <p className="goal-summary-text">{activeGoal.summary}</p>}

              <div className="goal-progress-card">
                <div className="gp-top">
                  <div>
                    <span className="gp-label">
                      综合推进度{activeGoal.progress_pct !== null ? "（指定进度）" : "（自动汇总）"}
                    </span>
                    <strong className="gp-number">{activeGoal.stats.computed_progress_pct}%</strong>
                  </div>
                  <div className="gp-metrics">
                    <span>
                      里程碑 <b>{activeGoal.stats.milestones_done}/{activeGoal.stats.milestones_total}</b>
                    </span>
                    <span>
                      跟踪闭环 <b>{activeGoal.stats.tracking_completed}/{activeGoal.stats.tracking_total}</b>
                    </span>
                    <span>
                      待办完成 <b>{activeGoal.stats.todos_done}/{activeGoal.stats.todos_total}</b>
                    </span>
                  </div>
                </div>
                <span className="goal-bar lg">
                  <motion.span
                    initial={false}
                    animate={{ scaleX: activeGoal.stats.computed_progress_pct / 100 }}
                  />
                </span>
              </div>
            </header>

            <section className="detail-section">
              <div className="section-head">
                <h3>
                  <Flag /> 关键里程碑
                  <span>
                    {activeGoal.stats.milestones_done}/{activeGoal.stats.milestones_total}
                  </span>
                </h3>
              </div>
              {activeGoal.milestones.length === 0 ? (
                <p className="section-empty">暂未拆解里程碑节点</p>
              ) : (
                <ul className="milestone-list">
                  {activeGoal.milestones.map((ms) => {
                    const overdue = Boolean(!ms.done && ms.target_date && ms.target_date < nowDay);
                    return (
                      <li key={ms.id} className="milestone-row" data-done={ms.done}>
                        <span
                          className="ro-check"
                          data-done={ms.done}
                          aria-label={ms.done ? "已完成" : "未完成"}
                        >
                          {ms.done && <Check />}
                        </span>
                        <span className="ms-title">{ms.title}</span>
                        {ms.target_date && (
                          <span className="ms-date" data-overdue={overdue || undefined}>
                            {dayLabel(ms.target_date)}
                            {overdue ? " · 超期" : ""}
                          </span>
                        )}
                      </li>
                    );
                  })}
                </ul>
              )}
            </section>

            <section className="detail-section">
              <div className="section-head">
                <h3>
                  <Timeline /> 关联跟踪事项
                  <span>
                    {activeGoal.stats.tracking_completed}/{activeGoal.stats.tracking_total}
                  </span>
                </h3>
              </div>
              {linkedTracking.length === 0 ? (
                <p className="section-empty">暂无关联的跟踪事项</p>
              ) : (
                <ul className="goal-linked-tracks">
                  {linkedTracking.map((item) => (
                    <li key={item.id}>
                      <button
                        type="button"
                        className="goal-track-row"
                        onClick={() => inspectTracking(item.id, true)}
                      >
                        <span className="status-dot" data-status={item.status} />
                        <div className="gtr-body">
                          <strong>{item.title}</strong>
                          <p>{item.current_state || "等待进展"}</p>
                        </div>
                        <span className="gtr-jump">
                          时间线 #{item.update_count} <ArrowUpRight />
                        </span>
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </section>

            <section className="detail-section">
              <div className="section-head">
                <h3>
                  <Check /> 关联待办清单
                  <span>
                    {activeGoal.stats.todos_done}/{activeGoal.stats.todos_total}
                  </span>
                </h3>
              </div>
              {linkedTodos.length === 0 ? (
                <p className="section-empty">暂无关联的待办事项</p>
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
          </div>
        )}
      </div>
    </section>
  );
}
