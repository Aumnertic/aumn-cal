import { useMemo } from "react";
import { useCal, setState } from "../store";
import { displayEvents, selectDay } from "../actions";
import { addMonths, daysFrom, dayOfMonth, monday, monthOf, occurs, today, WEEKDAYS, yearOf } from "../time";
import { ChevronLeft, ChevronRight } from "./Icons";

export function MiniMonth() {
  const mini = useCal((s) => s.mini);
  const day = useCal((s) => s.day);
  const mode = useCal((s) => s.mode);
  const events = useCal((s) => s.events);
  const proposals = useCal((s) => s.eventProposals);
  const workdays = useCal((s) => s.workdays);
  const now = today();
  const days = useMemo(() => daysFrom(monday(mini), 42), [mini]);
  const busy = useMemo(() => {
    const all = displayEvents(events, proposals);
    return new Set(days.filter((d) => all.some((e) => occurs(e, d))));
  }, [days, events, proposals]);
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
