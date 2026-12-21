import { useEffect, useMemo } from "react";
import { useCal, getState, setState } from "./store";
import {
  bootstrap,
  goToday,
  logout,
  openEventEditor,
  openTodoEditor,
  setMode,
  setSurface,
  step,
  visibleDays,
} from "./actions";
import { Toolbar } from "./components/Toolbar";
import { NowCard } from "./components/NowCard";
import { TodoPanel, TodosBoard } from "./components/TodoPanel";
import { MiniMonth } from "./components/MiniMonth";
import { TimeGrid } from "./components/TimeGrid";
import { MonthView } from "./components/MonthView";
import { TrackingPanel } from "./components/TrackingPanel";
import { GoalPanel } from "./components/GoalPanel";
import { EventCard } from "./components/EventCard";
import { Editor } from "./components/Editor";
import { AccessGate, Toast } from "./components/Overlays";

const CONNECTION_LABEL = { online: "实时同步", retry: "正在重连", offline: "未连接" } as const;

function Brand() {
  const connection = useCal((s) => s.connection);
  return (
    <div className="brand">
      <span className="brand-mark">
        <img src="/cal-mark.svg" width="17" height="17" alt="" />
      </span>
      <span className="brand-name">Cal</span>
      <button
        type="button"
        className="conn"
        data-state={connection}
        title={connection === "online" ? "点击退出登录" : CONNECTION_LABEL[connection]}
        onClick={() => { if (getState().authenticated && confirm("退出当前 Cal 登录会话？")) void logout(); }}
      >
        <i />{CONNECTION_LABEL[connection]}
      </button>
    </div>
  );
}

function MainSurface() {
  const day = useCal((s) => s.day);
  const mode = useCal((s) => s.mode);
  const surface = useCal((s) => s.surface);
  const notice = useCal((s) => s.notice);
  const authenticated = useCal((s) => s.authenticated);
  const days = useMemo(() => visibleDays(day, mode), [day, mode]);

  if (surface === "todos") return <TodosBoard />;
  if (surface === "tracking") return <TrackingPanel />;
  if (surface === "goals") return <GoalPanel />;

  return (
    <section className="calendar" aria-label="日历">
      {notice && authenticated && <p className="notice">{notice}</p>}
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
      k: () => setSurface("tracking"),
      g: () => setSurface("goals"),
      c: () => openTodoEditor(null),
      escape: () => setState({ card: null, inboxOpen: false, selectedTodoId: null }),
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.isComposing) return;
      const { authenticated, editor, surface } = getState();
      if (!authenticated || editor) return;
      if ((e.target as Element).closest?.("input, textarea, select, [contenteditable]")) return;
      const key = e.key.toLowerCase();
      if (key === "n") {
        if (surface === "calendar") {
          e.preventDefault();
          void openEventEditor(null);
        } else if (surface === "todos") {
          e.preventDefault();
          openTodoEditor(null);
        }
        return;
      }
      const action = keys[key];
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
  useEffect(() => {
    void bootstrap();
  }, []);
  const authenticated = useCal((s) => s.authenticated);
  const authChecked = useCal((s) => s.authChecked);
  const onPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const tile = (e.target as HTMLElement).closest?.<HTMLElement>(
      ".now-card, .side-track-card, .side-goal-card, .board-item-card",
    );
    if (!tile) return;
    const r = tile.getBoundingClientRect();
    tile.style.setProperty("--mx", `${e.clientX - r.left}px`);
    tile.style.setProperty("--my", `${e.clientY - r.top}px`);
  };

  return (
    <>
      <div className="wallpaper-stage" aria-hidden="true">
        <img className="wallpaper-img" src="/cal-backdrop.jpg" alt="" />
      </div>
      <div className="wallpaper-scrim" aria-hidden="true" />
      <div className="app" data-locked={authChecked && !authenticated} onPointerMove={onPointerMove}>
        <aside className="sidebar">
          <Brand />
          <NowCard />
          <TodoPanel />
          <MiniMonth />
        </aside>
        <main className="main">
          <Toolbar />
          <MainSurface />
        </main>
        <EventCard />
        <Editor />
        <Toast />
        <AccessGate />
      </div>
    </>
  );
}
