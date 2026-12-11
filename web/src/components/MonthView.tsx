import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { motion } from "motion/react";
import { getState, useCal } from "../store";
import { displayEvents, gridDays, openEventEditor, scheduleTodo, selectDay, setMode } from "../actions";
import { addDays, dayLabel, dayOfMonth, dueDay, today, WEEKDAYS } from "../time";
import { packMonthWeek } from "../layout";
import { Bar, TodoChip } from "./TimeGrid";
import { MonthOverflow } from "./MonthOverflow";
import { DayBadge, isRestDay } from "./DayBadge";
import type { Todo } from "../types";

function useWeekRows(ref: React.RefObject<HTMLDivElement | null>) {
  const [rows, setRows] = useState<number[]>([]);
  useLayoutEffect(() => {
    const grids = Array.from(ref.current!.querySelectorAll(".month-items"));
    const measure = () => {
      const next = grids.map((grid) => {
        const css = getComputedStyle(grid);
        const row = parseFloat(css.gridAutoRows);
        const gap = parseFloat(css.rowGap);
        return Math.max(0, Math.floor((parseFloat(css.height) + gap) / (row + gap)));
      });
      setRows((previous) => next.every((count, i) => count === previous[i]) ? previous : next);
    };
    measure();
    const observer = new ResizeObserver(measure);
    for (const grid of grids) observer.observe(grid);
    return () => observer.disconnect();
  }, [ref]);
  return rows;
}

export function MonthView() {
  const month = useCal((s) => s.day.slice(0, 7));
  return <MonthGrid key={month} month={month} />;
}

function MonthGrid({ month }: { month: string }) {
  const events = useCal((s) => s.events);
  const proposals = useCal((s) => s.eventProposals);
  const todos = useCal((s) => s.todos);
  const direction = useCal((s) => s.direction);
  const dragging = useCal((s) => s.draggingTodo);
  const workdays = useCal((s) => s.workdays);
  const days = useMemo(() => gridDays(`${month}-01`), [month]);
  const weeks = useMemo(() => Array.from({ length: 6 }, (_, i) => days.slice(i * 7, i * 7 + 7)), [days]);
  const all = useMemo(() => displayEvents(events, proposals), [events, proposals]);
  const now = today();
  const due = useMemo(() => {
    const byDay = new Map<string, Todo[]>();
    for (const todo of todos) {
      const date = dueDay(todo);
      if (!date) continue;
      const list = byDay.get(date);
      if (list) list.push(todo);
      else byDay.set(date, [todo]);
    }
    return byDay;
  }, [todos]);

  const drag = useRef<{ anchor: number; x: number; y: number; moved: boolean } | null>(null);
  const [range, setRange] = useState<[number, number] | null>(null);
  const [drop, setDrop] = useState<number | null>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const rows = useWeekRows(bodyRef);
  const layouts = useMemo(() => weeks.map((week, w) => rows[w] > 0
    ? packMonthWeek(all, week, due, rows[w])
    : null), [all, due, rows, weeks]);

  const indexAt = (x: number, y: number) => {
    // The item grid sits over the cells. Resolve the column from the pointer if
    // it lands on an item, including within a multi-day bar.
    const hits = document.elementsFromPoint(x, y);
    if (!hits[0]?.closest(".month-week") || hits[0].closest(".month-overflow")) return null;
    const cell = hits.find((el) => el.matches(".month-cell"));
    return cell ? Number(cell.getAttribute("data-index")) : null;
  };

  return (
    <div className="month">
      <div className="month-head">
        {WEEKDAYS.map((w) => <span key={w}>周{w}</span>)}
      </div>
      <motion.div
        ref={bodyRef}
        className="month-body"
        initial={{ opacity: 0, y: direction * 18 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.24, ease: [0.2, 0.8, 0.2, 1] }}
        onPointerDown={(e) => {
          if (e.button !== 0 || !getState().authenticated || (e.target as Element).closest("button, .todo-chip")) return;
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
        onPointerCancel={() => { drag.current = null; setRange(null); }}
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
          const layout = layouts[w];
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
                    data-weekend={isRestDay(workdays, d)}
                    data-range={range !== null && index >= range[0] && index <= range[1]}
                    data-drop={drop === index}
                    style={{ gridColumn: col + 1 }}
                  >
                    <button
                      type="button"
                      className="month-num"
                      data-today={d === now}
                      aria-label={dayLabel(d)}
                      onClick={() => { selectDay(d); setMode("day"); }}
                      title="查看这一天"
                    >
                      {dayOfMonth(d) === 1 ? (
                        <span><span className="month-date-affix">{Number(d.slice(5, 7))}月</span>1<span className="month-date-affix">日</span></span>
                      ) : dayOfMonth(d)}
                    </button>
                    <DayBadge day={d} />
                  </div>
                );
              })}
              <div className="month-items">
                {layout?.bars.map((span) => (
                  <Bar key={span.event.key} span={span} />
                ))}
                {layout?.chips.map(({ todo, col, row }) => (
                  <TodoChip key={todo.id} todo={todo} style={{ gridColumn: col + 1, gridRow: row + 1 }} />
                ))}
                {layout?.overflow.map(({ events, todos, row }, col) => events.length + todos.length > 0 && (
                  <MonthOverflow key={week[col]} date={week[col]} events={events} todos={todos} col={col} row={row} />
                ))}
              </div>
            </div>
          );
        })}
      </motion.div>
    </div>
  );
}
