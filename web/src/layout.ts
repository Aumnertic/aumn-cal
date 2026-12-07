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

/** Each event becomes one bar spanning the columns it covers in `week`, stacked into
 *  the first lane free from its start column. Longer bars go first so they stay on top. */
export function packSpans(events: Ev[], week: string[]): Span[] {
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
  const lanes: number[] = [];
  for (const span of spans) {
    let lane = lanes.findIndex((last) => last < span.first);
    if (lane < 0) lane = lanes.length;
    span.lane = lane;
    lanes[lane] = span.last;
  }
  return spans;
}

/** All-day events and anything lasting a day or more live in the bar row, not the time grid. */
export const isSpanning = (event: Ev) => event.all_day || event.end_at_ms - event.start_at_ms >= 86_400_000;
