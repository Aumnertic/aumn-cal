import { useMemo } from "react";
import { AnimatePresence, motion } from "motion/react";
import { useCal } from "../store";
import { selectDay } from "../actions";
import { dayLabel, durationLabel, getZone, relativeDay, weekdayLabel } from "../time";
import { useNow } from "../useNow";
import { Pin } from "./Icons";

const clockFormatters = new Map<string, Intl.DateTimeFormat>();

function wallClockHMS(ms: number, tz: string) {
  let fmt = clockFormatters.get(tz);
  if (!fmt) {
    fmt = new Intl.DateTimeFormat("en-GB", {
      timeZone: tz,
      year: "numeric",
      month: "2-digit",
      day: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
      hourCycle: "h23",
    });
    clockFormatters.set(tz, fmt);
  }
  const p = Object.fromEntries(fmt.formatToParts(ms).map(({ type, value }) => [type, value]));
  return {
    date: `${p.year}-${p.month}-${p.day}`,
    hm: `${p.hour}:${p.minute}`,
    s: p.second ?? "00",
  };
}

function formatHMS(ms: number) {
  const totalSec = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(totalSec / 3600);
  const m = Math.floor((totalSec % 3600) / 60);
  const s = totalSec % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return { hm: `${pad(h)}:${pad(m)}`, s: pad(s) };
}

/** "What now / what next" — tabular-nums temporal visual anchor. */
export function NowCard() {
  const upcoming = useCal((s) => s.upcoming);
  const ready = useCal((s) => s.ready);
  const now = useNow(1_000);

  const { current, next } = useMemo(() => {
    const timed = upcoming
      .filter((e) => !e.all_day && e.end_at_ms - e.start_at_ms < 86_400_000)
      .sort((a, b) => a.start_at_ms - b.start_at_ms);
    return {
      current: timed.find((e) => e.start_at_ms <= now && now < e.end_at_ms) ?? null,
      next: timed.find((e) => e.start_at_ms > now) ?? null,
    };
  }, [upcoming, now]);

  if (!ready) return <div className="now-card skeleton" aria-hidden="true" />;

  const minutes = (ms: number) => Math.max(1, Math.round(ms / 60_000));
  const focus = current ?? next;
  const key = focus ? `${focus.key}:${current ? "now" : "next"}` : "none";
  const clock = wallClockHMS(now, getZone());
  const remaining = current ? formatHMS(current.end_at_ms - now) : null;

  return (
    <div className="now-card" data-category={focus?.category ?? "general"}>
      <span className="now-sheen" aria-hidden="true" />
      <AnimatePresence mode="wait" initial={false}>
        <motion.button
          key={key}
          type="button"
          className="now-inner"
          initial={{ opacity: 0, y: 6 }}
          animate={{ opacity: 1, y: 0 }}
          exit={{ opacity: 0, y: -6 }}
          transition={{ duration: 0.18 }}
          onClick={() => focus && selectDay(focus.start.date)}
          disabled={!focus}
        >
          {current && remaining ? (
            <>
              <div className="now-top">
                <span className="now-label live">
                  <i className="live-dot" />
                  进行中
                </span>
                <span className="now-since">始于 {current.start.time}</span>
              </div>
              <div className="now-digits" aria-label={`剩余 ${durationLabel(minutes(current.end_at_ms - now))}`}>
                <span className="sw-main">{remaining.hm}</span>
                <span className="sw-sep">:</span>
                <span className="sw-sec">{remaining.s}</span>
              </div>
              <div className="now-foot">
                <strong className="now-title">{current.title}</strong>
                <span className="now-meta">
                  {current.start.time} – {current.end.time}
                  {current.location && <><Pin />{current.location}</>}
                </span>
                {next && <span className="now-after">接着 {next.start.time} {next.title}</span>}
              </div>
            </>
          ) : next ? (
            <>
              <div className="now-top">
                <span className="now-label">接下来</span>
                <span className="now-since">
                  {next.start_at_ms - now < 3 * 3_600_000
                    ? `${durationLabel(minutes(next.start_at_ms - now))}后`
                    : `${relativeDay(next.start.date)} ${next.start.time}`}
                </span>
              </div>
              <div className="now-digits">
                <span className="sw-main">{clock.hm}</span>
                <span className="sw-sep">:</span>
                <span className="sw-sec">{clock.s}</span>
              </div>
              <div className="now-foot">
                <strong className="now-title">{next.title}</strong>
                <span className="now-meta">
                  {next.start.time} – {next.end.time}
                  {next.location && <><Pin />{next.location}</>}
                </span>
              </div>
            </>
          ) : (
            <>
              <div className="now-top">
                <span className="now-label">{dayLabel(clock.date)}</span>
                <span className="now-since">{weekdayLabel(clock.date)}</span>
              </div>
              <div className="now-digits">
                <span className="sw-main">{clock.hm}</span>
                <span className="sw-sep">:</span>
                <span className="sw-sec">{clock.s}</span>
              </div>
              <div className="now-foot">
                <span className="now-meta">近两日无日程</span>
              </div>
            </>
          )}
        </motion.button>
      </AnimatePresence>
    </div>
  );
}
