import type { ListQuery, MemoStatus, MemoType, QueryFilter } from "../api";

/** 左侧导航（预设范围）；meeting 不是条目范围，主区域换成会议页（第 19 节） */
export type Scope = "all" | "today" | "questions" | "archive" | "meeting";

const OPEN: MemoStatus[] = ["todo", "doing"];

/** 点左侧导航时写入筛选行的类型/状态（标签、关键字不动） */
export function scopePreset(s: Scope): { type: "" | MemoType; status: string } {
  if (s === "today") return { type: "", status: "open" };
  return { type: "", status: "" };
}

/** 筛选行的状态是否仍符合导航；不符合时导航回到“全部” */
export function scopeFits(s: Scope, status: string): boolean {
  if (s === "today") return ["open", "todo", "doing"].includes(status);
  return true;
}

/** 状态筛选只选了“已完成”时，时间线的已完成组显示全部，不限近 7 天 */
export function onlyDone(f: QueryFilter): boolean {
  return f.status?.length === 1 && f.status[0] === "done";
}

/** 左侧导航（预设范围）与筛选行（或 AI 查询条件）取交集；交集为空时返回 null，不查库 */
export function buildQuery(scope: Scope, f: QueryFilter, today: string): ListQuery | null {
  const type: MemoType | null = f.type ?? null;
  let status: MemoStatus[] | null = f.status?.length ? f.status : null;
  const dueFrom = f.due_from ?? null;
  let dueTo = f.due_to ?? null;
  if (scope === "today") {
    // 今日到期 = 截止 ≤ 今天（含逾期）的未完成条目
    if (dueFrom && dueFrom > today) return null;
    if (!dueTo || dueTo > today) dueTo = today;
    status = (status ?? OPEN).filter((s) => OPEN.includes(s));
  }
  if (status && !status.length) return null;
  return {
    ...f,
    type,
    status,
    due_from: dueFrom,
    due_to: dueTo,
    has_questions: scope === "questions" ? true : null, // 待确认 = 有 AI 追问的条目
    archived: scope === "archive" ? "only" : null, // 其他范围默认排除已归档的
    page_size: 0, // 时间线/看板需要全部匹配条目，数据量小（万条以内）不分页
  };
}
