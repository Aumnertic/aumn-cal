import { useEffect, useRef } from "react";
import { AnimatePresence, motion } from "motion/react";
import { setState, useCal } from "../store";
import { actOnProposal, goToday, openEventEditor, selectDay, setMode, step } from "../actions";
import { addDays, dayOfMonth, eventTime, monday, monthOf, yearOf, weekdayLabel } from "../time";
import type { Mode } from "../types";
import { Check, ChevronLeft, ChevronRight, Close, Inbox, Plus } from "./Icons";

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

  /** Jump to the proposal on the calendar and pop its card open in place. */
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
            <p className="inbox-hint">来自 Agent 的提案，确认后才会进入日历与待办。</p>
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
  const authenticated = useCal((s) => s.authenticated);

  return (
    <header className="toolbar">
      <div className="toolbar-title">
        <h1>
          <motion.span key={`${yearOf(day)}-${monthOf(day)}`} initial={{ opacity: 0, y: 6 }} animate={{ opacity: 1, y: 0 }}>
            {monthOf(day)} 月
          </motion.span>
          <small>{yearOf(day)}</small>
        </h1>
        <span className="toolbar-range">{rangeLabel(day, mode)}</span>
      </div>
      <div className="toolbar-nav">
        <button type="button" className="btn ghost sm" onClick={goToday} title="回到今天 (T)">今天</button>
        <button type="button" className="icon-btn" onClick={() => step(-1)} aria-label="上一页" title="上一页 (←)"><ChevronLeft /></button>
        <button type="button" className="icon-btn" onClick={() => step(1)} aria-label="下一页" title="下一页 (→)"><ChevronRight /></button>
      </div>
      <div className="toolbar-end">
        <InboxButton />
        <div className="segmented" role="group" aria-label="视图">
          {MODES.map((m) => (
            <button key={m.value} type="button" aria-pressed={mode === m.value} onClick={() => setMode(m.value)} title={`${m.label} (${m.key})`}>
              {mode === m.value && <motion.span layoutId="mode-pill" className="seg-pill" transition={{ type: "spring", stiffness: 500, damping: 38 }} />}
              <span className="seg-label">{m.label}</span>
            </button>
          ))}
        </div>
        <button type="button" className="btn primary" disabled={!authenticated} onClick={() => void openEventEditor(null)} title="新建日程 (N)">
          <Plus />新建
        </button>
      </div>
    </header>
  );
}
