import { useMemo } from "react";
import { useCal, setState } from "../store";
import { selectDay } from "../actions";
import { addMonths, DAY_MS, daysFrom, dayOfMonth, localParts, monday, monthOf, occurs, today, WEEKDAYS, yearOf } from "../time";
import { ChevronLeft, ChevronRight } from "./Icons";

export function MiniMonth() {
  const mini = useCal((s) => s.mini);
  const day = useCal((s) => s.day);
  const mode = useCal((s) => s.mode);
  const events = useCal((s) => s.events);
  const todos = useCal((s) => s.todos);
  const workdays = useCal((s) => s.workdays);
  const now = today();
  const days = useMemo(() => daysFrom(monday(mini), 42), [mini]);

  // Sparse, realistic activity markers strictly on in-month past/today dates with real records.
  const busy = useMemo(() => {
    const monthPrefix = mini.slice(0, 7);
    const meaningfulEvents = events.filter(
      (e) =>
        !e.tentative &&
        e.end_at_ms - e.start_at_ms <= 5 * DAY_MS &&
        !/FREQ=DAILY/i.test(e.rrule ?? ""),
    );
    const completedDates = new Set<string>();
    for (const t of todos) {
      if (t.status !== "done") continue;
      if (t.completed_at_ms != null) completedDates.add(localParts(t.completed_at_ms).date);
      else if (t.due_date) completedDates.add(t.due_date);
    }
    return new Set(
      days.filter((d) => {
        if (d.slice(0, 7) !== monthPrefix || d > now) return false;
        return completedDates.has(d) || meaningfulEvents.some((e) => occurs(e, d));
      }),
    );
  }, [days, events, todos, mini, now]);

  const week = monday(day);

  return (
    <section className="mini-month" aria-label="选择日期">
      <header>
        <h2>{yearOf(mini)} 年 {monthOf(mini)} 月</h2>
        <div className="mini-nav">
          <button type="button" className="icon-btn sm" aria-label="上个月" onClick={() => setState({ mini: addMonths(mini, -1) })}><ChevronLeft /></button>
          <button type="button" className="icon-btn sm" aria-label="下个月" onClick={() => setState({ mini: addMonths(mini, 1) })}><ChevronRight /></button>
        </div>
      </header>
      <div className="mini-grid">
        {WEEKDAYS.map((w) => <span key={w} className="mini-wd">{w}</span>)}
        {days.map((d) => {
          const inRange = mode === "week" ? monday(d) === week : mode === "month" ? d.slice(0, 7) === day.slice(0, 7) : d === day;
          return (
            <button
              key={d}
              type="button"
              className="mini-day"
              data-outside={d.slice(0, 7) !== mini.slice(0, 7)}
              data-today={d === now}
              data-selected={d === day}
              data-range={inRange && mode !== "month"}
              data-busy={busy.has(d)}
              data-daykind={workdays[d] ? (workdays[d].off_day ? "off" : "work") : undefined}
              title={workdays[d] ? `${workdays[d].name} · ${workdays[d].off_day ? "放假" : "调休上班"}` : undefined}
              aria-label={d}
              onClick={() => selectDay(d)}
            >
              {dayOfMonth(d)}
            </button>
          );
        })}
      </div>
    </section>
  );
}
