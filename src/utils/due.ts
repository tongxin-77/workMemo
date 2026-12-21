import type { Memo } from "../api";

const WD = "日一二三四五六";

const pad = (n: number) => String(n).padStart(2, "0");
const ymd = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
const parse = (s: string) => new Date(`${s.slice(0, 10)}T00:00:00`);

export const today = () => ymd(new Date());
export const addDays = (n: number) => {
  const d = new Date();
  d.setDate(d.getDate() + n);
  return ymd(d);
};
/** 距今天的天数（负数为已过去） */
export const days = (s: string) => Math.round((parse(s).getTime() - parse(today()).getTime()) / 864e5);
export const md = (s: string) => s.slice(5, 10);
export const weekday = (s: string) => "周" + WD[parse(s).getDay()];
/** 到本周日还有几天 */
export const weekEnd = () => 7 - (new Date().getDay() || 7);

export const isOpen = (m: Memo) => m.status === "todo" || m.status === "doing";

export type GroupKey = "over" | "today" | "tomorrow" | "week" | "later" | "none" | "done";

/** 时间线分组；已完成只看近 7 天（按 completed_at），更早的返回 null 不显示；allDone 时不限天数 */
export function groupOf(m: Memo, allDone = false): GroupKey | null {
  if (m.status === "done") {
    return allDone || (m.completed_at && days(m.completed_at) >= -6) ? "done" : null;
  }
  if (!m.due_date) return "none";
  const d = days(m.due_date);
  if (d < 0) return "over";
  if (d === 0) return "today";
  if (d === 1) return "tomorrow";
  return d <= weekEnd() ? "week" : "later";
}

/** 截止标记：逾期红、今天蓝、明天橙（F7） */
export function dueBadge(m: Memo): { cls: string; text: string; tip?: string } {
  if (m.status === "done") {
    const at = m.completed_at ?? "";
    const when = at.slice(0, 10) === today() ? at.slice(11, 16) : md(at);
    return { cls: "ok", text: `${when} 完成` };
  }
  if (!m.due_date) return { cls: "", text: "—" };
  if (m.status === "shelved") return { cls: "", text: md(m.due_date) };
  const d = days(m.due_date);
  if (d < 0) return { cls: "over", text: `${md(m.due_date)} · 逾期 ${-d} 天`, tip: `已逾期 ${-d} 天` };
  if (d === 0) return { cls: "today", text: "今天" };
  if (d === 1) return { cls: "soon", text: "明天到期" };
  return { cls: "", text: `${md(m.due_date)} ${weekday(m.due_date)}` };
}

export const tagList = (m: Memo) =>
  m.tags
    .split(",")
    .map((t) => t.trim())
    .filter(Boolean);

/** 需求的“提出人·渠道” */
export const whoText = (m: Memo) =>
  m.type === "requirement" && m.person_name ? `${m.person_name}·${m.source_channel || "—"}` : "";

/** 同组排序：截止日期升序，再按优先级 */
export const byDue = (a: Memo, b: Memo) =>
  (a.due_date || "9999").localeCompare(b.due_date || "9999") ||
  ["high", "medium", "low"].indexOf(a.priority) - ["high", "medium", "low"].indexOf(b.priority);

/** 组内排序：有 sort_key 的按升序排在前面，都没有的再按原规则 fallback */
export const bySort =
  (fallback: (a: Memo, b: Memo) => number) =>
  (a: Memo, b: Memo): number =>
    a.sort_key != null && b.sort_key != null
      ? a.sort_key - b.sort_key
      : a.sort_key != null
        ? -1
        : b.sort_key != null
          ? 1
          : fallback(a, b);

/** 归档视图：按归档月份分组（新的在前），组内按归档时间倒序 */
export function archiveGroups(list: Memo[]): { key: string; name: string; rows: Memo[] }[] {
  const rows = [...list].sort((a, b) => (b.archived_at ?? "").localeCompare(a.archived_at ?? ""));
  const out: { key: string; name: string; rows: Memo[] }[] = [];
  for (const m of rows) {
    const key = (m.archived_at ?? "").slice(0, 7);
    if (out[out.length - 1]?.key !== key) out.push({ key, name: key ? `${key.slice(0, 4)}年${Number(key.slice(5, 7))}月` : "未知", rows: [] });
    out[out.length - 1].rows.push(m);
  }
  return out;
}

/** 拖动后的落点：上下相邻条目与该组的新顺序（ids 为拖动后的显示顺序） */
export function dropPlace(ids: number[], id: number): { before: number | null; after: number | null; group: number[] } {
  const i = ids.indexOf(id);
  return { before: i > 0 ? ids[i - 1] : null, after: i >= 0 && i < ids.length - 1 ? ids[i + 1] : null, group: ids };
}
