import type { Category } from "../types";

export const CATEGORIES: { value: Category; label: string }[] = [
  { value: "general", label: "日程" },
  { value: "meeting", label: "会议" },
  { value: "class", label: "课程" },
  { value: "deadline", label: "截止" },
  { value: "contest", label: "比赛" },
  { value: "personal", label: "个人" },
  { value: "infra", label: "基础设施" },
];

export const CATEGORY_LABEL: Record<string, string> = Object.fromEntries(CATEGORIES.map((c) => [c.value, c.label]));
