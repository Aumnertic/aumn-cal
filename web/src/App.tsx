import { useEffect, useMemo } from "react";
import { useCal, getState, setState } from "./store";
import { goToday, openEventEditor, openTodoEditor, setMode, step, visibleDays } from "./actions";
import { Toolbar } from "./components/Toolbar";
import { NowCard } from "./components/NowCard";
import { TodoPanel } from "./components/TodoPanel";
import { MiniMonth } from "./components/MiniMonth";
import { TimeGrid } from "./components/TimeGrid";
import { MonthView } from "./components/MonthView";
import { EventCard } from "./components/EventCard";
import { Editor } from "./components/Editor";
import { ConnectGate, Toast } from "./components/Overlays";
import { disconnect } from "./actions";

const CONNECTION_LABEL = { online: "实时同步", retry: "正在重连", offline: "未连接" } as const;

function Brand() {
  const connection = useCal((s) => s.connection);
  return (
    <div className="brand">
      <img src="/cal-mark.svg" width="24" height="24" alt="" />
      <span>Cal</span>
      <button
        type="button"
        className="conn"
        data-state={connection}
        title={connection === "online" ? "点击断开连接" : CONNECTION_LABEL[connection]}
        onClick={() => { if (getState().token && confirm("断开与 Cal 的连接？")) disconnect(); }}
      >
        <i />{CONNECTION_LABEL[connection]}
      </button>
    </div>
  );
}

function Calendar() {
  const day = useCal((s) => s.day);
  const mode = useCal((s) => s.mode);
  const notice = useCal((s) => s.notice);
  const token = useCal((s) => s.token);
  const days = useMemo(() => visibleDays(day, mode), [day, mode]);
  return (
    <section className="calendar" aria-label="日历">
      {notice && token && <p className="notice">{notice}</p>}
      {mode === "month" ? <MonthView /> : <TimeGrid days={days} />}
    </section>
  );
}

function useShortcuts() {
  useEffect(() => {
    const keys: Record<string, () => void> = {
      t: goToday,
      arrowleft: () => step(-1),
      arrowright: () => step(1),
      d: () => setMode("day"),
      w: () => setMode("week"),
      m: () => setMode("month"),
      n: () => void openEventEditor(null),
      c: () => openTodoEditor(null),
      escape: () => setState({ card: null, inboxOpen: false }),
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.isComposing) return;
      const { token, editor } = getState();
      if (!token || editor) return;
      if ((e.target as Element).closest?.("input, textarea, select, [contenteditable]")) return;
      const action = keys[e.key.toLowerCase()];
      if (!action) return;
      e.preventDefault();
      action();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
}

export function App() {
  useShortcuts();
  const token = useCal((s) => s.token);
  return (
    <div className="app" data-locked={!token}>
      <aside className="sidebar">
        <Brand />
        <NowCard />
        <TodoPanel />
        <MiniMonth />
      </aside>
      <main className="main">
        <Toolbar />
        <Calendar />
      </main>
      <EventCard />
      <Editor />
      <Toast />
      <ConnectGate />
    </div>
  );
}
