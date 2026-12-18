import { useEffect, useMemo, useState, type ReactNode } from "react";
import { AnimatePresence, motion } from "motion/react";
import { useCal, setState } from "../store";
import {
  actOnProposal,
  deleteTodo,
  inspectGoal,
  inspectTracking,
  openTodoEditor,
  quickAddTodo,
  setSidebarTab,
  setSurface,
  toggleTodo,
} from "../actions";
import { dayLabel, dueDay, dueLabel, localParts, relativeDay, today } from "../time";
import type { Goal, SidebarTab, Todo, TrackedItem } from "../types";
import { HORIZON_LABEL } from "./categories";
import { Checkbox } from "./Checkbox";
import { ArrowUpRight, Check, ChevronRight, Close, Plus, Target, Timeline, Trash } from "./Icons";

const rowMotion = {
  layout: "position" as const,
  initial: { opacity: 0, y: -4 },
  animate: { opacity: 1, y: 0 },
  exit: { opacity: 0, height: 0, marginTop: 0, marginBottom: 0, transition: { duration: 0.18 } },
  transition: { type: "spring" as const, stiffness: 500, damping: 40 },
};

export function TodoRow({
  todo,
  childrenTodos,
  goalMap,
  trackingMap,
  overdue,
  isSubtask,
}: {
  todo: Todo;
  childrenTodos?: Todo[];
  goalMap?: Map<string, Goal>;
  trackingMap?: Map<string, TrackedItem>;
  overdue?: boolean;
  isSubtask?: boolean;
}) {
  const highlighted = useCal((s) => s.selectedTodoId === todo.id);
  const done = todo.status === "done";
  const detail = dueLabel(todo);
  const subs = childrenTodos ?? [];
  const subsDone = subs.filter((s) => s.status === "done").length;
  const linkedGoal = todo.goal_id ? goalMap?.get(todo.goal_id) : undefined;
  const linkedTrack = todo.tracked_item_id ? trackingMap?.get(todo.tracked_item_id) : undefined;

  return (
    <motion.li {...rowMotion} className={isSubtask ? "todo-item subtask-item" : "todo-item"}>
      <div
        className="todo-row"
        data-todo-id={todo.id}
        data-done={done}
        data-subtask={isSubtask || undefined}
        data-highlighted={highlighted || undefined}
        draggable={!done}
        title={done ? undefined : "拖到日历上排期"}
        onDragStart={(event) => {
          event.dataTransfer.setData("text/plain", todo.title);
          event.dataTransfer.effectAllowed = "move";
          setState({ draggingTodo: todo });
        }}
        onDragEnd={() => setState({ draggingTodo: null })}
      >
        <Checkbox
          checked={done}
          onChange={() => toggleTodo(todo)}
          label={done ? `重新打开 ${todo.title}` : `完成 ${todo.title}`}
        />
        <div className="todo-main-wrap">
          <button type="button" className="todo-main" onClick={() => openTodoEditor(todo)}>
            <span className="todo-title-line">
              {todo.priority >= 3 && !done && <span className="prio-badge urgent">紧急</span>}
              {todo.priority === 0 && !done && <span className="prio-badge low">低</span>}
              <span className="todo-title">{todo.title}</span>
              {subs.length > 0 && (
                <span className="subtask-count">{subsDone}/{subs.length}</span>
              )}
            </span>
            {(detail || (todo.list_slug && todo.list_slug !== "inbox")) && (
              <span className="todo-due" data-overdue={overdue && !done}>
                {detail}
                {detail && todo.list_slug && todo.list_slug !== "inbox" ? " · " : ""}
                {todo.list_slug && todo.list_slug !== "inbox" ? `#${todo.list_slug}` : ""}
              </span>
            )}
          </button>
          {(linkedGoal || linkedTrack) && (
            <div className="todo-links">
              {linkedGoal && (
                <button
                  type="button"
                  className="entity-pill goal"
                  data-category={linkedGoal.category}
                  onClick={() => inspectGoal(linkedGoal.id)}
                  title={`查看关联目标：${linkedGoal.title}`}
                >
                  <Target />
                  <span>{linkedGoal.title}</span>
                </button>
              )}
              {linkedTrack && (
                <button
                  type="button"
                  className="entity-pill tracking"
                  onClick={() => inspectTracking(linkedTrack.id)}
                  title={`查看关联跟踪：${linkedTrack.title}`}
                >
                  <Timeline />
                  <span>{linkedTrack.title}</span>
                </button>
              )}
            </div>
          )}
        </div>
        <div className="row-hover-actions">
          {!isSubtask && !done && (
            <button
              type="button"
              className="row-subadd"
              aria-label={`为 ${todo.title} 添加子任务`}
              title="添加子任务"
              onClick={() =>
                openTodoEditor(null, {
                  parent_id: todo.id,
                  list_slug: todo.list_slug,
                  goal_id: todo.goal_id ?? null,
                  tracked_item_id: todo.tracked_item_id ?? null,
                })
              }
            >
              <Plus />
            </button>
          )}
          <button
            type="button"
            className="row-delete"
            aria-label={`删除 ${todo.title}`}
            title="删除"
            onClick={() => deleteTodo(todo)}
          >
            <Trash />
          </button>
        </div>
      </div>
      {subs.length > 0 && (
        <ul className="subtask-list">
          <AnimatePresence initial={false}>
            {subs.map((sub) => (
              <TodoRow
                key={sub.id}
                todo={sub}
                goalMap={goalMap}
                trackingMap={trackingMap}
                overdue={Boolean(dueDay(sub) && dueDay(sub)! < today())}
                isSubtask
              />
            ))}
          </AnimatePresence>
        </ul>
      )}
    </motion.li>
  );
}

function ProposalTodo({
  todo,
  goalMap,
  trackingMap,
}: {
  todo: Todo;
  goalMap: Map<string, Goal>;
  trackingMap: Map<string, TrackedItem>;
}) {
  const highlighted = useCal((s) => s.selectedTodoId === todo.id);
  const linkedGoal = todo.goal_id ? goalMap.get(todo.goal_id) : undefined;
  const linkedTrack = todo.tracked_item_id ? trackingMap.get(todo.tracked_item_id) : undefined;
  return (
    <motion.li {...rowMotion} className="todo-item">
      <div
        className="todo-row proposal"
        data-todo-id={todo.id}
        data-highlighted={highlighted || undefined}
      >
        <span className="proposal-ring" aria-hidden="true" />
        <div className="todo-main-wrap">
          <div className="todo-main static">
            <span className="todo-title">{todo.title}</span>
            <span className="todo-due">待确认{todo.due_date || todo.due_at_ms ? ` · ${dueLabel(todo)}` : ""}</span>
          </div>
          {(linkedGoal || linkedTrack) && (
            <div className="todo-links">
              {linkedGoal && (
                <button
                  type="button"
                  className="entity-pill goal"
                  data-category={linkedGoal.category}
                  onClick={() => inspectGoal(linkedGoal.id)}
                  title={`查看关联目标：${linkedGoal.title}`}
                >
                  <Target />
                  <span>{linkedGoal.title}</span>
                </button>
              )}
              {linkedTrack && (
                <button
                  type="button"
                  className="entity-pill tracking"
                  onClick={() => inspectTracking(linkedTrack.id)}
                  title={`查看关联跟踪：${linkedTrack.title}`}
                >
                  <Timeline />
                  <span>{linkedTrack.title}</span>
                </button>
              )}
            </div>
          )}
        </div>
        <div className="row-actions">
          <button type="button" className="mini-action" aria-label={`忽略 ${todo.title}`} title="忽略" onClick={() => actOnProposal("todo", todo, "dismiss")}><Close /></button>
          <button type="button" className="mini-action ok" aria-label={`确认 ${todo.title}`} title="确认" onClick={() => actOnProposal("todo", todo, "confirm")}><Check /></button>
        </div>
      </div>
    </motion.li>
  );
}

function Group({ title, count, tone, children }: { title: string; count: number; tone?: string; children: ReactNode }) {
  return (
    <motion.section layout="position" className="todo-group" data-tone={tone}>
      <h3>{title}<span>{count}</span></h3>
      <ul><AnimatePresence initial={false}>{children}</AnimatePresence></ul>
    </motion.section>
  );
}

function TodosSidebarContent() {
  const todos = useCal((s) => s.todos);
  const goals = useCal((s) => s.goals);
  const trackedItems = useCal((s) => s.trackedItems);
  const proposals = useCal((s) => s.todoProposals);
  const selectedTodoId = useCal((s) => s.selectedTodoId);
  const ready = useCal((s) => s.ready);
  const [title, setTitle] = useState("");
  const [listFilter, setListFilter] = useState<string>("all");
  const [busy, setBusy] = useState(false);
  const [showDone, setShowDone] = useState(false);

  const goalMap = useMemo(() => new Map(goals.map((g) => [g.id, g])), [goals]);
  const trackingMap = useMemo(() => new Map(trackedItems.map((t) => [t.id, t])), [trackedItems]);

  useEffect(() => {
    if (!selectedTodoId) return;
    const target = todos.find((t) => t.id === selectedTodoId);
    if (target) {
      if (listFilter !== "all" && target.list_slug !== listFilter) {
        setListFilter("all");
      }
      const root = target.parent_id ? todos.find((p) => p.id === target.parent_id) ?? target : target;
      if ((target.status === "done" || root.status === "done") && !showDone) {
        setShowDone(true);
      }
    }
    const timer = setTimeout(() => {
      const nodes = Array.from(
        document.querySelectorAll<HTMLElement>(`[data-todo-id="${CSS.escape(selectedTodoId)}"]`),
      );
      const visible = nodes.find((el) => el.offsetParent !== null) ?? nodes[0];
      visible?.scrollIntoView({ block: "center", behavior: "smooth" });
    }, 80);
    return () => clearTimeout(timer);
  }, [selectedTodoId, todos, listFilter, showDone]);

  const lists = useMemo(() => {
    const slugs = new Set<string>();
    for (const t of todos) if (t.list_slug) slugs.add(t.list_slug);
    return Array.from(slugs).sort((a, b) => (a === "inbox" ? -1 : b === "inbox" ? 1 : a.localeCompare(b)));
  }, [todos]);

  const { groups, childMap } = useMemo(() => {
    const filtered = listFilter === "all" ? todos : todos.filter((t) => t.list_slug === listFilter);
    const byId = new Set(filtered.map((t) => t.id));
    const children = new Map<string, Todo[]>();
    const roots: Todo[] = [];
    for (const t of filtered) {
      if (t.parent_id && byId.has(t.parent_id)) {
        const arr = children.get(t.parent_id);
        if (arr) arr.push(t);
        else children.set(t.parent_id, [t]);
      } else {
        roots.push(t);
      }
    }
    const now = today();
    const open = roots.filter((t) => t.status === "todo");
    const byDue = (a: Todo, b: Todo) =>
      (a.due_at_ms ?? Date.parse(`${a.due_date}T23:59:00Z`)) -
      (b.due_at_ms ?? Date.parse(`${b.due_date}T23:59:00Z`)) ||
      b.priority - a.priority;

    const doneSorted = roots
      .filter((t) => t.status === "done")
      .sort((a, b) => (b.completed_at_ms ?? 0) - (a.completed_at_ms ?? 0));
    const doneVisible = doneSorted.slice(0, 30);
    if (selectedTodoId) {
      const extraRoot = doneSorted
        .slice(30)
        .find((r) => r.id === selectedTodoId || children.get(r.id)?.some((c) => c.id === selectedTodoId));
      if (extraRoot) doneVisible.push(extraRoot);
    }

    return {
      childMap: children,
      groups: {
        overdue: open.filter((t) => { const d = dueDay(t); return d && d < now; }).sort(byDue),
        today: open.filter((t) => dueDay(t) === now).sort(byDue),
        later: open.filter((t) => { const d = dueDay(t); return d && d > now; }).sort(byDue),
        anytime: open.filter((t) => !dueDay(t)).sort((a, b) => b.priority - a.priority || a.created_at_ms - b.created_at_ms),
        done: doneVisible,
      },
    };
  }, [todos, listFilter, selectedTodoId]);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!title.trim() || busy) return;
    setBusy(true);
    const slug = listFilter !== "all" ? listFilter : undefined;
    if (await quickAddTodo(title, slug ? { list_slug: slug } : undefined)) setTitle("");
    setBusy(false);
  };

  const empty =
    ready &&
    !proposals.length &&
    !groups.overdue.length &&
    !groups.today.length &&
    !groups.later.length &&
    !groups.anytime.length;

  const renderRow = (todo: Todo, overdue?: boolean) => (
    <TodoRow
      key={todo.id}
      todo={todo}
      childrenTodos={childMap.get(todo.id)}
      goalMap={goalMap}
      trackingMap={trackingMap}
      overdue={overdue}
    />
  );

  const doneCount = groups.done.length;
  const openCount =
    groups.overdue.length + groups.today.length + groups.later.length + groups.anytime.length;
  const totalCount = openCount + doneCount;
  const circumference = 43.98;
  const ratio = totalCount > 0 ? doneCount / totalCount : 0;

  return (
    <>
      <div className="todo-top-bar">
        <form className="quick-add" onSubmit={submit}>
          <span className="quick-ring" aria-hidden="true" />
          <input
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            placeholder="添加待办…"
            aria-label="新待办标题"
            disabled={!ready || busy}
            autoComplete="off"
          />
        </form>
        {ready && (
          <div className="progress-badge" aria-label={`已完成 ${doneCount} / ${totalCount}`}>
            <svg className="progress-ring" viewBox="0 0 18 18" aria-hidden="true">
              <circle cx="9" cy="9" r="7" fill="none" stroke="rgba(255,255,255,0.15)" strokeWidth="1.9" />
              <circle
                className="progress-ring-arc"
                cx="9"
                cy="9"
                r="7"
                fill="none"
                stroke="var(--accent)"
                strokeWidth="1.9"
                strokeLinecap="round"
                strokeDasharray={circumference}
                strokeDashoffset={circumference * (1 - ratio)}
              />
            </svg>
            <span>{doneCount} / {totalCount}</span>
          </div>
        )}
      </div>
      {lists.length > 1 && (
        <div className="list-pills" role="tablist" aria-label="待办列表筛选">
          <button
            type="button"
            className="mini-pill"
            aria-selected={listFilter === "all"}
            onClick={() => setListFilter("all")}
          >
            全部
          </button>
          {lists.map((slug) => (
            <button
              key={slug}
              type="button"
              className="mini-pill"
              aria-selected={listFilter === slug}
              onClick={() => setListFilter(slug)}
            >
              {slug === "inbox" ? "收件箱" : `#${slug}`}
            </button>
          ))}
        </div>
      )}
      <div className="todo-scroll">
        {proposals.length > 0 && (
          <Group title="待确认" count={proposals.length} tone="proposal">
            {proposals.map((todo) => (
              <ProposalTodo key={todo.id} todo={todo} goalMap={goalMap} trackingMap={trackingMap} />
            ))}
          </Group>
        )}
        {groups.overdue.length > 0 && (
          <Group title="已逾期" count={groups.overdue.length} tone="danger">
            {groups.overdue.map((todo) => renderRow(todo, true))}
          </Group>
        )}
        {groups.today.length > 0 && (
          <Group title="今天" count={groups.today.length}>
            {groups.today.map((todo) => renderRow(todo))}
          </Group>
        )}
        {groups.later.length > 0 && (
          <Group title="之后" count={groups.later.length}>
            {groups.later.map((todo) => renderRow(todo))}
          </Group>
        )}
        {groups.anytime.length > 0 && (
          <Group title="随时" count={groups.anytime.length}>
            {groups.anytime.map((todo) => renderRow(todo))}
          </Group>
        )}
        {empty && <p className="panel-empty">暂无待办事项</p>}
        {groups.done.length > 0 && (
          <motion.section layout="position" className="todo-group done-group">
            <button type="button" className="group-toggle" aria-expanded={showDone} onClick={() => setShowDone((v) => !v)}>
              <motion.span animate={{ rotate: showDone ? 90 : 0 }} className="caret"><ChevronRight /></motion.span>
              已完成<span>{groups.done.length}</span>
            </button>
            <AnimatePresence initial={false}>
              {showDone && (
                <motion.ul
                  initial={{ height: 0, opacity: 0 }}
                  animate={{ height: "auto", opacity: 1 }}
                  exit={{ height: 0, opacity: 0 }}
                  transition={{ duration: 0.2 }}
                >
                  <AnimatePresence initial={false}>
                    {groups.done.map((todo) => renderRow(todo))}
                  </AnimatePresence>
                </motion.ul>
              )}
            </AnimatePresence>
          </motion.section>
        )}
      </div>
    </>
  );
}

function TrackingSidebarContent() {
  const items = useCal((s) => s.trackedItems);
  const goals = useCal((s) => s.goals);
  const selectedId = useCal((s) => s.selectedTrackingId);
  const ready = useCal((s) => s.ready);

  const goalMap = useMemo(() => new Map(goals.map((g) => [g.id, g])), [goals]);
  const openItems = useMemo(
    () => items.filter((t) => t.status === "active" || t.status === "paused"),
    [items],
  );
  const closedCount = useMemo(
    () => items.filter((t) => t.status === "completed").length,
    [items],
  );

  return (
    <div className="todo-scroll side-readonly-scroll">
      {openItems.length === 0 && ready ? (
        <div className="panel-empty">
          <p>暂无进行中的跟踪事项</p>
        </div>
      ) : (
        <ul className="side-cards">
          {openItems.map((item) => {
            const goal = item.goal_id ? goalMap.get(item.goal_id) : undefined;
            const stamp = localParts(item.last_effective_at_ms ?? item.updated_at_ms);
            return (
              <li key={item.id}>
                <button
                  type="button"
                  className="side-track-card"
                  data-active={selectedId === item.id}
                  data-status={item.status}
                  onClick={() => inspectTracking(item.id, true)}
                >
                  <div className="side-card-top">
                    <span className="status-dot" data-status={item.status} />
                    <strong className="side-card-title">{item.title}</strong>
                    {item.status === "paused" && <span className="side-paused-tag">暂停</span>}
                    <span className="side-seq">#{item.update_count}</span>
                  </div>
                  <p className="side-card-state">{item.current_state || "等待进展"}</p>
                  <div className="side-card-foot">
                    <span>{relativeDay(stamp.date)} {stamp.time}</span>
                    {goal && <span className="side-goal-tag" data-category={goal.category}>{goal.title}</span>}
                  </div>
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {closedCount > 0 && (
        <button
          type="button"
          className="side-more-btn"
          onClick={() => setSurface("tracking")}
        >
          查看全部与 {closedCount} 项已结项记录 <ArrowUpRight />
        </button>
      )}
    </div>
  );
}

function GoalsSidebarContent() {
  const goals = useCal((s) => s.goals);
  const selectedId = useCal((s) => s.selectedGoalId);
  const ready = useCal((s) => s.ready);

  const openGoals = useMemo(
    () => goals.filter((g) => g.status === "active" || g.status === "paused"),
    [goals],
  );
  const completedCount = useMemo(
    () => goals.filter((g) => g.status === "completed").length,
    [goals],
  );
  const archivedCount = useMemo(
    () => goals.filter((g) => g.status === "archived").length,
    [goals],
  );

  return (
    <div className="todo-scroll side-readonly-scroll">
      {openGoals.length === 0 && ready ? (
        <div className="panel-empty">
          <p>暂无进行中的目标</p>
        </div>
      ) : (
        <ul className="side-cards">
          {openGoals.map((goal) => {
            const pct = goal.stats.computed_progress_pct;
            return (
              <li key={goal.id}>
                <button
                  type="button"
                  className="side-goal-card"
                  data-category={goal.category}
                  data-active={selectedId === goal.id}
                  onClick={() => inspectGoal(goal.id, true)}
                >
                  <div className="side-card-top">
                    <i className="cat-dot" />
                    <strong className="side-card-title">{goal.title}</strong>
                    {goal.status === "paused" && <span className="side-paused-tag">暂停</span>}
                    <span className="side-pct">{pct}%</span>
                  </div>
                  <span className="goal-bar">
                    <motion.span initial={false} animate={{ scaleX: pct / 100 }} />
                  </span>
                  <div className="side-card-foot">
                    <span>
                      {HORIZON_LABEL[goal.horizon] ?? goal.horizon}
                      {goal.target_date ? ` · ${dayLabel(goal.target_date)}` : ""}
                    </span>
                    <span>
                      {goal.stats.todos_done}/{goal.stats.todos_total} 待办 · {goal.stats.milestones_done}/{goal.stats.milestones_total} 里程碑
                    </span>
                  </div>
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {(completedCount > 0 || archivedCount > 0) && (
        <button
          type="button"
          className="side-more-btn"
          onClick={() => setSurface("goals")}
        >
          {completedCount > 0
            ? `打开目标面板（含 ${completedCount} 项已达成）`
            : `打开目标面板（含 ${archivedCount} 项已归档）`}{" "}
          <ArrowUpRight />
        </button>
      )}
    </div>
  );
}

export function TodosBoard() {
  return (
    <section className="todos-surface" aria-label="待办面板">
      <TodosSidebarContent />
    </section>
  );
}

export function TodoPanel() {
  const tab = useCal((s) => s.sidebarTab);
  const todos = useCal((s) => s.todos);
  const proposals = useCal((s) => s.todoProposals);
  const trackedItems = useCal((s) => s.trackedItems);
  const goals = useCal((s) => s.goals);

  const openTodoCount = useMemo(
    () => todos.filter((t) => t.status === "todo" && !t.parent_id).length + proposals.length,
    [todos, proposals],
  );
  const activeTrackCount = useMemo(
    () => trackedItems.filter((t) => t.status === "active").length,
    [trackedItems],
  );
  const activeGoalCount = useMemo(
    () => goals.filter((g) => g.status === "active").length,
    [goals],
  );

  const tabs: { value: SidebarTab; label: string; count: number }[] = [
    { value: "todos", label: "待办", count: openTodoCount },
    { value: "tracking", label: "跟踪", count: activeTrackCount },
    { value: "goals", label: "目标", count: activeGoalCount },
  ];

  return (
    <section className="todo-panel" aria-label="侧栏面板">
      <header className="panel-head panel-tabs-head">
        <div className="panel-tabs" role="tablist" aria-label="待办、跟踪与目标切换">
          {tabs.map((t) => (
            <button
              key={t.value}
              type="button"
              role="tab"
              aria-selected={tab === t.value}
              className="panel-tab"
              onClick={() => setSidebarTab(t.value)}
            >
              {tab === t.value && (
                <motion.span
                  layoutId="sidebar-tab-pill"
                  className="panel-tab-pill"
                  transition={{ type: "spring", stiffness: 520, damping: 38 }}
                />
              )}
              <span className="panel-tab-label">
                {t.label}
                {t.count > 0 && <em>{t.count}</em>}
              </span>
            </button>
          ))}
        </div>
        {tab !== "todos" && (
          <button
            type="button"
            className="icon-btn sm"
            title={tab === "tracking" ? "打开完整跟踪面板 (K)" : "打开完整目标面板 (G)"}
            aria-label={tab === "tracking" ? "打开完整跟踪面板" : "打开完整目标面板"}
            onClick={() => setSurface(tab === "tracking" ? "tracking" : "goals")}
          >
            <ArrowUpRight />
          </button>
        )}
      </header>
      {tab === "todos" && <TodosSidebarContent />}
      {tab === "tracking" && <TrackingSidebarContent />}
      {tab === "goals" && <GoalsSidebarContent />}
    </section>
  );
}
