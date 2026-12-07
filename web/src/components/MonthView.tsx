import { useEffect, useMemo, useRef, useState } from "react";
import { motion } from "motion/react";
import { getState, useCal } from "../store";
import { displayEvents, gridDays, openEventEditor, scheduleTodo, selectDay, setMode } from "../actions";
import { addDays, dayOfMonth, localParts, today, WEEKDAYS } from "../time";
import { packSpans } from "../layout";
import { Bar, TodoChip } from "./TimeGrid";
import type { Todo } from "../types";

const ROW = 24;
const HEAD = 38;

/** How many item rows fit in one week row, measured from the real height. */
function useRowsThatFit(ref: React.RefObject<HTMLDivElement | null>) {
  const [rows, setRows] = useState(3);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const observer = new ResizeObserver(([entry]) => {
      setRows(Math.max(1, Math.floor((entry.contentRect.height / 6 - HEAD - 4) / ROW)));
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [ref]);
  return rows;
}

export function MonthView() {
  const day = useCal((s) => s.day);
  const events = useCal((s) => s.events);
  const proposals = useCal((s) => s.eventProposals);
  const todos = useCal((s) => s.todos);
  const direction = useCal((s) => s.direction);
  const dragging = useCal((s) => s.draggingTodo);
  const days = useMemo(() => gridDays(day), [day]);
  const weeks = useMemo(() => Array.from({ length: 6 }, (_, i) => days.slice(i * 7, i * 7 + 7)), [days]);
  const all = useMemo(() => displayEvents(events, proposals), [events, proposals]);
  const now = today();
  const month = day.slice(0, 7);

  const drag = useRef<{ anchor: number; x: number; y: number; moved: boolean } | null>(null);
  const [range, setRange] = useState<[number, number] | null>(null);
  const [drop, setDrop] = useState<number | null>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const fit = useRowsThatFit(bodyRef);

  const indexAt = (x: number, y: number) => {
    const cell = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-index]");
    return cell ? Number(cell.dataset.index) : null;
  };

  const todoDay = (t: Todo) => t.due_date ?? (t.due_at_ms !== null ? localParts(t.due_at_ms).date : null);

  return (
    <div className="month">
      <div className="month-head">
        {WEEKDAYS.map((w) => <span key={w}>周{w}</span>)}
      </div>
      <motion.div
        key={month}
        ref={bodyRef}
        className="month-body"
        initial={{ opacity: 0, y: direction * 18 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.24, ease: [0.2, 0.8, 0.2, 1] }}
        onPointerDown={(e) => {
          if (e.button !== 0 || !getState().token || (e.target as Element).closest("button, .todo-chip")) return;
          const index = indexAt(e.clientX, e.clientY);
          if (index === null) return;
          e.currentTarget.setPointerCapture(e.pointerId);
          drag.current = { anchor: index, x: e.clientX, y: e.clientY, moved: false };
        }}
        onPointerMove={(e) => {
          const d = drag.current;
          if (!d) return;
          if (!d.moved && Math.hypot(e.clientX - d.x, e.clientY - d.y) < 6) return;
          d.moved = true;
          const index = indexAt(e.clientX, e.clientY);
          if (index !== null) setRange([Math.min(d.anchor, index), Math.max(d.anchor, index)]);
        }}
        onPointerUp={() => {
          const d = drag.current;
          drag.current = null;
          if (d?.moved && range) void openEventEditor(null, { date: days[range[0]], endDate: addDays(days[range[1]], 1), allDay: true });
          setRange(null);
        }}
        onDragOver={(e) => {
          if (!dragging) return;
          e.preventDefault();
          setDrop(indexAt(e.clientX, e.clientY));
        }}
        onDragLeave={() => setDrop(null)}
        onDrop={(e) => {
          e.preventDefault();
          const index = indexAt(e.clientX, e.clientY);
          const todo = getState().draggingTodo;
          setDrop(null);
          if (todo && index !== null) void scheduleTodo(todo, { due_date: days[index], due_at_ms: null });
        }}
      >
        {weeks.map((week, w) => {
          const spans = packSpans(all, week);
          const total = week.map((d, c) =>
            spans.filter((s) => s.first <= c && c <= s.last).length + todos.filter((t) => todoDay(t) === d).length);
          // Reserve the last row for "还有 N 项" only when something overflows.
          const MAX_ROWS = total.some((n) => n > fit) ? Math.max(1, fit - 1) : fit;
          const used = week.map(() => 0);
          const hidden = week.map(() => 0);
          const visible = spans.filter((span) => {
            const ok = span.lane < MAX_ROWS;
            for (let c = span.first; c <= span.last; c++) {
              if (ok) used[c] = Math.max(used[c], span.lane + 1);
              else hidden[c]++;
            }
            return ok;
          });
          const chips: { todo: Todo; col: number; row: number }[] = [];
          week.forEach((d, col) => {
            const list = todos.filter((t) => todoDay(t) === d);
            list.forEach((todo, i) => {
              const row = used[col] + i;
              if (row < MAX_ROWS) chips.push({ todo, col, row });
              else hidden[col]++;
            });
          });
          return (
            <div key={week[0]} className="month-week">
              {week.map((d, col) => {
                const index = w * 7 + col;
                return (
                  <div
                    key={d}
                    className="month-cell"
                    data-index={index}
                    data-outside={d.slice(0, 7) !== month}
                    data-weekend={col >= 5}
                    data-range={range !== null && index >= range[0] && index <= range[1]}
                    data-drop={drop === index}
                    style={{ gridColumn: col + 1 }}
                  >
                    <button
                      type="button"
                      className="month-num"
                      data-today={d === now}
                      onClick={() => { selectDay(d); setMode("day"); }}
                      title="查看这一天"
                    >
                      {dayOfMonth(d) === 1 ? `${Number(d.slice(5, 7))}月1日` : dayOfMonth(d)}
                    </button>
                  </div>
                );
              })}
              <div className="month-items">
                {visible.map((span) => (
                  <Bar key={span.event.key} span={span} style={{ gridRow: span.lane + 1 }} />
                ))}
                {chips.map(({ todo, col, row }) => (
                  <TodoChip key={todo.id} todo={todo} style={{ gridColumn: col + 1, gridRow: row + 1 }} />
                ))}
                {hidden.map((count, col) => count > 0 && (
                  <button
                    key={col}
                    type="button"
                    className="month-more"
                    style={{ gridColumn: col + 1, gridRow: MAX_ROWS + 1 }}
                    onClick={() => { selectDay(week[col]); setMode("day"); }}
                  >
                    还有 {count} 项
                  </button>
                ))}
              </div>
            </div>
          );
        })}
      </motion.div>
    </div>
  );
}
