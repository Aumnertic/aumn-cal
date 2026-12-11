import { createContext, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { animate, motion, useMotionValue } from "motion/react";
import { getState, setState, useCal } from "../store";
import { displayEvents, openEventEditor, openTodoEditor, resizeEvent, scheduleTodo, selectDay, setMode, toggleTodo } from "../actions";
import { addDays, clock, dayOfMonth, durationLabel, getZone, instant, localParts, occurs, today, weekdayLabel } from "../time";
import { isSpanning, packColumns, packSpans, type TimedItem } from "../layout";
import { useNow } from "../useNow";
import { READONLY_SOURCE, type Ev, type Todo } from "../types";
import { Checkbox } from "./Checkbox";
import { DayBadge, useRestDay } from "./DayBadge";
import { BAND, buildAxis, freeGaps, measure, planSegments, type Axis } from "../axis";

const SNAP = 15;
const snap = (minute: number) => Math.max(0, Math.min(24 * 60 - SNAP, Math.floor(minute / SNAP) * SNAP));
const AxisContext = createContext<Axis>(null!);
const useAxis = () => useContext(AxisContext);
const hh = (minute: number) => String(Math.floor(minute / 60)).padStart(2, "0") + ":00";

export function openCard(event: Ev, target: Element) {
  const r = target.getBoundingClientRect();
  setState({ card: { event, rect: { top: r.top, left: r.left, right: r.right, bottom: r.bottom } } });
}

/* ── Event block in the time grid ────────────────────────── */

type Edge = "start" | "end";
const SETTLE = { type: "spring", stiffness: 560, damping: 20, mass: 0.8 } as const;
/** Beyond [min, max] the value keeps moving, but with growing resistance (at most `give` px). */
const rubber = (v: number, min: number, max: number, give = 28) =>
  v < min ? min - give * (1 - Math.exp((v - min) / (give * 2.5)))
  : v > max ? max + give * (1 - Math.exp((max - v) / (give * 2.5)))
  : v;

function EventBlock({ event, day, top: baseTop, height: baseHeight, lane, lanes }: { event: Ev; day: string; top: number; height: number; lane: number; lanes: number }) {
  const selected = useCal((s) => s.card?.event.key === event.key);
  const axis = useAxis();
  const startsHere = event.start.date === day;
  const endsHere = event.end.date === day || (event.end.minute === 0 && event.end.date === addDays(day, 1));
  // Wall-clock minutes of this event within `day` (cross-day parts clamp to the day edges).
  const from = startsHere ? event.start.minute : 0;
  const to = event.end.date === day ? event.end.minute : 1440;
  const resizable = !event.tentative && !event.all_day && event.event_kind === "span" && event.source !== READONLY_SOURCE && getState().authenticated;
  const [preview, setPreview] = useState<{ start: number; end: number } | null>(null);
  const resize = useRef<{ edge: Edge; col: HTMLElement; grab: number; startY: number; moved: boolean } | null>(null);
  const latest = useRef<{ start: number; end: number } | null>(null);
  const suppressClick = useRef(false);

  // Geometry lives in motion values: the dragged edge tracks the pointer 1:1 (no re-render per
  // frame), and every other change — release, save, layout shifts — springs into place.
  const topMv = useMotionValue(baseTop);
  const heightMv = useMotionValue(baseHeight);
  const settle = (top: number, height: number) => {
    animate(topMv, top, SETTLE);
    animate(heightMv, height, SETTLE);
  };
  useEffect(() => {
    if (!resize.current) settle(baseTop, baseHeight);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [baseTop, baseHeight]);

  const height = preview ? Math.max(18, axis.toY(preview.end) - axis.toY(preview.start) - 2) : baseHeight;
  const compact = height < 38;
  const shownStart = preview ? clock(preview.start) : startsHere ? event.start.time : "00:00";
  const shownEnd = preview ? (preview.end >= 1440 ? "24:00" : clock(preview.end)) : event.end.date === day ? event.end.time : "24:00";

  const handle = (edge: Edge) => resizable && (edge === "start" ? startsHere : endsHere) && (
    <span
      className="ev-resize"
      data-edge={edge}
      aria-hidden="true"
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        e.stopPropagation();
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        const col = e.currentTarget.closest(".tg-col") as HTMLElement;
        const edgeY = edge === "end" ? axis.toY(to) : axis.toY(from);
        // Keep the grab offset so the edge doesn't jump to the pointer on the first move.
        resize.current = { edge, col, grab: edgeY - (e.clientY - col.getBoundingClientRect().top), startY: e.clientY, moved: false };
      }}
      onPointerMove={(e) => {
        const r = resize.current;
        if (!r) return;
        if (!r.moved && Math.abs(e.clientY - r.startY) < 3) return;
        r.moved = true;
        const y = e.clientY - r.col.getBoundingClientRect().top + r.grab;
        const minute = Math.max(0, Math.min(1440, Math.round(axis.fromY(y) / SNAP) * SNAP));
        const fromY = axis.toY(from), toY = axis.toY(to);
        // Past the shortest length or the day's edge the edge stretches like rubber: a long pull
        // past midnight, only a slight squish past the minimum (blocks never render under 18px).
        if (r.edge === "end") {
          const minY = Math.max(axis.toY(from + SNAP), fromY + 20);
          const endY = y < minY ? rubber(y, minY, Infinity, 6) : rubber(y, -Infinity, axis.height);
          heightMv.set(endY - fromY - 2);
        } else {
          const maxY = Math.min(axis.toY(to - SNAP), toY - 20);
          const startY = y > maxY ? rubber(y, -Infinity, maxY, 6) : rubber(y, 0, Infinity);
          topMv.set(startY + 1);
          heightMv.set(toY - startY - 2);
        }
        const next = r.edge === "end"
          ? { start: from, end: Math.max(from + SNAP, minute) }
          : { start: Math.min(to - SNAP, minute), end: to };
        const prev = latest.current;
        latest.current = next;
        if (!prev || prev.start !== next.start || prev.end !== next.end) setPreview(next);
      }}
      onPointerUp={(e) => {
        const r = resize.current;
        resize.current = null;
        if (!r?.moved) return;
        e.stopPropagation();
        suppressClick.current = true;
        const p = latest.current;
        latest.current = null;
        setPreview(null);
        if (!p) return settle(baseTop, baseHeight);
        // Spring from wherever the pointer left it onto the snapped slot (with a little overshoot).
        settle(axis.toY(p.start) + 1, Math.max(18, axis.toY(p.end) - axis.toY(p.start) - 2));
        void resizeEvent(event, (p.start - from) * 60_000, (p.end - to) * 60_000);
      }}
      onPointerCancel={() => { resize.current = null; latest.current = null; setPreview(null); settle(baseTop, baseHeight); }}
    />
  );

  return (
    <motion.button
      type="button"
      className="ev-block"
      data-key={event.key}
      data-category={event.category}
      data-tentative={event.tentative}
      data-selected={selected}
      data-compact={compact}
      data-resizing={!!preview}
      style={{
        top: topMv, height: heightMv,
        left: `calc(${(lane / lanes) * 100}% + 2px)`,
        width: `calc(${100 / lanes}% - ${lanes > 1 ? 4 : 8}px)`,
      }}
      initial={{ opacity: 0, scale: 0.96 }}
      animate={{ opacity: 1, scale: event.tentative ? 1 : [1, 1.02, 1] }}
      transition={{ duration: 0.22 }}
      onPointerDown={(e) => e.stopPropagation()}
      onClick={(e) => {
        if (suppressClick.current) { suppressClick.current = false; return; }
        openCard(event, e.currentTarget);
      }}
      aria-label={`${event.title}，${event.start.time}–${event.end.time}${event.tentative ? "，待确认" : ""}`}
    >
      {handle("start")}
      <span className="ev-title">{event.tentative && <span className="ev-badge">待确认</span>}{event.title}</span>
      {(!compact || preview) && <span className="ev-time">{shownStart} – {shownEnd}{preview && ` · ${durationLabel(preview.end - preview.start)}`}</span>}
      {!compact && height > 64 && event.location && <span className="ev-loc">{event.location}</span>}
      {handle("end")}
    </motion.button>
  );
}

function TodoMarker({ todo, top, lane, lanes }: { todo: Todo; top: number; lane: number; lanes: number }) {
  const done = todo.status === "done";
  return (
    <motion.div
      className="todo-marker"
      data-done={done}
      style={{ top, left: `calc(${(lane / lanes) * 100}% + 2px)`, width: `calc(${100 / lanes}% - ${lanes > 1 ? 4 : 8}px)` }}
      initial={{ opacity: 0, x: -4 }}
      animate={{ opacity: 1, x: 0 }}
      onPointerDown={(e) => e.stopPropagation()}
    >
      <Checkbox checked={done} onChange={() => toggleTodo(todo)} label={`完成 ${todo.title}`} />
      <button type="button" onClick={() => openTodoEditor(todo)}>
        <span>{localParts(todo.due_at_ms!).time}</span> {todo.title}
      </button>
    </motion.div>
  );
}

/* ── One day column with drag-to-create + todo drop ──────── */

interface Selection { day: string; start: number; end: number }

function DayColumn({ day, events, todos, selection, onSelect, onExpand }: {
  day: string; events: Ev[]; todos: Todo[]; selection: Selection | null;
  onSelect: (s: Selection | null, commit?: boolean) => void; onExpand: (key: string) => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const drag = useRef<{ anchor: number; y: number; moved: boolean } | null>(null);
  const dragging = useCal((s) => s.draggingTodo);
  const [drop, setDrop] = useState<number | null>(null);
  const axis = useAxis();
  const { toY } = axis;
  const now = useNow();
  const nowMin = localParts(now).minute;
  const current = today();
  const isToday = day === current;
  const restDay = useRestDay(day);

  const placed = useMemo(() => {
    const items: TimedItem[] = [];
    for (const event of events) {
      const start = event.start.date === day ? event.start.minute : 0;
      const end = event.end.date === day ? event.end.minute : 1440;
      items.push({ type: "event", key: event.key, event, start, end: Math.min(1440, Math.max(end, start + 20)) });
    }
    for (const todo of todos) {
      const minute = localParts(todo.due_at_ms!).minute;
      items.push({ type: "todo", key: todo.id, todo, start: minute, end: minute + 30 });
    }
    return packColumns(items);
  }, [events, todos, day]);

  // Meaningful empty time: daytime gaps of an hour or more, from now on.
  const gaps = useMemo(() => {
    if (day < current) return [];
    const from = isToday ? Math.ceil(nowMin / SNAP) * SNAP : 0;
    return freeGaps(placed.map(({ item }) => item), from);
  }, [placed, day, current, isToday, nowMin]);

  const minuteAt = (clientY: number) => axis.fromY(clientY - ref.current!.getBoundingClientRect().top);

  return (
    <div
      ref={ref}
      className="tg-col"
      data-today={isToday}
      data-weekend={restDay}
      onPointerDown={(e) => {
        if (e.button !== 0 || !getState().authenticated) return;
        // Pressing inside a squeezed band opens it up instead of starting a drag there.
        const y = e.clientY - ref.current!.getBoundingClientRect().top;
        const band = axis.segments.find((s) => s.collapsed && y >= s.top && y < s.top + s.height);
        if (band) return onExpand(band.key);
        e.currentTarget.setPointerCapture(e.pointerId);
        drag.current = { anchor: snap(minuteAt(e.clientY)), y: e.clientY, moved: false };
      }}
      onPointerMove={(e) => {
        const d = drag.current;
        if (!d) return;
        if (!d.moved && Math.abs(e.clientY - d.y) < 6) return;
        d.moved = true;
        const current = snap(minuteAt(e.clientY));
        onSelect({ day, start: Math.min(d.anchor, current), end: Math.max(d.anchor, current) + SNAP });
      }}
      onPointerUp={() => {
        const d = drag.current;
        drag.current = null;
        if (d?.moved) onSelect(null, true);
      }}
      onPointerCancel={() => { drag.current = null; onSelect(null); }}
      onDragOver={(e) => {
        if (!dragging) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = "move";
        setDrop(snap(minuteAt(e.clientY)));
      }}
      onDragLeave={() => setDrop(null)}
      onDrop={(e) => {
        e.preventDefault();
        const todo = getState().draggingTodo;
        const minute = snap(minuteAt(e.clientY));
        setDrop(null);
        if (todo) void scheduleTodo(todo, { due_date: null, due_at_ms: instant(day, clock(minute), getZone(), true) });
      }}
    >
      <div className="col-lines" aria-hidden="true">
        {axis.segments.map((seg) => seg.collapsed ? (
          <div key={seg.key} className="col-band" style={{ top: seg.top, height: seg.height }} />
        ) : Array.from({ length: (seg.end - seg.start) / 60 }, (_, i) => {
          const m = seg.start + i * 60;
          return (
            <div key={m}>
              {m > 0 && <i className="hour-line" style={{ top: toY(m) }} />}
              <i className="half-line" style={{ top: toY(m + 30) }} />
            </div>
          );
        }))}
      </div>
      {gaps.map((gap) => {
        const top = toY(gap.start);
        const height = toY(gap.end) - top;
        return (
          <div key={gap.start} className="free-gap" data-dropping={!!dragging} style={{ top, height }}>
            {height >= 44 && (
              <button
                type="button"
                className="free-pill"
                onPointerDown={(e) => e.stopPropagation()}
                onClick={() => void openEventEditor(null, { date: day, start: clock(gap.start), end: clock(gap.end) })}
                title={`用 ${clock(gap.start)}–${clock(gap.end)} 安排一件事`}
              >
                <span className="free-label">空闲 {durationLabel(gap.end - gap.start)}</span>
                <span className="free-cta">安排</span>
              </button>
            )}
          </div>
        );
      })}
      {placed.map(({ item, lane, lanes }) => item.type === "event" ? (
        <EventBlock
          key={item.key}
          event={item.event}
          day={day}
          top={toY(item.start) + 1}
          height={Math.max(18, toY(item.end) - toY(item.start) - 2)}
          lane={lane}
          lanes={lanes}
        />
      ) : (
        <TodoMarker key={item.key} todo={item.todo} top={toY(item.start) + 1} lane={lane} lanes={lanes} />
      ))}
      {selection && selection.day === day && (
        <div className="draft-block" style={{ top: toY(selection.start) + 1, height: Math.max(16, toY(selection.end) - toY(selection.start) - 2) }}>
          <span>{clock(selection.start)} – {selection.end >= 1440 ? "24:00" : clock(selection.end)}</span>
          <small>{durationLabel(selection.end - selection.start)}</small>
        </div>
      )}
      {drop !== null && dragging && (
        <div className="drop-line" style={{ top: toY(drop) }}><span>{clock(drop)} · {dragging.title}</span></div>
      )}
      {isToday && <div className="now-line" style={{ top: toY(nowMin) }} aria-hidden="true" />}
    </div>
  );
}

/* ── All-day row: spanning bars, dated todos, drag across days ─ */

function AllDayRow({ days, spans, dated, onCreate }: {
  days: string[]; spans: ReturnType<typeof packSpans>; dated: Todo[][]; onCreate: (from: number, to: number) => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const drag = useRef<{ anchor: number; x: number; moved: boolean } | null>(null);
  const [range, setRange] = useState<[number, number] | null>(null);
  const [drop, setDrop] = useState<number | null>(null);
  const dragging = useCal((s) => s.draggingTodo);
  const editorDraft = useCal((s) => (s.editor?.kind === "event" && !s.editor.item ? s.editor.draft : undefined));
  const lanes = spans.reduce((max, s) => Math.max(max, s.lane + 1), 0);
  const todoRows = dated.reduce((max, list) => Math.max(max, list.length), 0);

  const colAt = (clientX: number) => {
    const rect = ref.current!.getBoundingClientRect();
    return Math.max(0, Math.min(days.length - 1, Math.floor(((clientX - rect.left) / rect.width) * days.length)));
  };

  // Keep the dragged range highlighted while its editor is open.
  const shown = range ?? (editorDraft?.allDay ? (() => {
    const a = days.indexOf(editorDraft.date);
    const b = days.indexOf(editorDraft.endDate ? addDaysLocal(editorDraft.endDate, -1) : editorDraft.date);
    return a >= 0 || b >= 0 ? [Math.max(0, a), b < 0 ? days.length - 1 : b] as [number, number] : null;
  })() : null);

  return (
    <div
      ref={ref}
      className="allday-grid"
      style={{ gridTemplateRows: `repeat(${lanes + todoRows}, 24px) minmax(8px, auto)` }}
      onPointerDown={(e) => {
        if (e.button !== 0 || !getState().authenticated || (e.target as Element).closest(".bar, .todo-chip")) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        const col = colAt(e.clientX);
        drag.current = { anchor: col, x: e.clientX, moved: false };
      }}
      onPointerMove={(e) => {
        const d = drag.current;
        if (!d) return;
        if (!d.moved && Math.abs(e.clientX - d.x) < 6) return;
        d.moved = true;
        const col = colAt(e.clientX);
        setRange([Math.min(d.anchor, col), Math.max(d.anchor, col)]);
      }}
      onPointerUp={() => {
        const d = drag.current;
        drag.current = null;
        if (d?.moved && range) onCreate(range[0], range[1]);
        setRange(null);
      }}
      onDragOver={(e) => {
        if (!dragging) return;
        e.preventDefault();
        setDrop(colAt(e.clientX));
      }}
      onDragLeave={() => setDrop(null)}
      onDrop={(e) => {
        e.preventDefault();
        const todo = getState().draggingTodo;
        const col = colAt(e.clientX);
        setDrop(null);
        if (todo) void scheduleTodo(todo, { due_date: days[col], due_at_ms: null });
      }}
    >
      {days.map((day, col) => (
        <div key={day} className="allday-cell" style={{ gridColumn: col + 1 }} data-drop={drop === col} />
      ))}
      {shown && <div className="allday-range" style={{ gridColumn: `${shown[0] + 1} / ${shown[1] + 2}` }} />}
      {spans.map((span) => (
        <Bar key={span.event.key} span={span} />
      ))}
      {dated.map((list, col) => list.map((todo, i) => (
        <TodoChip key={todo.id} todo={todo} style={{ gridColumn: col + 1, gridRow: lanes + i + 1 }} />
      )))}
    </div>
  );
}

const addDaysLocal = (key: string, n: number) => new Date(Date.parse(`${key}T00:00:00Z`) + n * 86_400_000).toISOString().slice(0, 10);

export function Bar({ span, style }: { span: ReturnType<typeof packSpans>[number]; style?: React.CSSProperties }) {
  const { event } = span;
  const selected = useCal((s) => s.card?.event.key === event.key);
  return (
    <motion.button
      type="button"
      className="bar"
      data-key={event.key}
      data-category={event.category}
      data-tentative={event.tentative}
      data-selected={selected}
      data-before={span.before}
      data-after={span.after}
      data-timed={!event.all_day && span.first === span.last && event.end_at_ms - event.start_at_ms < 86_400_000}
      style={{ gridColumn: `${span.first + 1} / ${span.last + 2}`, gridRow: span.lane + 1, ...style }}
      initial={{ opacity: 0, scaleX: 0.96 }}
      animate={{ opacity: 1, scaleX: 1 }}
      transition={{ duration: 0.2 }}
      onPointerDown={(e) => e.stopPropagation()}
      onClick={(e) => openCard(event, e.currentTarget)}
    >
      {event.tentative && <span className="ev-badge">待确认</span>}
      <span className="bar-title">{event.title}</span>
      {!event.all_day && <span className="bar-time">{event.start.time}</span>}
    </motion.button>
  );
}

export function TodoChip({ todo, style }: { todo: Todo; style?: React.CSSProperties }) {
  const done = todo.status === "done";
  return (
    <motion.div
      className="todo-chip"
      data-done={done}
      style={style}
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      onPointerDown={(e) => e.stopPropagation()}
    >
      <Checkbox checked={done} onChange={() => toggleTodo(todo)} label={`完成 ${todo.title}`} />
      <button type="button" onClick={() => openTodoEditor(todo)}>{todo.title}</button>
    </motion.div>
  );
}

/* ── The grid ────────────────────────────────────────────── */

export function TimeGrid({ days }: { days: string[] }) {
  const events = useCal((s) => s.events);
  const proposals = useCal((s) => s.eventProposals);
  const todos = useCal((s) => s.todos);
  const direction = useCal((s) => s.direction);
  const selectedDay = useCal((s) => s.day);
  const editor = useCal((s) => s.editor);
  const scroller = useRef<HTMLDivElement>(null);
  const [selection, setSelection] = useState<Selection | null>(null);
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const [avail, setAvail] = useState(0);
  const pageKey = days[0] + days.length;
  const now = today();

  const all = useMemo(() => displayEvents(events, proposals), [events, proposals]);
  const spanning = useMemo(() => all.filter(isSpanning), [all]);
  const spans = useMemo(() => packSpans(spanning, days), [spanning, days]);
  const perDay = useMemo(() => days.map((day) => ({
    events: all.filter((e) => !isSpanning(e) && occurs(e, day)),
    timedTodos: todos.filter((t) => t.due_at_ms !== null && localParts(t.due_at_ms).date === day),
    datedTodos: todos.filter((t) => t.due_date === day && t.due_at_ms === null),
  })), [all, todos, days]);

  // Hours that hold anything on any visible day are never squeezed.
  const busy = useMemo(() => {
    const hours = new Set<number>();
    const mark = (start: number, end: number) => {
      for (let h = Math.floor(start / 60); h * 60 < end && h < 24; h++) hours.add(h);
    };
    days.forEach((day, i) => {
      for (const e of perDay[i].events) mark(e.start.date === day ? e.start.minute : 0, e.end.date === day ? Math.max(e.end.minute, e.start.minute + 1) : 1440);
      for (const t of perDay[i].timedTodos) { const m = localParts(t.due_at_ms!).minute; mark(m, m + 30); }
    });
    if (days.includes(now)) mark(localParts(Date.now()).minute, localParts(Date.now()).minute + 1);
    return hours;
  }, [perDay, days, now]);

  const runs = useMemo(() => planSegments(busy, expanded), [busy, expanded]);

  // Size the hour so the whole day fits the viewport when it can; scroll otherwise.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const observer = new ResizeObserver(([entry]) => setAvail(entry.contentRect.height));
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  const axis = useMemo(() => {
    const { hours, bands } = measure(runs);
    const hour = avail ? Math.max(36, Math.min(64, (avail - bands * BAND - 2) / hours)) : 48;
    return buildAxis(runs, hour);
  }, [runs, avail]);

  const toggle = (key: string) => setExpanded((prev) => {
    const next = new Set(prev);
    if (next.has(key)) next.delete(key);
    else next.add(key);
    return next;
  });

  // Scroll to "now" (or the morning) when the grid first appears or the mode changes.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const minute = days.includes(now) ? localParts(Date.now()).minute - 120 : 7 * 60 + 30;
    el.scrollTop = Math.max(0, axis.toY(minute));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [days.length]);

  // While the editor for a fresh drag is open, keep its range painted on the grid.
  const draft = editor?.kind === "event" && !editor.item && editor.draft && !editor.draft.allDay && editor.draft.start && editor.draft.end
    ? { day: editor.draft.date, start: toMinute(editor.draft.start), end: toMinute(editor.draft.end) || 1440 }
    : null;

  useEffect(() => { if (!editor) setSelection(null); }, [editor]);

  const commit = (sel: Selection) => {
    void openEventEditor(null, { date: sel.day, start: clock(sel.start), end: sel.end >= 1440 ? "23:59" : clock(sel.end) });
  };

  const slide = { initial: { opacity: 0, x: direction * 24 }, animate: { opacity: 1, x: 0 }, transition: { duration: 0.24, ease: [0.2, 0.8, 0.2, 1] as const } };

  return (
    <div className="tg" style={{ "--cols": days.length } as React.CSSProperties}>
      <div className="tg-head">
        <div className="tg-gutter" />
        <motion.div key={pageKey} className="tg-days" {...slide}>
          {days.map((day) => (
            <button
              key={day}
              type="button"
              className="tg-day"
              data-today={day === now}
              data-selected={day === selectedDay && days.length > 1}
              onClick={() => { selectDay(day); setMode("day"); }}
              title="查看这一天"
            >
              <span className="tg-wd">{weekdayLabel(day)}</span>
              <span className="tg-num">{dayOfMonth(day)}</span>
              <DayBadge day={day} />
            </button>
          ))}
        </motion.div>
      </div>
      <div className="tg-allday">
        <div className="tg-gutter"><span>全天</span></div>
        <motion.div key={pageKey} {...slide} className="tg-allday-inner">
          <AllDayRow
            days={days}
            spans={spans}
            dated={perDay.map((d) => d.datedTodos)}
            onCreate={(a, b) => void openEventEditor(null, { date: days[a], endDate: addDaysLocal(days[b], 1), allDay: true })}
          />
        </motion.div>
      </div>
      <div className="tg-scroll" ref={scroller}>
        <AxisContext.Provider value={axis}>
        <motion.div key={pageKey} className="tg-body" style={{ height: axis.height }} {...slide}>
          <div className="tg-rail">
            {axis.segments.map((seg) => seg.collapsed ? (
              <button
                key={seg.key}
                type="button"
                className="rail-band"
                style={{ top: seg.top, height: seg.height }}
                onClick={() => toggle(seg.key)}
                title="展开这段时间"
              >
                {hh(seg.start).slice(0, 2)}–{hh(seg.end).slice(0, 2)}
              </button>
            ) : (
              <div key={seg.key}>
                {seg.collapsible && (
                  <button type="button" className="rail-fold" style={{ top: seg.top + 2 }} onClick={() => toggle(seg.key)} title="收起这段空白">收起</button>
                )}
                {Array.from({ length: (seg.end - seg.start) / 60 }, (_, i) => seg.start + i * 60)
                  .filter((m) => m > 0 && !(seg.collapsible && m === seg.start) && !axis.segments.some((s) => s.collapsed && s.end === m))
                  .map((m) => <span key={m} style={{ top: axis.toY(m) }}>{hh(m)}</span>)}
              </div>
            ))}
          </div>
          <div className="tg-cols">
            {days.map((day, i) => (
              <DayColumn
                key={day}
                day={day}
                events={perDay[i].events}
                todos={perDay[i].timedTodos}
                selection={selection ?? draft}
                onExpand={toggle}
                onSelect={(sel, done) => {
                  if (done) {
                    if (selection) commit(selection);
                  } else setSelection(sel);
                }}
              />
            ))}
          </div>
        </motion.div>
        </AxisContext.Provider>
      </div>
    </div>
  );
}

const toMinute = (time: string) => {
  const [h, m] = time.split(":").map(Number);
  return h * 60 + m;
};
