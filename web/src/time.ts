import type { CalEvent, Ev, Local, Todo } from "./types";

export const DAY_MS = 86_400_000;
export const WEEKDAYS = ["一", "二", "三", "四", "五", "六", "日"];

let zone = "Asia/Shanghai";
export const setZone = (value: string) => { zone = value; };
export const getZone = () => zone;

const formatters = new Map<string, Intl.DateTimeFormat>();

export function localParts(ms: number, tz = zone): Local {
  let format = formatters.get(tz);
  if (!format) {
    format = new Intl.DateTimeFormat("en-GB", {
      timeZone: tz, year: "numeric", month: "2-digit", day: "2-digit",
      hour: "2-digit", minute: "2-digit", hourCycle: "h23",
    });
    formatters.set(tz, format);
  }
  const parts = Object.fromEntries(format.formatToParts(ms).map(({ type, value }) => [type, value]));
  return {
    date: `${parts.year}-${parts.month}-${parts.day}`,
    time: `${parts.hour}:${parts.minute}`,
    minute: Number(parts.hour) * 60 + Number(parts.minute),
  };
}

/** Wall-clock date + time in `tz` → epoch ms. Rejects DST gaps/overlaps unless `boundary`. */
export function instant(date: string, time: string, tz = zone, boundary = false): number {
  if (!date || !time) throw new Error("请填写完整日期和时间。");
  const target = Date.parse(`${date}T${time}:00Z`);
  if (!Number.isFinite(target)) throw new Error("日期或时间无效。");
  const wall = (ms: number) => {
    const local = localParts(ms, tz);
    return Date.parse(`${local.date}T${local.time}:00Z`);
  };
  const offsets = new Set([-DAY_MS, 0, DAY_MS].map((offset) => wall(target + offset) - (target + offset)));
  const candidates = [...offsets].map((offset) => target - offset).sort((a, b) => a - b);
  const valid = candidates.filter((ms) => wall(ms) === target);
  if (valid.length === 1 || (boundary && valid.length > 0)) return valid[0];
  if (boundary) return candidates.find((ms) => wall(ms) > target)!;
  throw new Error("这个时间因时钟切换而不存在或重复，请换一个时间。");
}

const civil = (key: string) => new Date(`${key}T00:00:00Z`);
const keyOf = (date: Date) => date.toISOString().slice(0, 10);

export const addDays = (key: string, amount: number) => keyOf(new Date(civil(key).getTime() + amount * DAY_MS));

export function addMonths(key: string, amount: number) {
  const date = civil(key);
  const day = date.getUTCDate();
  date.setUTCDate(1);
  date.setUTCMonth(date.getUTCMonth() + amount);
  const limit = civil(keyOf(date));
  limit.setUTCMonth(limit.getUTCMonth() + 1, 0);
  date.setUTCDate(Math.min(day, limit.getUTCDate()));
  return keyOf(date);
}

export const weekdayIndex = (key: string) => (civil(key).getUTCDay() + 6) % 7;
export const monday = (key: string) => addDays(key, -weekdayIndex(key));
export const monthStart = (key: string) => `${key.slice(0, 7)}-01`;
export const daysFrom = (first: string, count: number) => Array.from({ length: count }, (_, i) => addDays(first, i));
export const dayOfMonth = (key: string) => civil(key).getUTCDate();
export const monthOf = (key: string) => civil(key).getUTCMonth() + 1;
export const yearOf = (key: string) => civil(key).getUTCFullYear();
export const today = () => localParts(Date.now()).date;
export const nowMinute = () => localParts(Date.now()).minute;

export const dayLabel = (key: string) => `${monthOf(key)} 月 ${dayOfMonth(key)} 日`;
export const weekdayLabel = (key: string) => `周${WEEKDAYS[weekdayIndex(key)]}`;
export const clock = (minute: number) =>
  `${String(Math.floor(minute / 60)).padStart(2, "0")}:${String(minute % 60).padStart(2, "0")}`;

export function relativeDay(key: string) {
  const diff = Math.round((civil(key).getTime() - civil(today()).getTime()) / DAY_MS);
  if (diff === 0) return "今天";
  if (diff === 1) return "明天";
  if (diff === -1) return "昨天";
  if (diff > 1 && diff < 7) return weekdayLabel(key);
  return dayLabel(key);
}

export function toEv(event: CalEvent): Ev {
  const start = event.all_day ? { date: event.start_date!, time: "", minute: 0 } : localParts(event.start_at_ms);
  const end = event.all_day ? { date: event.end_date!, time: "", minute: 0 } : localParts(event.end_at_ms);
  return { ...event, key: event.occurrence_id ?? event.id, tentative: event.status === "tentative", start, end };
}

/** Does the event occupy any part of civil day `day`? (all-day end dates are exclusive) */
export function occurs(event: Ev, day: string) {
  if (event.all_day) return event.start.date <= day && day < event.end.date;
  if (event.start.date > day) return false;
  if (day < event.end.date) return true;
  return day === event.end.date && (
    event.end.minute > 0 || event.end_at_ms > instant(day, "00:00", zone, true) || event.start_at_ms === event.end_at_ms
  );
}

export function eventTime(event: Ev, withDate = false) {
  if (event.all_day) {
    const last = addDays(event.end.date, -1);
    if (last === event.start.date) return withDate ? `${dayLabel(event.start.date)} · 全天` : "全天";
    return `${dayLabel(event.start.date)} – ${dayLabel(last)}`;
  }
  let label = withDate ? `${dayLabel(event.start.date)} ${event.start.time}` : event.start.time;
  if (event.end_at_ms !== event.start_at_ms) {
    label += event.start.date === event.end.date ? `–${event.end.time}` : ` – ${dayLabel(event.end.date)} ${event.end.time}`;
  }
  return label;
}

export const dueDay = (todo: Todo) => todo.due_date ?? (todo.due_at_ms === null ? null : localParts(todo.due_at_ms).date);

export function dueLabel(todo: Todo) {
  if (todo.due_at_ms !== null) {
    const local = localParts(todo.due_at_ms);
    return `${relativeDay(local.date)} ${local.time}`;
  }
  return todo.due_date ? relativeDay(todo.due_date) : "";
}

export function durationLabel(minutes: number) {
  if (minutes < 60) return `${minutes} 分钟`;
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest ? `${hours} 小时 ${rest} 分` : `${hours} 小时`;
}
