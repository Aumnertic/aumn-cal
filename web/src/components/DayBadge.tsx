import { useCal } from "../store";
import type { Workday } from "../types";

const weekend = (day: string) => new Date(`${day}T00:00:00Z`).getUTCDay() % 6 === 0;

/** Not a working day: an official holiday, or a weekend that is not a make-up workday. */
export function isRestDay(workdays: Record<string, Workday>, day: string) {
  const status = workdays[day];
  return status ? status.off_day : weekend(day);
}

export function useRestDay(day: string) {
  return useCal((s) => isRestDay(s.workdays, day));
}

/** 休 on official holidays, 班 on make-up workdays; nothing on ordinary days. */
export function DayBadge({ day }: { day: string }) {
  const status = useCal((s) => s.workdays[day]);
  if (!status) return null;
  const label = status.off_day ? "休" : "班";
  return (
    <span
      className="day-badge"
      data-kind={status.off_day ? "off" : "work"}
      title={`${status.name} · ${status.off_day ? "放假" : "调休上班"}`}
      aria-label={`${status.name}${status.off_day ? "放假" : "调休上班"}`}
    >
      {label}
    </span>
  );
}
