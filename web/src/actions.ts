import { api, ApiError, listen, requestKey } from "./api";
import { getState, setState } from "./store";
import type { CalEvent, EditorState, Ev, EventDraft, Mode, Todo, TodoDraft } from "./types";
import {
  addDays, addMonths, daysFrom, instant, monday, monthStart, setZone, today, toEv, getZone,
} from "./time";

/* ── Data window ─────────────────────────────────────────── */

/** We always load the whole 6-week month grid around the selected day: switching
 *  between day / week / month inside one month never refetches, and the mini
 *  calendar gets its dots for free. */
export const windowKey = (day: string) => monthStart(day);
export const gridDays = (day: string) => daysFrom(monday(monthStart(day)), 42);

export function visibleDays(day: string, mode: Mode) {
  if (mode === "month") return gridDays(day);
  if (mode === "week") return daysFrom(monday(day), 7);
  return [day];
}

let session: AbortController | null = null;
let inflight: AbortController | null = null;
let refreshTimer: ReturnType<typeof setTimeout> | undefined;
let sessionEpoch = 0;

export function queueRefresh(delay = 60) {
  clearTimeout(refreshTimer);
  if (getState().authenticated) refreshTimer = setTimeout(refresh, delay);
}

async function refresh() {
  const { authenticated, day } = getState();
  if (!authenticated) return;
  const epoch = sessionEpoch;
  inflight?.abort();
  const controller = new AbortController();
  inflight = controller;
  const key = windowKey(day);
  const days = gridDays(day);
  const options = { signal: controller.signal };
  try {
    // Padding keeps civil all-day events that originate in a different timezone.
    const from = instant(addDays(days[0], -1), "00:00", getZone(), true);
    const to = instant(addDays(days[41], 2), "00:00", getZone(), true);
    const now = Date.now();
    const [agenda, upcoming, todos, eventProposals, todoProposals] = await Promise.all([
      api<{ events: CalEvent[] }>(`/v1/agenda?from_ms=${from}&to_ms=${to}&include_todos=0`, options),
      api<{ events: CalEvent[] }>(`/v1/agenda?from_ms=${now - 43_200_000}&to_ms=${now + 172_800_000}&include_todos=0`, options),
      api<{ todos: Todo[] }>("/v1/todos", options),
      api<{ events: CalEvent[] }>("/v1/events?status=tentative", options),
      api<{ todos: Todo[] }>("/v1/todos?status=tentative", options),
    ]);
    if (controller.signal.aborted || epoch !== sessionEpoch || !getState().authenticated) return;
    setState({
      ready: true,
      loadedKey: key,
      notice: "",
      events: agenda.events.map(toEv),
      upcoming: upcoming.events.map(toEv),
      // Todos waiting out their undo window stay hidden even if a refresh lands meanwhile.
      todos: todos.todos.filter((todo) => (todo.status === "todo" || todo.status === "done") && !pendingDeletes.has(todo.id)),
      eventProposals: eventProposals.events.map(toEv),
      todoProposals: todoProposals.todos,
    });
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
  clearTimeout(refreshTimer);
  setState({
    authenticated: false, authChecked: true, reloginUrl,
    connection: "offline", ready: false, loadedKey: "", notice,
    events: [], upcoming: [], todos: [], eventProposals: [], todoProposals: [],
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

/* ── Navigation ──────────────────────────────────────────── */

export function selectDay(day: string, direction = 0) {
  const current = getState();
  if (!direction && day !== current.day) direction = day > current.day ? 1 : -1;
  setState({ day, mini: monthStart(day), direction, card: null });
  if (windowKey(day) !== current.loadedKey) queueRefresh(0);
}

export function step(delta: number) {
  const { day, mode } = getState();
  const next = mode === "month" ? addMonths(day, delta) : addDays(day, delta * (mode === "week" ? 7 : 1));
  selectDay(next, delta);
}

export const goToday = () => selectDay(today());
export const setMode = (mode: Mode) => setState({ mode, direction: 0, card: null });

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
  // Occurrences of a recurring series edit the whole series: load the master.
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

export const openTodoEditor = (item: Todo | null, draft?: TodoDraft) => openEditor({ kind: "todo", item, draft });

/** Closing must also drop focus: the exiting modal keeps its input focused during the
 *  fade-out, which would otherwise swallow the next keyboard shortcut. */
export function closeEditor() {
  (document.activeElement as HTMLElement | null)?.blur();
  setState({ editor: null });
}

const resource = (kind: "event" | "todo", id?: string) =>
  `/v1/${kind === "event" ? "events" : "todos"}${id ? `/${encodeURIComponent(id)}` : ""}`;

/** Persist the editor. Returns an error message for the form, or null on success. */
export async function submitEditor(body: Record<string, unknown>, key: string): Promise<string | null> {
  const { editor, authenticated } = getState();
  if (!editor || !authenticated) return null;
  try {
    const { kind, item } = editor;
    if (kind === "event" && editor.confirm && item) {
      const { version, ...patch } = body;
      await api(resource("event", item.id) + "/confirm", { method: "POST", key, body: { version, patch } });
      toast("提案已确认");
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

/** Dragging an edge of a block in the time grid: shift start/end by the given deltas (ms).
 *  Applied optimistically to every visible occurrence; recurring events shift the whole
 *  series by patching the master with the same deltas. */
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
  // Optimistic: flip locally so the row animates into its new group immediately.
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

export async function quickAddTodo(title: string, due?: { due_date?: string | null; due_at_ms?: number | null }) {
  if (!getState().authenticated || !title.trim()) return false;
  try {
    await api(resource("todo"), { method: "POST", key: requestKey(), body: { title: title.trim(), ...due } });
    queueRefresh(0);
    return true;
  } catch (error) {
    report(error);
    return false;
  }
}

/** Dropping a todo on the calendar schedules it: a time slot sets `due_at_ms`, a day sets `due_date`. */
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

/** The backend's todo delete (`cancel`) has no restore, so "undo" works by not
 *  sending it yet: the todo disappears at once, and the request only goes out
 *  when the undo window closes. Undo just cancels the timer. */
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

// Closing the page inside the undo window must not silently drop the delete.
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

/* ── Proposals ───────────────────────────────────────────── */

export async function actOnProposal(kind: "event" | "todo", item: Ev | Todo, action: "confirm" | "dismiss") {
  if (!getState().authenticated) return;
  // Optimistic: confirmed events "settle" in place, dismissed ones fade out.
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

/** Events shown on the calendar: confirmed agenda + pending proposals (deduped). */
export function displayEvents(events: Ev[], proposals: Ev[]) {
  const seen = new Set(events.map((e) => e.id));
  return [...events, ...proposals.filter((p) => !seen.has(p.id))];
}
