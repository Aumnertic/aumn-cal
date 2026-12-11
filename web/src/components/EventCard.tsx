import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { AnimatePresence, motion } from "motion/react";
import { setState, useCal } from "../store";
import { actOnProposal, cancelEvent, openEventEditor } from "../actions";
import { eventTime } from "../time";
import { CATEGORY_LABEL } from "./categories";
import { Clock, Close, Edit, Note, Pin, Repeat, Trash } from "./Icons";
import { READONLY_SOURCE } from "../types";

const WIDTH = 320;

export function EventCard() {
  const card = useCal((s) => s.card);
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ top: number; left: number } | null>(null);

  useLayoutEffect(() => {
    if (!card) return setPos(null);
    const { rect } = card;
    const height = ref.current?.offsetHeight ?? 220;
    const left = rect.right + 10 + WIDTH < window.innerWidth ? rect.right + 10 : Math.max(12, rect.left - WIDTH - 10);
    const top = Math.max(12, Math.min(rect.top, window.innerHeight - height - 12));
    setPos({ top, left });
  }, [card]);

  useEffect(() => {
    if (!card) return;
    const close = (e: PointerEvent) => {
      const target = e.target as Element;
      if (ref.current?.contains(target) || target.closest(".ev-block, .bar")) return;
      setState({ card: null });
    };
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") setState({ card: null }); };
    window.addEventListener("pointerdown", close);
    window.addEventListener("keydown", key);
    return () => { window.removeEventListener("pointerdown", close); window.removeEventListener("keydown", key); };
  }, [card]);

  const event = card?.event;
  const readonly = event?.source === READONLY_SOURCE;

  return (
    <AnimatePresence>
      {event && (
        <motion.div
          key={event.key}
          ref={ref}
          className="event-card"
          role="dialog"
          aria-label={event.title}
          data-category={event.category}
          data-tentative={event.tentative}
          style={{ top: pos?.top ?? card!.rect.top, left: pos?.left ?? card!.rect.right + 10, width: WIDTH }}
          initial={{ opacity: 0, scale: 0.96, y: 4 }}
          animate={{ opacity: 1, scale: 1, y: 0 }}
          exit={{ opacity: 0, scale: 0.97, transition: { duration: 0.12 } }}
          transition={{ type: "spring", stiffness: 520, damping: 34 }}
        >
          <div className="card-top">
            <span className="card-cat"><i />{event.tentative ? "待确认 · " : ""}{CATEGORY_LABEL[event.category] ?? "日程"}</span>
            <button type="button" className="icon-btn sm" aria-label="关闭" onClick={() => setState({ card: null })}><Close /></button>
          </div>
          <h3 className="card-title">{event.title}</h3>
          <ul className="card-facts">
            <li><Clock />{eventTime(event, true)}{event.rrule && <span className="card-tag"><Repeat />重复</span>}</li>
            {event.location && <li><Pin />{event.location}</li>}
            {event.description && <li className="card-notes"><Note /><span>{event.description}</span></li>}
          </ul>
          <div className="card-actions">
            {readonly ? (
              <span className="card-readonly">来自 Google 订阅日历 · 只读</span>
            ) : event.tentative ? (
              <>
                <button type="button" className="btn ghost" onClick={() => actOnProposal("event", event, "dismiss")}>忽略</button>
                <button type="button" className="btn ghost" onClick={() => void openEventEditor(event, undefined, true)}>修改</button>
                <button type="button" className="btn primary" onClick={() => actOnProposal("event", event, "confirm")}>确认</button>
              </>
            ) : (
              <>
                <button type="button" className="btn danger-ghost" onClick={() => cancelEvent(event)}><Trash />删除</button>
                <button type="button" className="btn primary" onClick={() => void openEventEditor(event)}><Edit />编辑</button>
              </>
            )}
          </div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
