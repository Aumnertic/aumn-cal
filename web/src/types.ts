export type Category = "general" | "meeting" | "class" | "deadline" | "contest" | "personal" | "infra";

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
  status: "todo" | "done" | "tentative" | "cancelled" | "dismissed" | string;
  version: number;
  created_at_ms: number;
  completed_at_ms: number | null;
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
}

export type EditorState =
  | { kind: "event"; item: CalEvent | null; draft?: EventDraft; confirm?: boolean }
  | { kind: "todo"; item: Todo | null; draft?: TodoDraft };
