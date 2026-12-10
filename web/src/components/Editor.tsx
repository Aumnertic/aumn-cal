import { useEffect, useMemo, useRef, useState } from "react";
import { AnimatePresence, motion } from "motion/react";
import { getState, useCal } from "../store";
import { cancelEvent, closeEditor, deleteTodo, submitEditor, transitionGoal, transitionTracking } from "../actions";
import { requestKey } from "../api";
import { addDays, getZone, instant, localParts } from "../time";
import type { CalEvent, Category, EditorState, Goal, Horizon, Todo, TrackedItem } from "../types";
import { CATEGORIES, HORIZONS, PRIORITIES } from "./categories";
import { Close, Trash } from "./Icons";

interface EventForm {
  title: string; category: Category; allDay: boolean;
  startDate: string; startTime: string; endDate: string; endTime: string;
  location: string; notes: string;
}
interface TodoForm {
  title: string;
  dueDate: string;
  dueTime: string;
  listSlug: string;
  parentId: string;
  goalId: string;
  trackedItemId: string;
  priority: number;
  notes: string;
}
interface GoalForm {
  title: string;
  category: Category;
  horizon: Horizon;
  targetDate: string;
  priority: number;
  progressMode: "auto" | "manual";
  progressPct: number;
  summary: string;
}
interface TrackingForm {
  title: string;
  currentState: string;
  background: string;
  priority: number;
  goalId: string;
  eventId: string;
  todoId: string;
  refsText: string;
}

const stamp = (date: string, time: string) => Date.parse(`${date}T${time || "00:00"}:00Z`);

function initialEvent(editor: Extract<EditorState, { kind: "event" }>): { form: EventForm; zone: string } {
  const { item, draft } = editor;
  const zone = item?.timezone || getZone();
  const start = item && !item.all_day ? localParts(item.start_at_ms, zone) : null;
  const end = item && !item.all_day ? localParts(item.end_at_ms, zone) : null;
  const day = getState().day;
  return {
    zone,
    form: {
      title: item?.title ?? "",
      category: (item?.category ?? "general") as Category,
      allDay: item?.all_day ?? draft?.allDay ?? false,
      startDate: start?.date ?? item?.start_date ?? draft?.date ?? day,
      endDate: end?.date ?? item?.end_date ?? draft?.endDate ?? draft?.date ?? day,
      startTime: start?.time ?? draft?.start ?? "09:00",
      endTime: end?.time ?? draft?.end ?? "10:00",
      location: item?.location ?? "",
      notes: item?.description ?? "",
    },
  };
}

function initialTodo(editor: Extract<EditorState, { kind: "todo" }>): TodoForm {
  const { item, draft } = editor;
  const due = item?.due_at_ms != null ? localParts(item.due_at_ms) : null;
  return {
    title: item?.title ?? "",
    dueDate: due?.date ?? item?.due_date ?? draft?.due_date ?? "",
    dueTime: due?.time ?? "",
    listSlug: item?.list_slug ?? draft?.list_slug ?? "inbox",
    parentId: item?.parent_id ?? draft?.parent_id ?? "",
    goalId: item?.goal_id ?? draft?.goal_id ?? "",
    trackedItemId: item?.tracked_item_id ?? draft?.tracked_item_id ?? "",
    priority: item?.priority ?? draft?.priority ?? 2,
    notes: item?.notes ?? "",
  };
}

function initialGoal(editor: Extract<EditorState, { kind: "goal" }>): GoalForm {
  const { item, draft } = editor;
  return {
    title: item?.title ?? "",
    category: (item?.category ?? draft?.category ?? "general") as Category,
    horizon: (item?.horizon ?? draft?.horizon ?? "quarter") as Horizon,
    targetDate: item?.target_date ?? draft?.target_date ?? "",
    priority: item?.priority ?? 2,
    progressMode: item?.progress_pct != null ? "manual" : "auto",
    progressPct: item?.progress_pct ?? item?.stats.computed_progress_pct ?? 0,
    summary: item?.summary ?? "",
  };
}

function initialTracking(editor: Extract<EditorState, { kind: "tracking" }>): TrackingForm {
  const { item, draft } = editor;
  return {
    title: item?.title ?? "",
    currentState: item?.current_state ?? "",
    background: item?.background ?? "",
    priority: item?.priority ?? 2,
    goalId: item?.goal_id ?? draft?.goal_id ?? "",
    eventId: item?.event_id ?? draft?.event_id ?? "",
    todoId: item?.todo_id ?? draft?.todo_id ?? "",
    refsText: item?.refs.join("\n") ?? "",
  };
}

function eventBody(form: EventForm, item: CalEvent | null, zone: string) {
  const title = form.title.trim();
  if (!title) throw new Error("请输入标题。");
  const body: Record<string, unknown> = {
    title, timezone: zone, category: form.category, description: form.notes,
    location: form.location.trim() || null, all_day: form.allDay,
  };
  if (item) body.version = item.version;
  if (form.allDay) {
    if (form.endDate <= form.startDate) throw new Error("结束日期需要晚于开始日期。");
    Object.assign(body, { start_date: form.startDate, end_date: form.endDate, start_at_ms: null, end_at_ms: null });
  } else {
    const was = item && !item.all_day ? { s: localParts(item.start_at_ms, zone), e: localParts(item.end_at_ms, zone) } : null;
    const startMs = was && was.s.date === form.startDate && was.s.time === form.startTime ? item!.start_at_ms : instant(form.startDate, form.startTime, zone);
    const endMs = was && was.e.date === form.endDate && was.e.time === form.endTime ? item!.end_at_ms : instant(form.endDate, form.endTime, zone);
    const span = !item || item.event_kind === "span";
    if (endMs < startMs || (span && endMs === startMs)) throw new Error("结束时间需要晚于开始时间。");
    Object.assign(body, { start_at_ms: startMs, end_at_ms: endMs, start_date: null, end_date: null });
  }
  return body;
}

function todoBody(form: TodoForm, item: Todo | null) {
  const title = form.title.trim();
  if (!title) throw new Error("请输入标题。");
  if (form.dueTime && !form.dueDate) throw new Error("选择截止时间时也要填写截止日期。");
  const listSlug = form.listSlug.trim() || "inbox";
  const body: Record<string, unknown> = {
    title,
    notes: form.notes,
    list_slug: listSlug,
    parent_id: form.parentId || null,
    goal_id: form.goalId || null,
    tracked_item_id: form.trackedItemId || null,
    priority: form.priority,
  };
  if (item) body.version = item.version;
  if (form.dueDate && form.dueTime) {
    const was = item?.due_at_ms != null ? localParts(item.due_at_ms) : null;
    body.due_at_ms = was && was.date === form.dueDate && was.time === form.dueTime ? item!.due_at_ms : instant(form.dueDate, form.dueTime);
    body.due_date = null;
  } else {
    body.due_at_ms = null;
    body.due_date = form.dueDate || null;
  }
  return body;
}

function goalBody(form: GoalForm, item: Goal | null) {
  const title = form.title.trim();
  if (!title) throw new Error("请输入目标标题。");
  const body: Record<string, unknown> = {
    title,
    category: form.category,
    horizon: form.horizon,
    target_date: form.targetDate || null,
    priority: form.priority,
    progress_pct: form.progressMode === "manual" ? Math.max(0, Math.min(100, Math.round(form.progressPct))) : null,
    summary: form.summary,
  };
  if (item) body.version = item.version;
  return body;
}

function trackingBody(form: TrackingForm, item: TrackedItem | null) {
  const title = form.title.trim();
  if (!title) throw new Error("请输入跟踪事项标题。");
  const refs = form.refsText
    .split(/\r?\n|,/)
    .map((s) => s.trim())
    .filter(Boolean);
  const body: Record<string, unknown> = {
    title,
    background: form.background,
    priority: form.priority,
    goal_id: form.goalId || null,
    event_id: form.eventId || null,
    todo_id: form.todoId || null,
    refs,
  };
  if (item) {
    body.version = item.version;
  } else if (form.currentState.trim()) {
    body.current_state = form.currentState.trim();
  }
  return body;
}

function EditorBody({ editor }: { editor: EditorState }) {
  const goals = useCal((s) => s.goals);
  const todos = useCal((s) => s.todos);
  const trackedItems = useCal((s) => s.trackedItems);
  const events = useCal((s) => s.events);

  const initial = useMemo(() => (editor.kind === "event" ? initialEvent(editor) : null), [editor]);
  const [ev, setEv] = useState<EventForm | null>(initial?.form ?? null);
  const [todo, setTodo] = useState<TodoForm | null>(editor.kind === "todo" ? initialTodo(editor) : null);
  const [goal, setGoal] = useState<GoalForm | null>(editor.kind === "goal" ? initialGoal(editor) : null);
  const [trk, setTrk] = useState<TrackingForm | null>(editor.kind === "tracking" ? initialTracking(editor) : null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const keyRef = useRef<{ body: string; key: string } | null>(null);
  const titleRef = useRef<HTMLInputElement>(null);

  useEffect(() => { titleRef.current?.focus(); }, []);

  const item = editor.item;
  const confirming = editor.kind === "event" && editor.confirm;
  const heading =
    editor.kind === "event"
      ? confirming ? "修改并确认" : item ? (item as CalEvent).rrule ? "编辑重复日程" : "编辑日程" : "新建日程"
      : editor.kind === "todo"
      ? item ? "编辑待办" : "新建待办"
      : editor.kind === "goal"
      ? item ? "编辑目标" : "设定新目标"
      : item ? "编辑跟踪事项" : "建立跟踪事项";

  const hasSubtasks = useMemo(
    () => Boolean(editor.kind === "todo" && item && todos.some((t) => t.parent_id === item.id)),
    [editor.kind, item, todos],
  );

  const topLevelTodos = useMemo(() => {
    const curList = todo?.listSlug.trim() || "inbox";
    return todos.filter(
      (t) =>
        !t.parent_id &&
        t.id !== item?.id &&
        t.list_slug === curList &&
        (t.status === "todo" || t.id === todo?.parentId),
    );
  }, [todos, todo?.listSlug, todo?.parentId, item?.id]);

  const uniqueEvents = useMemo(() => {
    const seen = new Set<string>();
    return events.filter((e) => {
      if (seen.has(e.id)) return false;
      seen.add(e.id);
      return true;
    });
  }, [events]);

  const setStart = (patch: Partial<EventForm>) => setEv((form) => {
    if (!form) return form;
    const next = { ...form, ...patch };
    const before = stamp(form.startDate, form.allDay ? "00:00" : form.startTime);
    const after = stamp(next.startDate, next.allDay ? "00:00" : next.startTime);
    const end = stamp(form.endDate, form.allDay ? "00:00" : form.endTime);
    if ([before, after, end].every(Number.isFinite)) {
      const moved = new Date(end + after - before).toISOString();
      next.endDate = moved.slice(0, 10);
      if (!next.allDay) next.endTime = moved.slice(11, 16);
    }
    return next;
  });

  const submit = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (busy) return;
    setError("");
    let body: Record<string, unknown>;
    try {
      body =
        editor.kind === "event"
          ? eventBody(ev!, item as CalEvent | null, initial!.zone)
          : editor.kind === "todo"
          ? todoBody(todo!, item as Todo | null)
          : editor.kind === "goal"
          ? goalBody(goal!, item as Goal | null)
          : trackingBody(trk!, item as TrackedItem | null);
    } catch (err) {
      setError((err as Error).message);
      return;
    }
    const serialized = JSON.stringify(body);
    if (keyRef.current?.body !== serialized) keyRef.current = { body: serialized, key: requestKey() };
    setBusy(true);
    const message = await submitEditor(body, keyRef.current.key);
    setBusy(false);
    if (message) setError(message);
  };

  const titleValue =
    editor.kind === "event" ? ev!.title : editor.kind === "todo" ? todo!.title : editor.kind === "goal" ? goal!.title : trk!.title;

  const setTitle = (val: string) => {
    if (editor.kind === "event") setEv({ ...ev!, title: val });
    else if (editor.kind === "todo") setTodo({ ...todo!, title: val });
    else if (editor.kind === "goal") setGoal({ ...goal!, title: val });
    else setTrk({ ...trk!, title: val });
  };

  return (
    <form
      className="editor"
      onSubmit={submit}
      onKeyDown={(e) => {
        if (e.key === "Escape") { e.preventDefault(); closeEditor(); }
        if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); void submit(); }
      }}
    >
      <header className="editor-head">
        <h2>{heading}</h2>
        <button type="button" className="icon-btn" aria-label="关闭" onClick={closeEditor}><Close /></button>
      </header>
      <div className="editor-content">
        <input
          ref={titleRef}
          className="title-input"
          placeholder={
            editor.kind === "event"
              ? "日程标题"
              : editor.kind === "todo"
              ? "要做什么？"
              : editor.kind === "goal"
              ? "想要达成什么目标？"
              : "要持续跟进什么事项？"
          }
          value={titleValue}
          onChange={(e) => setTitle(e.target.value)}
          aria-label="标题"
        />

        {editor.kind === "event" && ev && (
          <>
            <div className="chips" role="radiogroup" aria-label="分类">
              {CATEGORIES.map((c) => (
                <button
                  key={c.value}
                  type="button"
                  role="radio"
                  aria-checked={ev.category === c.value}
                  className="chip"
                  data-category={c.value}
                  onClick={() => setEv({ ...ev, category: c.value })}
                >
                  <i />{c.label}
                </button>
              ))}
            </div>
            <div className="time-fields">
              <label className="time-line" data-allday={ev.allDay}>
                <span>开始</span>
                <input type="date" aria-label="开始日期" value={ev.startDate} onChange={(e) => setStart({ startDate: e.target.value })} required />
                {!ev.allDay && <input type="time" aria-label="开始时间" value={ev.startTime} onChange={(e) => setStart({ startTime: e.target.value })} required />}
              </label>
              <label className="time-line" data-allday={ev.allDay}>
                <span>结束</span>
                <input type="date" aria-label={ev.allDay ? "结束日期（不含当天）" : "结束日期"} value={ev.endDate} onChange={(e) => setEv({ ...ev, endDate: e.target.value })} required />
                {!ev.allDay && <input type="time" aria-label="结束时间" value={ev.endTime} onChange={(e) => setEv({ ...ev, endTime: e.target.value })} required />}
              </label>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={ev.allDay}
                onChange={(e) => {
                  const allDay = e.target.checked;
                  const endDate = allDay && ev.endDate <= ev.startDate ? addDays(ev.startDate, 1) : ev.endDate;
                  setEv({ ...ev, allDay, endDate });
                }}
              />
              <span className="track"><motion.span layout className="thumb" transition={{ type: "spring", stiffness: 600, damping: 35 }} /></span>
              全天
            </label>
            <label className="field">
              <span>地点</span>
              <input value={ev.location} onChange={(e) => setEv({ ...ev, location: e.target.value })} placeholder="添加地点" />
            </label>
            <label className="field">
              <span>备注</span>
              <textarea rows={3} value={ev.notes} onChange={(e) => setEv({ ...ev, notes: e.target.value })} placeholder="添加备注" />
            </label>
            <p className="editor-meta">{(item as CalEvent | null)?.rrule ? "修改会应用到整个系列 · " : ""}{initial!.zone}</p>
          </>
        )}

        {editor.kind === "todo" && todo && (
          <>
            <div className="field-row">
              <label className="field">
                <span>截止日期</span>
                <input type="date" value={todo.dueDate} onChange={(e) => setTodo({ ...todo, dueDate: e.target.value })} />
              </label>
              <label className="field">
                <span>时间（可选）</span>
                <input type="time" value={todo.dueTime} onChange={(e) => setTodo({ ...todo, dueTime: e.target.value })} />
              </label>
            </div>
            <div className="field-row">
              <label className="field">
                <span>优先级</span>
                <select
                  value={todo.priority}
                  onChange={(e) => setTodo({ ...todo, priority: Number(e.target.value) })}
                >
                  {PRIORITIES.map((p) => (
                    <option key={p.value} value={p.value}>{p.label}</option>
                  ))}
                </select>
              </label>
              <label className="field">
                <span>列表分组</span>
                <input
                  value={todo.listSlug}
                  disabled={hasSubtasks}
                  title={hasSubtasks ? "包含子任务的待办需保持在当前列表顶级" : undefined}
                  onChange={(e) => {
                    const nextSlug = e.target.value;
                    const normalized = nextSlug.trim() || "inbox";
                    const curParent = todo.parentId ? todos.find((p) => p.id === todo.parentId) : undefined;
                    setTodo({
                      ...todo,
                      listSlug: nextSlug,
                      parentId: curParent && curParent.list_slug === normalized ? todo.parentId : "",
                    });
                  }}
                  placeholder="inbox"
                />
              </label>
            </div>
            <div className="field-row">
              <label className="field">
                <span>关联目标</span>
                <select
                  value={todo.goalId}
                  onChange={(e) => setTodo({ ...todo, goalId: e.target.value })}
                >
                  <option value="">不关联目标</option>
                  {goals
                    .filter((g) => g.status !== "archived" || g.id === todo.goalId)
                    .map((g) => (
                      <option key={g.id} value={g.id}>{g.title}</option>
                    ))}
                </select>
              </label>
              <label className="field">
                <span>关联跟踪事项</span>
                <select
                  value={todo.trackedItemId}
                  onChange={(e) => setTodo({ ...todo, trackedItemId: e.target.value })}
                >
                  <option value="">不关联跟踪</option>
                  {trackedItems
                    .filter((t) => t.status !== "cancelled" || t.id === todo.trackedItemId)
                    .map((t) => (
                      <option key={t.id} value={t.id}>{t.title}</option>
                    ))}
                </select>
              </label>
            </div>
            {!hasSubtasks && (topLevelTodos.length > 0 || Boolean(todo.parentId)) && (
              <label className="field">
                <span>父级待办（作为子任务）</span>
                <select
                  value={todo.parentId}
                  onChange={(e) => setTodo({ ...todo, parentId: e.target.value })}
                >
                  <option value="">顶级待办</option>
                  {todo.parentId && !topLevelTodos.some((p) => p.id === todo.parentId) && (
                    <option value={todo.parentId}>当前父级待办 ({todo.parentId})</option>
                  )}
                  {topLevelTodos.map((p) => (
                    <option key={p.id} value={p.id}>{p.title}</option>
                  ))}
                </select>
              </label>
            )}
            <label className="field">
              <span>备注</span>
              <textarea rows={3} value={todo.notes} onChange={(e) => setTodo({ ...todo, notes: e.target.value })} placeholder="添加备注" />
            </label>
          </>
        )}

        {editor.kind === "goal" && goal && (
          <>
            <div className="chips" role="radiogroup" aria-label="目标分类">
              {CATEGORIES.map((c) => (
                <button
                  key={c.value}
                  type="button"
                  role="radio"
                  aria-checked={goal.category === c.value}
                  className="chip"
                  data-category={c.value}
                  onClick={() => setGoal({ ...goal, category: c.value })}
                >
                  <i />{c.label}
                </button>
              ))}
            </div>
            <div className="field-row">
              <label className="field">
                <span>时间周期维度</span>
                <select
                  value={goal.horizon}
                  onChange={(e) => setGoal({ ...goal, horizon: e.target.value as Horizon })}
                >
                  {HORIZONS.map((h) => (
                    <option key={h.value} value={h.value}>{h.label}</option>
                  ))}
                </select>
              </label>
              <label className="field">
                <span>目标达成日期（可选）</span>
                <input
                  type="date"
                  value={goal.targetDate}
                  onChange={(e) => setGoal({ ...goal, targetDate: e.target.value })}
                />
              </label>
            </div>
            <div className="field-row">
              <label className="field">
                <span>优先级</span>
                <select
                  value={goal.priority}
                  onChange={(e) => setGoal({ ...goal, priority: Number(e.target.value) })}
                >
                  {PRIORITIES.map((p) => (
                    <option key={p.value} value={p.value}>{p.label}</option>
                  ))}
                </select>
              </label>
              <label className="field">
                <span>进度计算方式</span>
                <select
                  value={goal.progressMode}
                  onChange={(e) =>
                    setGoal({ ...goal, progressMode: e.target.value as "auto" | "manual" })
                  }
                >
                  <option value="auto">按里程碑 / 待办 / 跟踪自动汇总</option>
                  <option value="manual">手动指定百分比</option>
                </select>
              </label>
            </div>
            {goal.progressMode === "manual" && (
              <label className="field">
                <span>当前手动进度：{goal.progressPct}%</span>
                <input
                  type="range"
                  min={0}
                  max={100}
                  value={goal.progressPct}
                  onChange={(e) => setGoal({ ...goal, progressPct: Number(e.target.value) })}
                />
              </label>
            )}
            <label className="field">
              <span>愿景说明与验收标准</span>
              <textarea
                rows={4}
                value={goal.summary}
                onChange={(e) => setGoal({ ...goal, summary: e.target.value })}
                placeholder="为什么做、达成时应看到什么结果…"
              />
            </label>
          </>
        )}

        {editor.kind === "tracking" && trk && (
          <>
            {!item && (
              <label className="field">
                <span>初始状态结论</span>
                <input
                  value={trk.currentState}
                  onChange={(e) => setTrk({ ...trk, currentState: e.target.value })}
                  placeholder="默认：已建项，等待后续进展"
                />
              </label>
            )}
            <label className="field">
              <span>背景上下文与关注焦点</span>
              <textarea
                rows={3}
                value={trk.background}
                onChange={(e) => setTrk({ ...trk, background: e.target.value })}
                placeholder="说明该事项涉及的群组、关键规则或尚未闭环的疑问…"
              />
            </label>
            <div className="field-row">
              <label className="field">
                <span>归属目标</span>
                <select
                  value={trk.goalId}
                  onChange={(e) => setTrk({ ...trk, goalId: e.target.value })}
                >
                  <option value="">不归属特定目标</option>
                  {goals
                    .filter((g) => g.status !== "archived" || g.id === trk.goalId)
                    .map((g) => (
                      <option key={g.id} value={g.id}>{g.title}</option>
                    ))}
                </select>
              </label>
              <label className="field">
                <span>优先级</span>
                <select
                  value={trk.priority}
                  onChange={(e) => setTrk({ ...trk, priority: Number(e.target.value) })}
                >
                  {PRIORITIES.map((p) => (
                    <option key={p.value} value={p.value}>{p.label}</option>
                  ))}
                </select>
              </label>
            </div>
            <div className="field-row">
              <label className="field">
                <span>关联当前窗口日程（可选）</span>
                <select
                  value={trk.eventId}
                  onChange={(e) => setTrk({ ...trk, eventId: e.target.value })}
                >
                  <option value="">无关联日程</option>
                  {trk.eventId && !uniqueEvents.some((e) => e.id === trk.eventId) && (
                    <option value={trk.eventId}>已关联日程 ({trk.eventId})</option>
                  )}
                  {uniqueEvents.map((e) => (
                    <option key={e.id} value={e.id}>
                      {e.start.date} · {e.title}
                    </option>
                  ))}
                </select>
              </label>
              <label className="field">
                <span>关联主待办（可选）</span>
                <select
                  value={trk.todoId}
                  onChange={(e) => setTrk({ ...trk, todoId: e.target.value })}
                >
                  <option value="">无关联主待办</option>
                  {trk.todoId && !todos.some((t) => t.id === trk.todoId) && (
                    <option value={trk.todoId}>已关联待办 ({trk.todoId})</option>
                  )}
                  {todos.map((t) => (
                    <option key={t.id} value={t.id}>{t.title}</option>
                  ))}
                </select>
              </label>
            </div>
            <label className="field">
              <span>参考链接或路径（每行一条，可选）</span>
              <textarea
                rows={2}
                value={trk.refsText}
                onChange={(e) => setTrk({ ...trk, refsText: e.target.value })}
                placeholder="如 GOAL.md、记忆页或通知链接"
              />
            </label>
          </>
        )}
      </div>
      <footer className="editor-foot">
        <AnimatePresence>
          {error && (
            <motion.p className="form-error" role="alert" initial={{ opacity: 0, y: 4 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0 }}>
              {error}
            </motion.p>
          )}
        </AnimatePresence>
        <div className="editor-actions">
          {editor.kind === "event" && item && !confirming && (
            <button type="button" className="btn danger-ghost" disabled={busy} onClick={() => cancelEvent(item as CalEvent)}><Trash />删除</button>
          )}
          {editor.kind === "todo" && item && (
            <button type="button" className="btn danger-ghost" disabled={busy} onClick={() => deleteTodo(item as Todo)}><Trash />删除</button>
          )}
          {editor.kind === "goal" && item && (
            <button
              type="button"
              className="btn danger-ghost"
              disabled={busy}
              onClick={() => {
                closeEditor();
                void transitionGoal(item as Goal, "archive");
              }}
            >
              <Trash />归档
            </button>
          )}
          {editor.kind === "tracking" && item && (
            <button
              type="button"
              className="btn danger-ghost"
              disabled={busy}
              onClick={() => {
                closeEditor();
                void transitionTracking(item as TrackedItem, "cancel");
              }}
            >
              <Trash />移除
            </button>
          )}
          <span className="kbd-hint">⌘ ↵ 保存</span>
          <button type="button" className="btn ghost" onClick={closeEditor}>取消</button>
          <button type="submit" className="btn primary" disabled={busy}>{confirming ? "确认" : "保存"}</button>
        </div>
      </footer>
    </form>
  );
}

export function Editor() {
  const editor = useCal((s) => s.editor);
  return (
    <AnimatePresence>
      {editor && (
        <motion.div
          className="overlay"
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: 0.16 }}
          onPointerDown={(e) => { if (e.target === e.currentTarget) closeEditor(); }}
        >
          <motion.div
            className="modal"
            role="dialog"
            aria-modal="true"
            initial={{ opacity: 0, scale: 0.96, y: 10 }}
            animate={{ opacity: 1, scale: 1, y: 0 }}
            exit={{ opacity: 0, scale: 0.98, y: 6, transition: { duration: 0.12 } }}
            transition={{ type: "spring", stiffness: 480, damping: 34 }}
          >
            <EditorBody editor={editor} />
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
