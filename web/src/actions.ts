import { api, ApiError, listen, requestKey } from "./api";
import { getState, setState } from "./store";
import type {
  CalEvent,
  EditorState,
  Ev,
  EventDraft,
  Goal,
  GoalDraft,
  Mode,
  SidebarTab,
  Surface,
  Todo,
  TodoDraft,
  TrackedItem,
  TrackedItemDetail,
  TrackedUpdate,
  TrackingDraft,
} from "./types";
import {
  addDays, addMonths, daysFrom, instant, monday, monthStart, setZone, today, toEv, getZone,
} from "./time";

/* ── Data window ─────────────────────────────────────────── */

export const windowKey = (day: string) => monthStart(day);
export const gridDays = (day: string) => daysFrom(monday(monthStart(day)), 42);

export function visibleDays(day: string, mode: Mode) {
  if (mode === "month") return gridDays(day);
  if (mode === "week") return daysFrom(monday(day), 7);
  return [day];
}

let session: AbortController | null = null;
let inflight: AbortController | null = null;
let detailInflight: AbortController | null = null;
let refreshTimer: ReturnType<typeof setTimeout> | undefined;
let sessionEpoch = 0;

export function queueRefresh(delay = 60) {
  clearTimeout(refreshTimer);
  if (getState().authenticated) refreshTimer = setTimeout(refresh, delay);
}

async function refresh() {
  const { authenticated, day, selectedGoalId, selectedTrackingId } = getState();
  if (!authenticated) return;
  const epoch = sessionEpoch;
  inflight?.abort();
  const controller = new AbortController();
  inflight = controller;
  const key = windowKey(day);
  const days = gridDays(day);
  const options = { signal: controller.signal };
  try {
    const from = instant(addDays(days[0], -1), "00:00", getZone(), true);
    const to = instant(addDays(days[41], 2), "00:00", getZone(), true);
    const now = Date.now();
    const [agenda, upcoming, todos, eventProposals, todoProposals, goalsResp, trackingResp] = await Promise.all([
      api<{ events: CalEvent[] }>(`/v1/agenda?from_ms=${from}&to_ms=${to}&include_todos=0`, options),
      api<{ events: CalEvent[] }>(`/v1/agenda?from_ms=${now - 43_200_000}&to_ms=${now + 172_800_000}&include_todos=0`, options),
      api<{ todos: Todo[] }>("/v1/todos", options),
      api<{ events: CalEvent[] }>("/v1/events?status=tentative", options),
      api<{ todos: Todo[] }>("/v1/todos?status=tentative", options),
      api<{ goals: Goal[] }>("/v1/goals?status=all", options),
      api<{ items: TrackedItem[] }>("/v1/tracking?status=all", options),
    ]);
    if (controller.signal.aborted || epoch !== sessionEpoch || !getState().authenticated) return;

    const goals = goalsResp.goals;
    const trackedItems = trackingResp.items.filter((t) => t.status !== "cancelled");
    const nextGoalId =
      selectedGoalId && goals.some((g) => g.id === selectedGoalId)
        ? selectedGoalId
        : (goals.find((g) => g.status === "active") ?? goals[0] ?? null)?.id ?? null;
    const nextTrackingId =
      selectedTrackingId && trackedItems.some((t) => t.id === selectedTrackingId)
        ? selectedTrackingId
        : (trackedItems.find((t) => t.status === "active") ?? trackedItems[0] ?? null)?.id ?? null;

    setState({
      ready: true,
      loadedKey: key,
      notice: "",
      events: agenda.events.map(toEv),
      upcoming: upcoming.events.map(toEv),
      todos: todos.todos.filter((todo) => (todo.status === "todo" || todo.status === "done") && !pendingDeletes.has(todo.id)),
      goals,
      trackedItems,
      selectedGoalId: nextGoalId,
      selectedTrackingId: nextTrackingId,
      eventProposals: eventProposals.events.map(toEv),
      todoProposals: todoProposals.todos,
    });

    if (nextTrackingId) {
      void loadTrackingDetail(nextTrackingId);
    } else {
      setState({ trackingDetail: null });
    }
  } catch (error) {
    if (controller.signal.aborted || epoch !== sessionEpoch || !getState().authenticated) return;
    if (error instanceof ApiError && (error.status === 401 || error.status === 403)) {
      expireSession("登录会话已到期，请重新登录。");
    } else {
      setState({ notice: "暂时无法读取日历，连接恢复后会重新加载。" });
    }
  }
}

/* ── Session ─────────────────────────────────────────────── */

export async function bootstrap() {
  const epoch = ++sessionEpoch;
  try {
    const result = await api<{ timezone: string }>("/v1/agenda?include_todos=0");
    if (epoch !== sessionEpoch) return;
    setZone(result.timezone);
    session?.abort();
    session = new AbortController();
    setState({
      authenticated: true,
      authChecked: true,
      reloginUrl: "/auth/login",
      connection: "retry",
      day: today(),
      mini: monthStart(today()),
      notice: "",
    });
    queueRefresh(0);
    void listen(session.signal, {
      onStatus: (connection) => setState({ connection }),
      onChange: () => queueRefresh(),
      onUnauthorized: () => expireSession("登录会话已到期，请重新登录。"),
    });
  } catch (error) {
    if (epoch !== sessionEpoch) return;
    const unauthorized = error instanceof ApiError && (error.status === 401 || error.status === 403);
    expireSession(
      unauthorized ? "请使用授权邮箱通过 Cloudflare Access 登录。" : "暂时无法连接 Cal，请刷新重试。",
      "/auth/login",
    );
  }
}

export function expireSession(notice = "", reloginUrl = "/auth/login") {
  sessionEpoch++;
  session?.abort();
  inflight?.abort();
  detailInflight?.abort();
  clearTimeout(refreshTimer);
  setState({
    authenticated: false, authChecked: true, reloginUrl,
    connection: "offline", ready: false, loadedKey: "", notice,
    events: [], upcoming: [], todos: [], goals: [], trackedItems: [],
    selectedGoalId: null, selectedTrackingId: null, trackingDetail: null, trackingLoading: false,
    eventProposals: [], todoProposals: [],
    editor: null, card: null, inboxOpen: false, toast: null,
  });
}

export async function logout() {
  await flushPendingDeletes();
  let reloginUrl = "/auth/login?prompt=login";
  try {
    const reply = await api<{ ok: boolean; relogin_url?: string | null }>("/auth/logout", { method: "POST" });
    if (reply.relogin_url) reloginUrl = reply.relogin_url;
  } catch {
    // Clear local state even if the network or session already dropped.
  }
  expireSession("已退出登录，重新进入需再次验证。", reloginUrl);
}

/* ── Navigation & Workspace Surfaces ─────────────────────── */

export function selectDay(day: string, direction = 0) {
  const current = getState();
  if (!direction && day !== current.day) direction = day > current.day ? 1 : -1;
  setState({ day, mini: monthStart(day), direction, surface: "calendar", card: null });
  if (windowKey(day) !== current.loadedKey) queueRefresh(0);
}

export function step(delta: number) {
  const { day, mode, surface } = getState();
  if (surface !== "calendar") setState({ surface: "calendar" });
  const next = mode === "month" ? addMonths(day, delta) : addDays(day, delta * (mode === "week" ? 7 : 1));
  selectDay(next, delta);
}

export const goToday = () => selectDay(today());
export const setMode = (mode: Mode) => setState({ mode, surface: "calendar", direction: 0, card: null });
export const setSurface = (surface: Surface) =>
  setState((s) => ({
    surface,
    card: null,
    sidebarTab:
      surface === "goals"
        ? "goals"
        : surface === "tracking"
        ? "tracking"
        : surface === "todos"
        ? "todos"
        : s.sidebarTab,
  }));
export const setSidebarTab = (sidebarTab: SidebarTab) => setState({ sidebarTab });

export function inspectGoal(goalId: string, openFullPanel = true) {
  setState((s) => ({
    selectedGoalId: goalId,
    sidebarTab: "goals",
    surface: openFullPanel ? "goals" : s.surface,
    card: null,
  }));
}

export function inspectTracking(itemId: string, openFullPanel = true) {
  setState((s) => ({
    selectedTrackingId: itemId,
    sidebarTab: "tracking",
    surface: openFullPanel ? "tracking" : s.surface,
    card: null,
  }));
  void loadTrackingDetail(itemId);
}

/* ── Feedback ────────────────────────────────────────────── */

let toastTimer: ReturnType<typeof setTimeout> | undefined;
export function toast(message: string, undo?: () => void) {
  clearTimeout(toastTimer);
  const id = Date.now();
  setState({ toast: { id, message, undo } });
  toastTimer = setTimeout(() => {
    if (getState().toast?.id === id) setState({ toast: null });
  }, undo ? 8000 : 3200);
}

const report = (error: unknown) => {
  if (error instanceof ApiError && (error.status === 401 || error.status === 403)) {
    expireSession("登录会话已到期，请重新登录。");
    return;
  }
  toast(error instanceof Error ? error.message : "操作失败");
  if (error instanceof ApiError && error.status === 409) queueRefresh(0);
};

/* ── Editing ─────────────────────────────────────────────── */

export function openEditor(editor: EditorState) {
  if (!getState().authenticated) return;
  setState({ editor, card: null, inboxOpen: false });
}

export async function openEventEditor(event: CalEvent | null, draft?: EventDraft, confirm = false) {
  if (!getState().authenticated) return;
  let item = event;
  if (item?.rrule) {
    try {
      item = await api<CalEvent>(`/v1/events/${encodeURIComponent(item.id)}`);
    } catch (error) {
      report(error);
      return;
    }
  }
  openEditor({ kind: "event", item, draft, confirm });
}

export const openTodoEditor = (item: Todo | null, draft?: TodoDraft) =>
  openEditor({ kind: "todo", item, draft });

export const openGoalEditor = (item: Goal | null, draft?: GoalDraft) =>
  openEditor({ kind: "goal", item, draft });

export const openTrackingEditor = (item: TrackedItem | null, draft?: TrackingDraft) =>
  openEditor({ kind: "tracking", item, draft });

export function closeEditor() {
  (document.activeElement as HTMLElement | null)?.blur();
  setState({ editor: null });
}

const resource = (kind: "event" | "todo" | "goal" | "tracking", id?: string) => {
  const seg =
    kind === "event" ? "events" : kind === "todo" ? "todos" : kind === "goal" ? "goals" : "tracking";
  return `/v1/${seg}${id ? `/${encodeURIComponent(id)}` : ""}`;
};

export async function submitEditor(body: Record<string, unknown>, key: string): Promise<string | null> {
  const { editor, authenticated } = getState();
  if (!editor || !authenticated) return null;
  try {
    const { kind, item } = editor;
    if (kind === "event" && editor.confirm && item) {
      const { version, ...patch } = body;
      await api(resource("event", item.id) + "/confirm", { method: "POST", key, body: { version, patch } });
      toast("提案已确认");
    } else if (kind === "goal") {
      const saved = await api<Goal>(resource("goal", item?.id), {
        method: item ? "PATCH" : "POST",
        key,
        body,
      });
      setState({ selectedGoalId: saved.id });
      toast(item ? "目标已更新" : "目标已创建");
    } else if (kind === "tracking") {
      const saved = await api<TrackedItem>(resource("tracking", item?.id), {
        method: item ? "PATCH" : "POST",
        key,
        body,
      });
      setState({ selectedTrackingId: saved.id });
      toast(item ? "跟踪项已更新" : "跟踪项已建立");
    } else {
      await api(resource(kind, item?.id), { method: item ? "PATCH" : "POST", key, body });
      toast(kind === "event" ? "日程已保存" : "待办已保存");
    }
    closeEditor();
    queueRefresh(0);
    return null;
  } catch (error) {
    if (error instanceof ApiError && (error.status === 401 || error.status === 403)) {
      expireSession("登录会话已到期，请重新登录。");
      return null;
    }
    if (error instanceof ApiError && error.status === 409) queueRefresh(0);
    return error instanceof Error ? error.message : "保存失败";
  }
}

export async function cancelEvent(event: CalEvent) {
  if (!getState().authenticated) return;
  const path = resource("event", event.id);
  try {
    const result = await api<CalEvent>(path + "/cancel", { method: "POST", key: requestKey(), body: { version: event.version } });
    setState((s) => ({ editor: null, card: null, events: s.events.filter((e) => e.id !== event.id) }));
    toast("日程已删除", async () => {
      try {
        await api(path + "/restore", {
          method: "POST", body: { version: result.version },
          key: `cal-web:restore:${result.id}:${result.version}`,
        });
        toast("日程已恢复");
      } catch (error) {
        report(error);
      } finally {
        queueRefresh(0);
      }
    });
    queueRefresh(0);
  } catch (error) {
    report(error);
  }
}

export async function resizeEvent(event: Ev, dStart: number, dEnd: number) {
  if (!getState().authenticated || (!dStart && !dEnd)) return;
  const shift = (list: Ev[]) => list.map((e) => (e.id === event.id
    ? toEv({ ...e, start_at_ms: e.start_at_ms + dStart, end_at_ms: e.end_at_ms + dEnd })
    : e));
  setState((s) => ({ card: null, events: shift(s.events), upcoming: shift(s.upcoming) }));
  try {
    const base = event.rrule ? await api<CalEvent>(resource("event", event.id)) : event;
    await api(resource("event", event.id), {
      method: "PATCH", key: requestKey(),
      body: { version: base.version, start_at_ms: base.start_at_ms + dStart, end_at_ms: base.end_at_ms + dEnd, start_date: null, end_date: null },
    });
    toast(event.rrule ? "整个重复系列的时间已调整" : "时间已调整");
  } catch (error) {
    report(error);
  } finally {
    queueRefresh(0);
  }
}

/* ── Todos ───────────────────────────────────────────────── */

export async function toggleTodo(todo: Todo) {
  if (!getState().authenticated) return;
  const done = todo.status === "done";
  setState((s) => ({
    todos: s.todos.map((t) => t.id === todo.id
      ? { ...t, status: done ? "todo" : "done", completed_at_ms: done ? null : Date.now() } : t),
  }));
  try {
    await api(resource("todo", todo.id) + (done ? "/reopen" : "/complete"), { method: "POST", body: { version: todo.version } });
  } catch (error) {
    report(error);
  } finally {
    queueRefresh(0);
  }
}

export async function quickAddTodo(
  title: string,
  extra?: {
    due_date?: string | null;
    due_at_ms?: number | null;
    list_slug?: string;
    parent_id?: string | null;
    goal_id?: string | null;
    tracked_item_id?: string | null;
    priority?: number;
  },
) {
  if (!getState().authenticated || !title.trim()) return false;
  try {
    await api(resource("todo"), { method: "POST", key: requestKey(), body: { title: title.trim(), ...extra } });
    queueRefresh(0);
    return true;
  } catch (error) {
    report(error);
    return false;
  }
}

export async function scheduleTodo(todo: Todo, due: { due_date: string | null; due_at_ms: number | null }) {
  if (!getState().authenticated) return;
  setState((s) => ({ todos: s.todos.map((t) => (t.id === todo.id ? { ...t, ...due } : t)), draggingTodo: null }));
  try {
    await api(resource("todo", todo.id), { method: "PATCH", body: { version: todo.version, ...due } });
    toast(`「${todo.title}」已排期`);
  } catch (error) {
    report(error);
  } finally {
    queueRefresh(0);
  }
}

/* ── Deleting todos (undoable) ───────────────────────────── */

const UNDO_MS = 8000;
const pendingDeletes = new Map<string, { todo: Todo; timer: ReturnType<typeof setTimeout> }>();

async function commitDelete(id: string) {
  const pending = pendingDeletes.get(id);
  if (!pending || !getState().authenticated) return;
  pendingDeletes.delete(id);
  try {
    await api(resource("todo", id) + "/cancel", { method: "POST", body: { version: pending.todo.version } });
  } catch (error) {
    report(error);
  } finally {
    queueRefresh(0);
  }
}

async function flushPendingDeletes() {
  if (!getState().authenticated || pendingDeletes.size === 0) return;
  const items = Array.from(pendingDeletes.entries());
  pendingDeletes.clear();
  await Promise.allSettled(items.map(([id, { todo, timer }]) => {
    clearTimeout(timer);
    return api(resource("todo", id) + "/cancel", { method: "POST", body: { version: todo.version } });
  }));
}

export function deleteTodo(todo: Todo) {
  if (!getState().authenticated) return;
  const timer = setTimeout(() => void commitDelete(todo.id), UNDO_MS);
  pendingDeletes.set(todo.id, { todo, timer });
  setState((s) => ({ todos: s.todos.filter((t) => t.id !== todo.id), editor: s.editor?.item?.id === todo.id ? null : s.editor }));
  toast(`已删除「${todo.title}」`, () => {
    const pending = pendingDeletes.get(todo.id);
    if (!pending) return;
    clearTimeout(pending.timer);
    pendingDeletes.delete(todo.id);
    setState((s) => ({ todos: s.todos.some((t) => t.id === todo.id) ? s.todos : [...s.todos, todo] }));
    queueRefresh(0);
  });
}

addEventListener("pagehide", () => {
  if (!getState().authenticated) return;
  for (const [id, { todo, timer }] of pendingDeletes) {
    clearTimeout(timer);
    void fetch(resource("todo", id) + "/cancel", {
      method: "POST", keepalive: true, credentials: "same-origin",
      headers: { "Content-Type": "application/json", "X-Cal-Request": "1" },
      body: JSON.stringify({ version: todo.version }),
    });
  }
  pendingDeletes.clear();
});

/* ── Goals ───────────────────────────────────────────────── */

export async function quickAddGoal(
  title: string,
  extra?: Partial<Pick<Goal, "category" | "horizon" | "target_date" | "summary">>,
) {
  if (!getState().authenticated || !title.trim()) return false;
  try {
    const created = await api<Goal>(resource("goal"), {
      method: "POST",
      key: requestKey(),
      body: { title: title.trim(), ...extra },
    });
    setState({ selectedGoalId: created.id });
    queueRefresh(0);
    return true;
  } catch (error) {
    report(error);
    return false;
  }
}

export async function transitionGoal(
  goal: Goal,
  action: "complete" | "pause" | "reopen" | "archive",
  reason?: string,
) {
  if (!getState().authenticated) return;
  try {
    await api(resource("goal", goal.id) + "/" + action, {
      method: "POST",
      body: { version: goal.version, reason: reason?.trim() || undefined },
    });
    const labels = {
      complete: "目标已标记达成",
      pause: "目标已暂停",
      reopen: "目标已恢复进行",
      archive: "目标已归档",
    };
    toast(labels[action]);
    queueRefresh(0);
  } catch (error) {
    report(error);
  }
}

export async function toggleGoalMilestone(goal: Goal, milestoneId: string) {
  if (!getState().authenticated) return;
  // Optimistic toggle
  setState((s) => ({
    goals: s.goals.map((g) =>
      g.id === goal.id
        ? {
            ...g,
            milestones: g.milestones.map((m) => (m.id === milestoneId ? { ...m, done: !m.done } : m)),
          }
        : g,
    ),
  }));
  try {
    await api(resource("goal", goal.id) + "/toggle_milestone", {
      method: "POST",
      body: { version: goal.version, milestone_id: milestoneId },
    });
  } catch (error) {
    report(error);
  } finally {
    queueRefresh(0);
  }
}

export async function addGoalMilestone(goal: Goal, title: string, targetDate?: string) {
  if (!getState().authenticated || !title.trim()) return false;
  try {
    const nextMilestones = [
      ...goal.milestones,
      { id: "", title: title.trim(), done: false, target_date: targetDate || null },
    ];
    await api(resource("goal", goal.id), {
      method: "PATCH",
      body: { version: goal.version, milestones: nextMilestones },
    });
    queueRefresh(0);
    return true;
  } catch (error) {
    report(error);
    return false;
  }
}

export async function removeGoalMilestone(goal: Goal, milestoneId: string) {
  if (!getState().authenticated) return;
  try {
    const nextMilestones = goal.milestones.filter((m) => m.id !== milestoneId);
    await api(resource("goal", goal.id), {
      method: "PATCH",
      body: { version: goal.version, milestones: nextMilestones },
    });
    queueRefresh(0);
  } catch (error) {
    report(error);
  }
}

/* ── Tracking ────────────────────────────────────────────── */

export async function loadTrackingDetail(itemId: string, appendCursor?: string) {
  if (!getState().authenticated) return;
  detailInflight?.abort();
  const controller = new AbortController();
  detailInflight = controller;
  setState({ trackingLoading: true });
  try {
    const qs = appendCursor ? `?limit=50&cursor=${encodeURIComponent(appendCursor)}` : "?limit=50";
    const detail = await api<TrackedItemDetail>(`${resource("tracking", itemId)}${qs}`, {
      signal: controller.signal,
    });
    if (controller.signal.aborted || !getState().authenticated) return;
    setState((s) => {
      if (appendCursor && s.trackingDetail?.id === itemId) {
        const seen = new Set(s.trackingDetail.updates.map((u) => u.id));
        const merged: TrackedUpdate[] = [
          ...s.trackingDetail.updates,
          ...detail.updates.filter((u) => !seen.has(u.id)),
        ];
        return {
          trackingLoading: false,
          trackingDetail: { ...detail, updates: merged },
        };
      }
      return { trackingLoading: false, trackingDetail: detail };
    });
  } catch (error) {
    if (controller.signal.aborted || !getState().authenticated) return;
    setState({ trackingLoading: false });
    if (error instanceof ApiError && error.status === 404) {
      setState({ trackingDetail: null });
    } else {
      report(error);
    }
  }
}

export async function quickAddTracking(
  title: string,
  extra?: { goal_id?: string | null; current_state?: string; background?: string },
) {
  if (!getState().authenticated || !title.trim()) return false;
  try {
    const created = await api<TrackedItemDetail>(resource("tracking"), {
      method: "POST",
      key: requestKey(),
      body: { title: title.trim(), ...extra },
    });
    setState({ selectedTrackingId: created.id, trackingDetail: created });
    queueRefresh(0);
    return true;
  } catch (error) {
    report(error);
    return false;
  }
}

export async function appendTrackingUpdate(
  itemId: string,
  payload: {
    current_state: string;
    title?: string;
    description?: string;
    effective_at_ms?: number;
    source_ref?: string;
  },
) {
  if (!getState().authenticated || !payload.current_state.trim()) return false;
  try {
    await api(`${resource("tracking", itemId)}/updates`, {
      method: "POST",
      body: {
        current_state: payload.current_state.trim(),
        title: payload.title?.trim() || undefined,
        description: payload.description?.trim() || "",
        effective_at_ms: payload.effective_at_ms,
        source_kind: "manual",
        source_ref: payload.source_ref?.trim() || undefined,
      },
    });
    toast("已追加跟踪进展");
    queueRefresh(0);
    return true;
  } catch (error) {
    report(error);
    return false;
  }
}

export async function transitionTracking(
  item: TrackedItem,
  action: "complete" | "pause" | "reopen" | "cancel",
  reason?: string,
) {
  if (!getState().authenticated) return;
  try {
    await api(resource("tracking", item.id) + "/" + action, {
      method: "POST",
      body: { version: item.version, reason: reason?.trim() || undefined },
    });
    const labels = {
      complete: "事项已结项",
      pause: "跟踪已暂停",
      reopen: "跟踪已重新开启",
      cancel: "跟踪项已移除",
    };
    toast(labels[action]);
    queueRefresh(0);
  } catch (error) {
    report(error);
  }
}

/* ── Proposals ───────────────────────────────────────────── */

export async function actOnProposal(kind: "event" | "todo", item: Ev | Todo, action: "confirm" | "dismiss") {
  if (!getState().authenticated) return;
  if (kind === "event") {
    setState((s) => ({
      card: null,
      eventProposals: action === "dismiss"
        ? s.eventProposals.filter((e) => e.id !== item.id)
        : s.eventProposals.map((e) => (e.id === item.id ? { ...e, tentative: false, status: "confirmed" } : e)),
    }));
  } else {
    setState((s) => ({ todoProposals: s.todoProposals.filter((t) => t.id !== item.id) }));
  }
  try {
    await api(resource(kind, item.id) + "/" + action, {
      method: "POST", body: { version: item.version },
      key: `cal-web:${action}:${kind}:${item.id}:${item.version}`,
    });
    toast(action === "confirm" ? "提案已确认" : "提案已忽略");
  } catch (error) {
    report(error);
  } finally {
    queueRefresh(0);
  }
}

export function displayEvents(events: Ev[], proposals: Ev[]) {
  const seen = new Set(events.map((e) => e.id));
  return [...events, ...proposals.filter((p) => !seen.has(p.id))];
}
