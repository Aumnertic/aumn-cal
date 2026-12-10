export type Category = "general" | "meeting" | "class" | "deadline" | "contest" | "personal" | "infra";
export type Horizon = "short" | "quarter" | "semester" | "year" | "long_term";

export interface CalEvent {
  id: string;
  occurrence_id?: string | null;
  title: string;
  description: string;
  location: string | null;
  category: Category;
  event_kind: "span" | "point" | string;
  all_day: boolean;
  start_at_ms: number;
  end_at_ms: number;
  start_date: string | null;
  end_date: string | null;
  timezone: string;
  rrule: string | null;
  status: "confirmed" | "tentative" | "cancelled" | "dismissed" | string;
  version: number;
  created_at_ms: number;
}

export interface Todo {
  id: string;
  title: string;
  notes: string;
  list_slug: string;
  parent_id: string | null;
  due_date: string | null;
  due_at_ms: number | null;
  scheduled_event_id?: string | null;
  goal_id?: string | null;
  tracked_item_id?: string | null;
  priority: number;
  source?: string;
  source_ref?: string | null;
  status: "todo" | "done" | "tentative" | "cancelled" | "dismissed" | string;
  version: number;
  created_at_ms: number;
  completed_at_ms: number | null;
}

export interface Milestone {
  id: string;
  title: string;
  done: boolean;
  target_date?: string | null;
}

export interface GoalStats {
  milestones_done: number;
  milestones_total: number;
  todos_done: number;
  todos_total: number;
  tracking_completed: number;
  tracking_total: number;
  computed_progress_pct: number;
}

export interface Goal {
  id: string;
  source: string;
  source_ref: string | null;
  external_id: string | null;
  title: string;
  summary: string;
  category: Category;
  horizon: Horizon;
  target_date: string | null;
  milestones: Milestone[];
  progress_pct: number | null;
  priority: number;
  status: "active" | "paused" | "completed" | "archived" | string;
  status_reason: string | null;
  completed_at_ms: number | null;
  version: number;
  created_at_ms: number;
  updated_at_ms: number;
  stats: GoalStats;
}

export interface TrackedItem {
  id: string;
  source: string;
  source_ref: string | null;
  external_id: string | null;
  title: string;
  background: string;
  goal_id: string | null;
  event_id: string | null;
  todo_id: string | null;
  refs: string[];
  priority: number;
  current_state: string;
  status: "active" | "paused" | "completed" | "cancelled" | string;
  status_reason: string | null;
  completed_at_ms: number | null;
  update_count: number;
  last_effective_at_ms: number | null;
  version: number;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface TrackedUpdate {
  id: string;
  item_id: string;
  seq: number;
  title: string;
  current_state: string;
  description: string;
  effective_at_ms: number;
  created_at_ms: number;
  updated_at_ms: number;
  source_kind: string | null;
  source_event_id: string | null;
  source_ref: string | null;
  notified: boolean;
}

export interface TrackedItemDetail extends TrackedItem {
  updates: TrackedUpdate[];
  has_more: boolean;
  next_cursor: string | null;
  todos: Todo[];
}

export interface Local {
  date: string;
  time: string;
  minute: number;
}

/** An event with its wall-clock position resolved in the display timezone. */
export interface Ev extends CalEvent {
  key: string;
  tentative: boolean;
  start: Local;
  end: Local;
}

export type Mode = "day" | "week" | "month";
export type Surface = "calendar" | "todos" | "tracking" | "goals";
export type SidebarTab = "todos" | "tracking" | "goals";
export type Connection = "offline" | "retry" | "online";

export interface EventDraft {
  date: string;
  endDate?: string;
  start?: string;
  end?: string;
  allDay?: boolean;
}

export interface TodoDraft {
  due_date?: string | null;
  list_slug?: string;
  parent_id?: string | null;
  goal_id?: string | null;
  tracked_item_id?: string | null;
  priority?: number;
}

export interface GoalDraft {
  category?: Category;
  horizon?: Horizon;
  target_date?: string | null;
}

export interface TrackingDraft {
  goal_id?: string | null;
  todo_id?: string | null;
  event_id?: string | null;
}

export type EditorState =
  | { kind: "event"; item: CalEvent | null; draft?: EventDraft; confirm?: boolean }
  | { kind: "todo"; item: Todo | null; draft?: TodoDraft }
  | { kind: "goal"; item: Goal | null; draft?: GoalDraft }
  | { kind: "tracking"; item: TrackedItem | null; draft?: TrackingDraft };
