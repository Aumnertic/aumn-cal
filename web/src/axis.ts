/** Elastic time axis.
 *
 *  Daytime (CORE_START–CORE_END) always keeps true proportions so durations stay
 *  readable. Outside it, runs of hours that are empty on every visible day are
 *  squeezed into a thin band. Everything that positions on the grid goes through
 *  toY / fromY, so callers never need to know which parts are compressed. */

export const CORE_START = 8 * 60;
export const CORE_END = 22 * 60;
export const BAND = 26;

export interface Segment {
  start: number;
  end: number;
  top: number;
  height: number;
  /** squeezed into a band right now */
  collapsed: boolean;
  /** empty and outside daytime — can be collapsed/expanded */
  collapsible: boolean;
  key: string;
}

export interface Axis {
  segments: Segment[];
  hour: number;
  height: number;
  toY: (minute: number) => number;
  fromY: (y: number) => number;
}

const outsideCore = (h: number) => h * 60 < CORE_START || h * 60 >= CORE_END;

/** Which hours to squeeze, given the hours that contain something on any visible day. */
export function planSegments(busy: Set<number>, expanded: Set<string>) {
  const runs: { start: number; end: number; collapsible: boolean; collapsed: boolean; key: string }[] = [];
  let h = 0;
  while (h < 24) {
    const squeezable = outsideCore(h) && !busy.has(h);
    let e = h + 1;
    while (e < 24 && (outsideCore(e) && !busy.has(e)) === squeezable) e++;
    // A single empty hour isn't worth a band: compressing it saves almost nothing.
    const collapsible = squeezable && e - h >= 2;
    const key = `${h}-${e}`;
    runs.push({ start: h * 60, end: e * 60, collapsible, collapsed: collapsible && !expanded.has(key), key });
    h = e;
  }
  return runs;
}

export function buildAxis(runs: ReturnType<typeof planSegments>, hour: number): Axis {
  let top = 0;
  const segments: Segment[] = runs.map((run) => {
    const height = run.collapsed ? BAND : ((run.end - run.start) / 60) * hour;
    const seg = { ...run, top, height };
    top += height;
    return seg;
  });
  const height = top;
  const toY = (minute: number) => {
    if (minute <= 0) return 0;
    if (minute >= 1440) return height;
    const s = segments.find((seg) => minute < seg.end)!;
    return s.top + ((minute - s.start) / (s.end - s.start)) * s.height;
  };
  const fromY = (y: number) => {
    if (y <= 0) return 0;
    if (y >= height) return 1440;
    const s = segments.find((seg) => y < seg.top + seg.height)!;
    return s.start + ((y - s.top) / s.height) * (s.end - s.start);
  };
  return { segments, hour, height, toY, fromY };
}

/** Full-scale hours and band count, for sizing the hour so the grid fits the viewport. */
export function measure(runs: ReturnType<typeof planSegments>) {
  let hours = 0;
  let bands = 0;
  for (const run of runs) {
    if (run.collapsed) bands++;
    else hours += (run.end - run.start) / 60;
  }
  return { hours, bands };
}

/** Free stretches of at least `min` minutes inside daytime, after `from`. */
export function freeGaps(busy: { start: number; end: number }[], from: number, min = 60) {
  const sorted = busy.filter((b) => b.end > CORE_START && b.start < CORE_END).sort((a, b) => a.start - b.start);
  const gaps: { start: number; end: number }[] = [];
  let cursor = Math.max(CORE_START, from);
  for (const b of sorted) {
    if (b.start - cursor >= min) gaps.push({ start: cursor, end: b.start });
    cursor = Math.max(cursor, b.end);
  }
  if (CORE_END - cursor >= min) gaps.push({ start: cursor, end: CORE_END });
  return gaps;
}
