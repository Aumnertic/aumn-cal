import { useEffect, useMemo, useRef, useState } from "react";
import { motion } from "motion/react";
import { setState, useCal } from "../store";
import {
  addGoalMilestone,
  inspectGoal,
  inspectTracking,
  openGoalEditor,
  openTodoEditor,
  quickAddTodo,
  quickAddTracking,
  removeGoalMilestone,
  toggleGoalMilestone,
  toggleTodo,
  transitionGoal,
} from "../actions";
import { dayLabel, dueLabel, today } from "../time";
import type { Goal } from "../types";
import { CATEGORY_LABEL, HORIZONS, HORIZON_LABEL, PRIORITY_LABEL } from "./categories";
import { Checkbox } from "./Checkbox";
import {
  Archive,
  ArrowUpRight,
  Check,
  Edit,
  Flag,
  Pause,
  Plus,
  Reopen,
  Target,
  Timeline,
  Trash,
} from "./Icons";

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

function targetCountdown(targetDate: string | null, status: string) {
  if (!targetDate) return "";
  if (status === "completed") return `目标日 ${dayLabel(targetDate)}`;
  const nowDay = today();
  const diff = Math.round(
    (Date.parse(`${targetDate}T00:00:00Z`) - Date.parse(`${nowDay}T00:00:00Z`)) / 86_400_000,
  );
  if (diff === 0) return "今天到期";
  if (diff > 0) return `${dayLabel(targetDate)} · 剩 ${diff} 天`;
  return `${dayLabel(targetDate)} · 超期 ${Math.abs(diff)} 天`;
}

export function GoalPanel() {
  const goals = useCal((s) => s.goals);
  const todos = useCal((s) => s.todos);
  const trackedItems = useCal((s) => s.trackedItems);
  const selectedId = useCal((s) => s.selectedGoalId);

  const [statusFilter, setStatusFilter] = useState<string>("active");
  const [horizonFilter, setHorizonFilter] = useState<string>("all");
  const [msTitle, setMsTitle] = useState("");
  const [msDate, setMsDate] = useState("");
  const [newTrackTitle, setNewTrackTitle] = useState("");
  const [newTodoTitle, setNewTodoTitle] = useState("");
  const syncedGoalIdRef = useRef<string | null>(null);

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
  }, [selectedId, goals, statusFilter, horizonFilter]);

  const applyFilters = (nextStatus: string, nextHorizon: string) => {
    setStatusFilter(nextStatus);
    setHorizonFilter(nextHorizon);
    const matching = goals.filter((g) => {
      if (nextStatus !== "all" && g.status !== nextStatus) return false;
      if (nextHorizon !== "all" && g.horizon !== nextHorizon) return false;
      return true;
    });
    if (!matching.some((g) => g.id === selectedId)) {
      const nextId = matching[0]?.id ?? null;
      syncedGoalIdRef.current = nextId;
      setState({ selectedGoalId: nextId });
    }
  };

  const filtered = useMemo(() => {
    return goals.filter((g) => {
      if (statusFilter !== "all" && g.status !== statusFilter) return false;
      if (horizonFilter !== "all" && g.horizon !== horizonFilter) return false;
      return true;
    });
  }, [goals, statusFilter, horizonFilter]);

  const activeGoal: Goal | null = useMemo(() => {
    return (selectedId ? goals.find((g) => g.id === selectedId) : null) ?? filtered[0] ?? null;
  }, [goals, filtered, selectedId]);

  const linkedTodos = useMemo(() => {
    if (!activeGoal) return [];
    return todos.filter((t) => t.goal_id === activeGoal.id);
  }, [todos, activeGoal]);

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

  const handleAddMilestone = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeGoal || !msTitle.trim()) return;
    if (await addGoalMilestone(activeGoal, msTitle, msDate || undefined)) {
      setMsTitle("");
      setMsDate("");
    }
  };

  const handleAddLinkedTrack = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeGoal || !newTrackTitle.trim()) return;
    if (await quickAddTracking(newTrackTitle, { goal_id: activeGoal.id })) {
      setNewTrackTitle("");
    }
  };

  const handleAddLinkedTodo = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeGoal || !newTodoTitle.trim()) return;
    if (await quickAddTodo(newTodoTitle, { goal_id: activeGoal.id })) {
      setNewTodoTitle("");
    }
  };

  return (
    <section className="workspace-panel goal-board" aria-label="目标面板">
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
          <div className="filter-pills" role="tablist" aria-label="目标状态筛选">
            {GOAL_STATUS_FILTERS.map((f) => (
              <button
                key={f.value}
                type="button"
                className="mini-pill"
                aria-selected={statusFilter === f.value}
                onClick={() => applyFilters(f.value, horizonFilter)}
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
            onChange={(e) => applyFilters(statusFilter, e.target.value)}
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
              <p>当前筛选下暂无目标</p>
              <button type="button" className="btn ghost sm" onClick={() => openGoalEditor(null)}>
                <Plus />新建目标
              </button>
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
                <h2>目标与关键进展面板</h2>
                <p>把阶段目标拆解为里程碑、长期跟踪事项与日常待办，自动汇总整体推进度。</p>
                <button type="button" className="btn primary" onClick={() => openGoalEditor(null)}>
                  <Plus />设定第一个目标
                </button>
              </>
            ) : (
              <>
                <h2>当前筛选下暂无目标</h2>
                <p>可切换左侧状态或时间周期维度查看已有目标，或新建一个阶段目标。</p>
                <button type="button" className="btn ghost" onClick={() => openGoalEditor(null)}>
                  <Plus />新建目标
                </button>
              </>
            )}
          </div>
        ) : (
          <div className="detail-scroll" data-category={activeGoal.category}>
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
              </div>

              <div className="detail-title-row">
                <h2>{activeGoal.title}</h2>
                <div className="detail-actions">
                  <button
                    type="button"
                    className="btn ghost sm"
                    onClick={() => openGoalEditor(activeGoal)}
                  >
                    <Edit />编辑
                  </button>
                  {activeGoal.status === "active" && (
                    <>
                      <button
                        type="button"
                        className="btn ghost sm"
                        onClick={() => void transitionGoal(activeGoal, "pause")}
                      >
                        <Pause />暂停
                      </button>
                      <button
                        type="button"
                        className="btn primary sm"
                        onClick={() => void transitionGoal(activeGoal, "complete")}
                      >
                        <Check />标记达成
                      </button>
                    </>
                  )}
                  {activeGoal.status === "paused" && (
                    <>
                      <button
                        type="button"
                        className="btn ghost sm"
                        onClick={() => void transitionGoal(activeGoal, "reopen")}
                      >
                        <Reopen />继续推进
                      </button>
                      <button
                        type="button"
                        className="btn primary sm"
                        onClick={() => void transitionGoal(activeGoal, "complete")}
                      >
                        <Check />标记达成
                      </button>
                    </>
                  )}
                  {(activeGoal.status === "completed" || activeGoal.status === "archived") && (
                    <button
                      type="button"
                      className="btn ghost sm"
                      onClick={() => void transitionGoal(activeGoal, "reopen")}
                    >
                      <Reopen />重新激活
                    </button>
                  )}
                  {activeGoal.status !== "archived" && (
                    <button
                      type="button"
                      className="icon-btn sm"
                      title="归档目标"
                      aria-label="归档目标"
                      onClick={() => void transitionGoal(activeGoal, "archive")}
                    >
                      <Archive />
                    </button>
                  )}
                </div>
              </div>

              {activeGoal.summary && <p className="goal-summary-text">{activeGoal.summary}</p>}

              <div className="goal-progress-card">
                <div className="gp-top">
                  <div>
                    <span className="gp-label">
                      综合推进度{activeGoal.progress_pct !== null ? "（手动指定）" : "（自动汇总）"}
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
              {activeGoal.milestones.length > 0 && (
                <ul className="milestone-list">
                  {activeGoal.milestones.map((ms) => (
                    <li key={ms.id} className="milestone-row" data-done={ms.done}>
                      <Checkbox
                        checked={ms.done}
                        onChange={() => void toggleGoalMilestone(activeGoal, ms.id)}
                        label={ms.done ? `取消完成 ${ms.title}` : `完成里程碑 ${ms.title}`}
                      />
                      <span className="ms-title">{ms.title}</span>
                      {ms.target_date && <span className="ms-date">{dayLabel(ms.target_date)}</span>}
                      <button
                        type="button"
                        className="row-delete"
                        aria-label={`移除里程碑 ${ms.title}`}
                        onClick={() => void removeGoalMilestone(activeGoal, ms.id)}
                      >
                        <Trash />
                      </button>
                    </li>
                  ))}
                </ul>
              )}
              <form className="inline-add-row milestone-add" onSubmit={handleAddMilestone}>
                <Plus />
                <input
                  value={msTitle}
                  onChange={(e) => setMsTitle(e.target.value)}
                  placeholder="添加关键节点或验收里程碑…"
                  aria-label="新里程碑标题"
                />
                <input
                  type="date"
                  value={msDate}
                  onChange={(e) => setMsDate(e.target.value)}
                  aria-label="里程碑目标日期"
                />
                {msTitle.trim() && (
                  <button type="submit" className="btn ghost sm">
                    添加
                  </button>
                )}
              </form>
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
              {linkedTracking.length > 0 && (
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
              <form className="inline-add-row" onSubmit={handleAddLinkedTrack}>
                <Plus />
                <input
                  value={newTrackTitle}
                  onChange={(e) => setNewTrackTitle(e.target.value)}
                  placeholder="在该目标下建立新的跟踪事项，回车保存…"
                />
              </form>
            </section>

            <section className="detail-section">
              <div className="section-head">
                <h3>
                  关联待办清单
                  <span>
                    {activeGoal.stats.todos_done}/{activeGoal.stats.todos_total}
                  </span>
                </h3>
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
                  placeholder="添加归属该目标的具体待办，回车保存…"
                />
              </form>
            </section>
          </div>
        )}
      </div>
    </section>
  );
}
