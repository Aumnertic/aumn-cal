import type { Category, Horizon } from "../types";

export const CATEGORIES: { value: Category; label: string }[] = [
  { value: "general", label: "日程" },
  { value: "meeting", label: "会议" },
  { value: "class", label: "课程" },
  { value: "deadline", label: "截止" },
  { value: "contest", label: "比赛" },
  { value: "personal", label: "个人" },
  { value: "infra", label: "基础设施" },
];

export const CATEGORY_LABEL: Record<string, string> = Object.fromEntries(
  CATEGORIES.map((c) => [c.value, c.label]),
);

export const HORIZONS: { value: Horizon; label: string }[] = [
  { value: "short", label: "短期" },
  { value: "quarter", label: "本季" },
  { value: "semester", label: "本学期" },
  { value: "year", label: "年度" },
  { value: "long_term", label: "长期" },
];

export const HORIZON_LABEL: Record<string, string> = Object.fromEntries(
  HORIZONS.map((h) => [h.value, h.label]),
);

export const PRIORITIES: { value: number; label: string }[] = [
  { value: 0, label: "低" },
  { value: 1, label: "次要" },
  { value: 2, label: "普通" },
  { value: 3, label: "紧急" },
];

export const PRIORITY_LABEL: Record<number, string> = Object.fromEntries(
  PRIORITIES.map((p) => [p.value, p.label]),
);
