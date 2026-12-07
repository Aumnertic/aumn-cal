import { useMemo } from "react";
import { AnimatePresence, motion } from "motion/react";
import { useCal } from "../store";
import { selectDay } from "../actions";
import { durationLabel, relativeDay } from "../time";
import { useNow } from "../useNow";
import { Pin } from "./Icons";

/** "What now / what next" — the single most frequent question, answered first. */
export function NowCard() {
  const upcoming = useCal((s) => s.upcoming);
  const ready = useCal((s) => s.ready);
  const now = useNow();

  const { current, next } = useMemo(() => {
    const timed = upcoming.filter((e) => !e.all_day && e.end_at_ms - e.start_at_ms < 86_400_000)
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

  return (
    <div className="now-card" data-category={focus?.category ?? "general"}>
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
          {current ? (
            <>
              <span className="now-label live"><i />进行中 · 还剩 {durationLabel(minutes(current.end_at_ms - now))}</span>
              <strong className="now-title">{current.title}</strong>
              <span className="now-meta">{current.start.time} – {current.end.time}{current.location && <><Pin />{current.location}</>}</span>
              <span className="now-progress">
                <motion.span
                  initial={false}
                  animate={{ scaleX: (now - current.start_at_ms) / (current.end_at_ms - current.start_at_ms) }}
                />
              </span>
              {next && <span className="now-after">接着 {next.start.time} {next.title}</span>}
            </>
          ) : next ? (
            <>
              <span className="now-label">
                接下来 · {next.start_at_ms - now < 3 * 3_600_000 ? `${durationLabel(minutes(next.start_at_ms - now))}后` : `${relativeDay(next.start.date)} ${next.start.time}`}
              </span>
              <strong className="now-title">{next.title}</strong>
              <span className="now-meta">{next.start.time} – {next.end.time}{next.location && <><Pin />{next.location}</>}</span>
            </>
          ) : (
            <>
              <span className="now-label">接下来</span>
              <strong className="now-title quiet">两天内没有日程</strong>
              <span className="now-meta">时间是你的，去做点待办吧。</span>
            </>
          )}
        </motion.button>
      </AnimatePresence>
    </div>
  );
}
