import { useEffect, useRef } from "react";
import { AnimatePresence, motion } from "motion/react";
import { setState, useCal } from "../store";
import {
  actOnProposal,
  goToday,
  openEventEditor,
  openTodoEditor,
  selectDay,
  setMode,
  setSurface,
  step,
} from "../actions";
import { addDays, dayOfMonth, eventTime, monday, monthOf, yearOf, weekdayLabel } from "../time";
import type { Mode } from "../types";
import { Check, ChevronLeft, ChevronRight, Close, Inbox, Plus, Target, Timeline } from "./Icons";

const MODES: { value: Mode; label: string; key: string }[] = [
  { value: "day", label: "日", key: "D" },
  { value: "week", label: "周", key: "W" },
  { value: "month", label: "月", key: "M" },
];

function rangeLabel(day: string, mode: Mode) {
  if (mode === "day") return `${weekdayLabel(day)} · ${monthOf(day)} 月 ${dayOfMonth(day)} 日`;
  if (mode === "week") {
    const a = monday(day);
    const b = addDays(a, 6);
    return a.slice(0, 7) === b.slice(0, 7)
      ? `${monthOf(a)} 月 ${dayOfMonth(a)} – ${dayOfMonth(b)} 日`
      : `${monthOf(a)} 月 ${dayOfMonth(a)} 日 – ${monthOf(b)} 月 ${dayOfMonth(b)} 日`;
  }
  return "";
}

function InboxButton() {
  const events = useCal((s) => s.eventProposals);
  const todos = useCal((s) => s.todoProposals);
  const open = useCal((s) => s.inboxOpen);
  const ref = useRef<HTMLDivElement>(null);
  const count = events.filter((e) => e.tentative).length + todos.length;

  useEffect(() => {
    if (!open) return;
    const close = (e: PointerEvent) => { if (!ref.current?.contains(e.target as Node)) setState({ inboxOpen: false }); };
    window.addEventListener("pointerdown", close);
    return () => window.removeEventListener("pointerdown", close);
  }, [open]);

  if (!count && !open) return null;

  const reveal = (key: string, date: string) => {
    setState({ inboxOpen: false });
    selectDay(date);
    setMode("week");
    setTimeout(() => {
      const node = document.querySelector<HTMLElement>(`[data-key="${CSS.escape(key)}"]`);
      node?.scrollIntoView({ block: "center", behavior: "smooth" });
      setTimeout(() => node?.click(), 260);
    }, 320);
  };

  return (
    <div className="inbox" ref={ref}>
      <motion.button
        type="button"
        className="inbox-btn"
        aria-expanded={open}
        onClick={() => setState({ inboxOpen: !open })}
        layout
      >
        <Inbox />
        <motion.span key={count} initial={{ scale: 1.4 }} animate={{ scale: 1 }} className="inbox-count">{count}</motion.span>
        待确认
      </motion.button>
      <AnimatePresence>
        {open && (
          <motion.div
            className="inbox-pop"
            initial={{ opacity: 0, y: -6, scale: 0.98 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: -4, transition: { duration: 0.12 } }}
            transition={{ type: "spring", stiffness: 520, damping: 36 }}
          >
            <div className="inbox-head">
              <span>待确认</span>
              <span>{count}</span>
            </div>
            <ul>
              <AnimatePresence initial={false}>
                {events.filter((e) => e.tentative).map((e) => (
                  <motion.li key={e.key} layout exit={{ opacity: 0, height: 0 }} className="inbox-item" data-category={e.category}>
                    <button type="button" className="inbox-main" onClick={() => reveal(e.key, e.start.date)}>
                      <i />
                      <span>{e.title}</span>
                      <small>{eventTime(e, true)}</small>
                    </button>
                    <button type="button" className="mini-action" title="忽略" aria-label={`忽略 ${e.title}`} onClick={() => actOnProposal("event", e, "dismiss")}><Close /></button>
                    <button type="button" className="mini-action ok" title="确认" aria-label={`确认 ${e.title}`} onClick={() => actOnProposal("event", e, "confirm")}><Check /></button>
                  </motion.li>
                ))}
                {todos.map((t) => (
                  <motion.li key={t.id} layout exit={{ opacity: 0, height: 0 }} className="inbox-item todo">
                    <div className="inbox-main">
                      <i />
                      <span>{t.title}</span>
                      <small>待办</small>
                    </div>
                    <button type="button" className="mini-action" title="忽略" aria-label={`忽略 ${t.title}`} onClick={() => actOnProposal("todo", t, "dismiss")}><Close /></button>
                    <button type="button" className="mini-action ok" title="确认" aria-label={`确认 ${t.title}`} onClick={() => actOnProposal("todo", t, "confirm")}><Check /></button>
                  </motion.li>
                ))}
              </AnimatePresence>
            </ul>
            {!count && <p className="inbox-empty">都处理完了</p>}
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}

export function Toolbar() {
  const day = useCal((s) => s.day);
  const mode = useCal((s) => s.mode);
  const surface = useCal((s) => s.surface);
  const authenticated = useCal((s) => s.authenticated);
  const openTodos = useCal(
    (s) => s.todos.filter((t) => t.status === "todo" && !t.parent_id).length + s.todoProposals.length,
  );
  const doneTodos = useCal(
    (s) => s.todos.filter((t) => t.status === "done" && !t.parent_id).length,
  );
  const totalTodos = useCal(
    (s) => s.todos.filter((t) => (t.status === "todo" || t.status === "done") && !t.parent_id).length,
  );
  const activeTracks = useCal((s) => s.trackedItems.filter((t) => t.status === "active").length);
  const activeGoals = useCal((s) => s.goals.filter((g) => g.status === "active").length);

  const activeView = surface === "calendar" ? mode : surface;
  const canCreate = surface === "calendar" || surface === "todos";

  const handleCreate = () => {
    if (surface === "todos") openTodoEditor(null);
    else if (surface === "calendar") void openEventEditor(null);
  };

  const createLabel = surface === "todos" ? "新建待办" : "新建";
  const createTitle = surface === "todos" ? "新建待办 (C)" : "新建日程 (N)";

  return (
    <header className="toolbar">
      <div className="toolbar-title">
        {surface === "calendar" ? (
          <>
            <h1>
              <motion.span key={`${yearOf(day)}-${monthOf(day)}`} initial={{ opacity: 0, y: 6 }} animate={{ opacity: 1, y: 0 }}>
                {monthOf(day)} 月
              </motion.span>
              <small>{yearOf(day)}</small>
            </h1>
            <span className="toolbar-range">{rangeLabel(day, mode)}</span>
          </>
        ) : surface === "todos" ? (
          <>
            <h1>
              <span>待办清单</span>
            </h1>
            {totalTodos > 0 && (
              <span className="toolbar-range">{doneTodos} / {totalTodos} 已完成</span>
            )}
          </>
        ) : surface === "tracking" ? (
          <>
            <h1>
              <span>事项跟踪</span>
            </h1>
            {activeTracks > 0 && (
              <span className="toolbar-range">{activeTracks} 项进行中</span>
            )}
          </>
        ) : (
          <>
            <h1>
              <span>目标面板</span>
            </h1>
            {activeGoals > 0 && (
              <span className="toolbar-range">{activeGoals} 项进行中</span>
            )}
          </>
        )}
      </div>
      {surface === "calendar" && (
        <div className="toolbar-nav">
          <button type="button" className="btn ghost sm" onClick={goToday} title="回到今天 (T)">今天</button>
          <button type="button" className="icon-btn" onClick={() => step(-1)} aria-label="上一页" title="上一页 (←)"><ChevronLeft /></button>
          <button type="button" className="icon-btn" onClick={() => step(1)} aria-label="下一页" title="下一页 (→)"><ChevronRight /></button>
        </div>
      )}
      <div className="toolbar-end">
        <InboxButton />
        <div className="segmented" role="group" aria-label="视图与面板">
          {MODES.map((m) => (
            <button
              key={m.value}
              type="button"
              aria-pressed={activeView === m.value}
              onClick={() => setMode(m.value)}
              title={`${m.label}视图 (${m.key})`}
            >
              {activeView === m.value && (
                <motion.span
                  layoutId="mode-pill"
                  className="seg-pill"
                  transition={{ type: "spring", stiffness: 500, damping: 38 }}
                />
              )}
              <span className="seg-label">{m.label}</span>
            </button>
          ))}
          <span className="seg-divider" aria-hidden="true" />
          <button
            type="button"
            className="mobile-only-seg"
            aria-pressed={activeView === "todos"}
            onClick={() => setSurface("todos")}
            title="待办清单"
          >
            {activeView === "todos" && (
              <motion.span
                layoutId="mode-pill"
                className="seg-pill"
                transition={{ type: "spring", stiffness: 500, damping: 38 }}
              />
            )}
            <span className="seg-label seg-with-icon">
              <Check />待办{openTodos > 0 && <em>{openTodos}</em>}
            </span>
          </button>
          <button
            type="button"
            aria-pressed={activeView === "tracking"}
            onClick={() => setSurface("tracking")}
            title="跟踪面板 (K)"
          >
            {activeView === "tracking" && (
              <motion.span
                layoutId="mode-pill"
                className="seg-pill"
                transition={{ type: "spring", stiffness: 500, damping: 38 }}
              />
            )}
            <span className="seg-label seg-with-icon">
              <Timeline />跟踪{activeTracks > 0 && <em>{activeTracks}</em>}
            </span>
          </button>
          <button
            type="button"
            aria-pressed={activeView === "goals"}
            onClick={() => setSurface("goals")}
            title="目标面板 (G)"
          >
            {activeView === "goals" && (
              <motion.span
                layoutId="mode-pill"
                className="seg-pill"
                transition={{ type: "spring", stiffness: 500, damping: 38 }}
              />
            )}
            <span className="seg-label seg-with-icon">
              <Target />目标{activeGoals > 0 && <em>{activeGoals}</em>}
            </span>
          </button>
        </div>
        {canCreate && (
          <button
            type="button"
            className="btn primary"
            disabled={!authenticated}
            onClick={handleCreate}
            title={createTitle}
          >
            <Plus />{createLabel}
          </button>
        )}
      </div>
    </header>
  );
}
