import type { ListQuery, MemoStatus, MemoType, QueryFilter } from "../api";

/** 左侧导航（预设范围） */
export type Scope = "all" | "task" | "requirement" | "today" | "questions" | "done";

const OPEN: MemoStatus[] = ["todo", "doing"];

/** 点左侧导航时写入筛选行的类型/状态（标签、关键字不动） */
export function scopePreset(s: Scope): { type: "" | MemoType; status: string } {
  if (s === "task" || s === "requirement") return { type: s, status: "" };
  if (s === "today") return { type: "", status: "open" };
  if (s === "done") return { type: "", status: "done" };
  return { type: "", status: "" };
}

/** 筛选行的类型/状态是否仍符合导航；不符合时导航回到“全部” */
export function scopeFits(s: Scope, type: string, status: string): boolean {
  if (s === "task" || s === "requirement") return type === s;
  if (s === "today") return ["open", "todo", "doing"].includes(status);
  if (s === "done") return status === "done";
  return true;
}

/** 左侧导航（预设范围）与筛选行（或 AI 查询条件）取交集；交集为空时返回 null，不查库 */
export function buildQuery(scope: Scope, f: QueryFilter, today: string): ListQuery | null {
  let type: MemoType | null = f.type ?? null;
  if (scope === "task" || scope === "requirement") {
    if (type && type !== scope) return null;
    type = scope;
  }
  let status: MemoStatus[] | null = f.status?.length ? f.status : null;
  const dueFrom = f.due_from ?? null;
  let dueTo = f.due_to ?? null;
  if (scope === "today") {
    // 今日到期 = 截止 ≤ 今天（含逾期）的未完成条目
    if (dueFrom && dueFrom > today) return null;
    if (!dueTo || dueTo > today) dueTo = today;
    status = (status ?? OPEN).filter((s) => OPEN.includes(s));
  } else if (scope === "done") {
    status = (status ?? ["done"]).filter((s) => s === "done");
  }
  if (status && !status.length) return null;
  return {
    ...f,
    type,
    status,
    due_from: dueFrom,
    due_to: dueTo,
    has_questions: scope === "questions" ? true : null, // 待确认 = 有 AI 追问的条目
    page_size: 0, // 时间线/看板需要全部匹配条目，数据量小（万条以内）不分页
  };
}
