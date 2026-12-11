import { useSyncExternalStore } from "react";
import type {
  Connection,
  EditorState,
  Ev,
  Goal,
  Mode,
  SidebarTab,
  Surface,
  Todo,
  TrackedItem,
  TrackedItemDetail,
  Workday,
} from "./types";
import { today, monthStart } from "./time";

export interface Toast {
  id: number;
  message: string;
  undo?: () => void;
}

export interface CardState {
  event: Ev;
  rect: { top: number; left: number; right: number; bottom: number };
}

export interface CalState {
  authenticated: boolean;
  authChecked: boolean;
  reloginUrl: string;
  connection: Connection;
  /** first successful load done — afterwards we never show a blank loading page */
  ready: boolean;
  /** key of the window whose data is in `events` (monthStart of the grid) */
  loadedKey: string;
  day: string;
  mode: Mode;
  surface: Surface;
  sidebarTab: SidebarTab;
  mini: string;
  /** -1 / 1 when the last navigation paged backwards / forwards (drives slide direction) */
  direction: number;
  events: Ev[];
  upcoming: Ev[];
  todos: Todo[];
  goals: Goal[];
  trackedItems: TrackedItem[];
  selectedGoalId: string | null;
  selectedTrackingId: string | null;
  selectedTodoId: string | null;
  trackingDetail: TrackedItemDetail | null;
  trackingLoading: boolean;
  eventProposals: Ev[];
  todoProposals: Todo[];
  editor: EditorState | null;
  card: CardState | null;
  inboxOpen: boolean;
  toast: Toast | null;
  notice: string;
  /** todo currently being dragged from the sidebar onto the calendar */
  draggingTodo: Todo | null;
  /** official holidays / make-up workdays keyed by YYYY-MM-DD */
  workdays: Record<string, Workday>;
}

let state: CalState = {
  authenticated: false,
  authChecked: false,
  reloginUrl: "/auth/login",
  connection: "offline",
  ready: false,
  loadedKey: "",
  day: today(),
  mode: "week",
  surface: "calendar",
  sidebarTab: "todos",
  mini: monthStart(today()),
  direction: 0,
  events: [],
  upcoming: [],
  todos: [],
  goals: [],
  trackedItems: [],
  selectedGoalId: null,
  selectedTrackingId: null,
  selectedTodoId: null,
  trackingDetail: null,
  trackingLoading: false,
  eventProposals: [],
  todoProposals: [],
  editor: null,
  card: null,
  inboxOpen: false,
  toast: null,
  notice: "",
  draggingTodo: null,
  workdays: {},
};

const listeners = new Set<() => void>();
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => listeners.delete(listener);
};

export const getState = () => state;

export function setState(patch: Partial<CalState> | ((current: CalState) => Partial<CalState>)) {
  state = { ...state, ...(typeof patch === "function" ? patch(state) : patch) };
  listeners.forEach((listener) => listener());
}

/** Select a stable slice of state. Selectors must return existing references, not new objects. */
export function useCal<T>(selector: (current: CalState) => T): T {
  return useSyncExternalStore(subscribe, () => selector(state));
}
