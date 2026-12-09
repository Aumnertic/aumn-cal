import type { Ev, Todo } from "./types";
import { addDays, occurs } from "./time";

/* ── Timed items inside one day column ───────────────────── */

export type TimedItem =
  | { type: "event"; key: string; start: number; end: number; event: Ev }
  | { type: "todo"; key: string; start: number; end: number; todo: Todo };

export interface Placed<T> {
  item: T;
  lane: number;
  lanes: number;
}

/** Greedy column packing: overlapping clusters share width, each item takes the first free lane. */
export function packColumns<T extends { start: number; end: number }>(items: T[]): Placed<T>[] {
  const sorted = [...items].sort((a, b) => a.start - b.start || b.end - a.end);
  const out: Placed<T>[] = [];
  let cluster: Placed<T>[] = [];
  let lanes: number[] = [];
  let clusterEnd = -1;
  const flush = () => {
    for (const placed of cluster) placed.lanes = lanes.length;
    out.push(...cluster);
    cluster = [];
    lanes = [];
  };
  for (const item of sorted) {
    if (item.start >= clusterEnd) {
      flush();
      clusterEnd = item.end;
    }
    let lane = lanes.findIndex((end) => end <= item.start);
    if (lane < 0) lane = lanes.length;
    lanes[lane] = item.end;
    clusterEnd = Math.max(clusterEnd, item.end);
    cluster.push({ item, lane, lanes: 0 });
  }
  flush();
  return out;
}

/* ── Multi-day bars inside one week row ──────────────────── */

export interface Span {
  event: Ev;
  first: number;
  last: number;
  lane: number;
  before: boolean;
  after: boolean;
}

/** Clip events to the week. Longer bars starting on the same day go first. */
function weekSpans(events: Ev[], week: string[]): Span[] {
  const spans: Span[] = [];
  for (const event of events) {
    let first = -1;
    let last = -1;
    week.forEach((day, column) => {
      if (occurs(event, day)) {
        if (first < 0) first = column;
        last = column;
      }
    });
    if (first < 0) continue;
    spans.push({
      event, first, last, lane: 0,
      before: first === 0 && occurs(event, addDays(week[0], -1)),
      after: last === week.length - 1 && occurs(event, addDays(week[week.length - 1], 1)),
    });
  }
  spans.sort((a, b) =>
    a.first - b.first || (b.last - b.first) - (a.last - a.first) ||
    Number(b.event.all_day) - Number(a.event.all_day) || a.event.start_at_ms - b.event.start_at_ms);
  return spans;
}

/** Stack each bar into the first lane free from its start column. */
export function packSpans(events: Ev[], week: string[]): Span[] {
  const spans = weekSpans(events, week);
  const lanes: number[] = [];
  for (const span of spans) {
    let lane = lanes.findIndex((last) => last < span.first);
    if (lane < 0) lane = lanes.length;
    span.lane = lane;
    lanes[lane] = span.last;
  }
  return spans;
}

export function packMonthWeek(events: Ev[], week: string[], due: ReadonlyMap<string, Todo[]>, rows: number) {
  const spans = weekSpans(events, week);
  const days = week.map((day, col) => {
    const events = spans.filter((span) => span.first <= col && col <= span.last);
    const todos = due.get(day) ?? [];
    // A day with more items than rows always needs room for its overflow button.
    const limit = events.length + todos.length > rows ? rows - 1 : rows;
    const free = Array.from({ length: limit }, (_, row) => row);
    return { events, todos, free };
  });
  const bars: Span[] = [];
  const chips: { todo: Todo; col: number; row: number }[] = [];
  const shown = new Set<Span>();

  // Place each multi-day bar as a unit before filling the remaining slots in each day.
  for (const span of spans) {
    if (span.first === span.last) continue;
    const covered = days.slice(span.first, span.last + 1);
    const lane = covered[0].free.find((row) => covered.every(({ free }) => free.includes(row)));
    if (lane === undefined) continue;
    bars.push({ ...span, lane });
    shown.add(span);
    for (const { free } of covered) free.splice(free.indexOf(lane), 1);
  }

  const overflow = days.map(({ events, todos, free }, col) => {
    for (const span of events) {
      if (span.first !== span.last) continue;
      const lane = free.shift();
      if (lane === undefined) break;
      bars.push({ ...span, lane });
      shown.add(span);
    }
    const hiddenEvents = events.filter((span) => !shown.has(span));
    const hiddenTodos = todos.slice(free.length);
    todos.slice(0, free.length).forEach((todo, index) => chips.push({ todo, col, row: free[index] }));
    // A hidden multi-day bar leaves a free row on days that would otherwise fit.
    return { events: hiddenEvents, todos: hiddenTodos, row: free[todos.length] ?? rows - 1 };
  });
  return { bars, chips, overflow };
}

/** All-day events and anything lasting a day or more live in the bar row, not the time grid. */
export const isSpanning = (event: Ev) => event.all_day || event.end_at_ms - event.start_at_ms >= 86_400_000;
