import { useId, useLayoutEffect, useRef, useState } from "react";
import type { Span } from "../layout";
import { getState, setState, useCal } from "../store";
import { dayLabel, weekdayLabel } from "../time";
import type { Todo } from "../types";
import { Close } from "./Icons";
import { Bar, TodoChip } from "./TimeGrid";

const EDGE = 8;
const GAP = 6;

function placeOverflow(panel: HTMLDivElement, anchor: HTMLButtonElement) {
  const rect = anchor.getBoundingClientRect();
  const viewport = window.visualViewport;
  const left = viewport?.offsetLeft ?? 0;
  const top = viewport?.offsetTop ?? 0;
  const width = viewport?.width ?? window.innerWidth;
  const bottom = top + (viewport?.height ?? window.innerHeight);
  const month = anchor.closest(".month")!;
  const head = month.querySelector(".month-head")!.getBoundingClientRect();
  if (rect.bottom <= Math.max(top, head.bottom) || rect.top >= Math.min(bottom, month.getBoundingClientRect().bottom)) {
    panel.hidePopover();
    return;
  }

  panel.style.maxWidth = `${width - EDGE * 2}px`;
  const above = rect.top - GAP - top - EDGE;
  const below = bottom - EDGE - rect.bottom - GAP;
  const fullHeight = panel.scrollHeight + panel.offsetHeight - panel.clientHeight;
  const opensBelow = below >= fullHeight || below >= above;
  panel.style.setProperty("--month-overflow-space", `${opensBelow ? below : above}px`);
  panel.style.left = `${Math.max(left + EDGE, Math.min(rect.left, left + width - EDGE - panel.offsetWidth))}px`;
  panel.style.top = `${opensBelow ? rect.bottom + GAP : rect.top - GAP - panel.offsetHeight}px`;
}

export function MonthOverflow({ date, col, row, events, todos }: {
  date: string; col: number; row: number; events: Span[]; todos: Todo[];
}) {
  const id = useId();
  const anchor = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const showingDetails = useCal((s) => s.card !== null || s.editor !== null);
  const count = events.length + todos.length;
  const label = dayLabel(date);

  useLayoutEffect(() => {
    if (!open) return;
    // Event details and the editor use their usual overlays.
    if (showingDetails) panel.current!.hidePopover();
    else placeOverflow(panel.current!, anchor.current!);
  }, [open, row, showingDetails]);

  useLayoutEffect(() => {
    if (!open) return;
    const button = anchor.current!;
    const popup = panel.current!;
    const month = button.closest(".month")!;
    const dateButton = button.closest(".month-week")?.querySelector<HTMLButtonElement>(`.month-cell:nth-child(${col + 1}) .month-num`);
    if (popup.matches(":popover-open")) popup.focus({ preventScroll: true });

    const reposition = () => {
      if (popup.matches(":popover-open")) placeOverflow(popup, button);
    };
    const scroll = (e: Event) => { if (e.target !== popup) reposition(); };
    const escape = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || !popup.matches(":popover-open")) return;
      e.preventDefault();
      popup.hidePopover();
      button.focus({ preventScroll: true });
    };
    const observer = new ResizeObserver(reposition);
    observer.observe(popup);
    observer.observe(month);
    const viewport = window.visualViewport;
    viewport?.addEventListener("resize", reposition);
    viewport?.addEventListener("scroll", reposition);
    window.addEventListener("resize", reposition);
    window.addEventListener("scroll", scroll, true);
    document.addEventListener("keydown", escape);
    return () => {
      observer.disconnect();
      viewport?.removeEventListener("resize", reposition);
      viewport?.removeEventListener("scroll", reposition);
      window.removeEventListener("resize", reposition);
      window.removeEventListener("scroll", scroll, true);
      document.removeEventListener("keydown", escape);
      // Resizing or refreshing can remove the trigger while focus is in the list.
      if (document.activeElement === button || popup.contains(document.activeElement)) {
        queueMicrotask(() => {
          if (!button.isConnected && document.activeElement === document.body) dateButton?.focus({ preventScroll: true });
        });
      }
    };
  }, [col, open]);

  return (
    <>
      <button
        ref={anchor}
        type="button"
        className="month-more"
        style={{ gridColumn: col + 1, gridRow: row + 1 }}
        popoverTarget={id}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={id}
        aria-label={`${label}，还有 ${count} 项`}
        onClick={() => { if (getState().card) setState({ card: null }); }}
      >
        <span className="month-more-label">还有 {count} 项</span>
        <span className="month-more-compact">+{count}</span>
      </button>
      <div
        id={id}
        ref={panel}
        popover="auto"
        className="month-overflow"
        data-open={open}
        role="dialog"
        aria-labelledby={id + "-title"}
        tabIndex={-1}
        onToggle={(e) => setOpen(e.newState === "open")}
        onPointerDown={(e) => e.stopPropagation()}
      >
        {open && (
          <>
            <header className="month-overflow-head">
              <h2 id={id + "-title"}>{label} · {weekdayLabel(date)}</h2>
              <button
                type="button"
                className="icon-btn sm"
                aria-label="关闭"
                onClick={() => {
                  panel.current!.hidePopover();
                  anchor.current!.focus({ preventScroll: true });
                }}
              ><Close /></button>
            </header>
            <ul className="month-overflow-list">
              {events.map((span) => <li key={span.event.key}><Bar span={span} /></li>)}
              {todos.map((todo) => <li key={todo.id}><TodoChip todo={todo} /></li>)}
            </ul>
          </>
        )}
      </div>
    </>
  );
}
