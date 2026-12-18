import type { Memo, PlanItem, PlanKind, SyncPreview, SyncResult } from "../api";

/** 末尾附上：重试成功的回写、跳过条数、第一个问题 */
function tail(s: string, wbOk: number, errors: string[], skipped = 0) {
  if (wbOk) s += `；回写成功 ${wbOk} 条`;
  if (skipped) s += `；已跳过 ${skipped} 条：本地已修改`;
  return errors.length ? `${s}；${errors.length} 个问题：${errors[0]}` : s;
}

/** 确认同步后的提示：新增/更新/完成/移除 条数 */
export function syncMessage(r: SyncResult) {
  const counts = `同步完成：新增 ${r.created} · 更新 ${r.updated} · 完成 ${r.completed} · 移除 ${r.removed}`;
  return tail(counts, r.writeback_ok, r.errors, r.skipped);
}

/** 预览没有变化（不弹窗）或取消预览时的提示；仍带回写结果与问题 */
export function previewMessage(pv: SyncPreview, cancelled = false) {
  return tail(cancelled ? "已取消同步，本地未写入" : "已是最新", pv.writeback_ok, pv.errors);
}

/** 预览分组（顺序固定），空组不显示 */
export const PLAN_GROUPS: { kind: PlanKind; label: string }[] = [
  { kind: "create", label: "新增" },
  { kind: "update", label: "更新" },
  { kind: "complete", label: "完成" },
  { kind: "remove", label: "来源已移除" },
];
export function groupPlan(items: PlanItem[]) {
  return PLAN_GROUPS.map((g) => ({ ...g, items: items.filter((i) => i.kind === g.kind) })).filter((g) => g.items.length);
}

/** 左侧导航底部“已同步 HH:mm”；不是今天的带上月-日 */
export function lastSyncText(at: string, today: string) {
  if (!at) return "";
  const hm = at.slice(11, 16);
  return at.slice(0, 10) === today ? hm : `${at.slice(5, 10)} ${hm}`;
}

/** 来源小标：飞书蓝 fs / 禅道青 zt；本地条目无小标 */
export function srcBadge(m: Pick<Memo, "source" | "external_type" | "external_id">) {
  if (m.source === "feishu") return { cls: "fs", text: "飞书", tip: "在飞书中打开记录" };
  if (m.source === "zentao") {
    const what = m.external_type === "bug" ? "Bug" : "任务";
    return { cls: "zt", text: "禅道", tip: `在禅道中打开${what} #${m.external_id ?? ""}` };
  }
  return null;
}

type IdFields = Pick<Memo, "id" | "source" | "external_type" | "external_id">;

/** 列表/看板的 ID 小标：禅道条目显示禅道号（Bug 加前缀，便于提交信息里写 #号），本地与飞书条目显示本地 id */
export function idChip(m: IdFields) {
  if (m.source === "zentao" && m.external_id) {
    const bug = m.external_type === "bug";
    return { text: bug ? `Bug#${m.external_id}` : `#${m.external_id}`, tip: `点击复制禅道${bug ? " Bug " : "任务"}号` };
  }
  return { text: `#${m.id}`, tip: "点击复制本地 ID" };
}

/** 编辑弹窗列出全部适用的 ID；飞书 external_id 为 app_token/table_id/record_id，只取记录 id */
export function memoIds(m: IdFields) {
  const out = [{ label: "本地 ID", text: `#${m.id}` }];
  if (m.source === "zentao" && m.external_id) {
    out.push({ label: m.external_type === "bug" ? "禅道 Bug" : "禅道任务", text: `#${m.external_id}` });
  }
  if (m.source === "feishu" && m.external_id) out.push({ label: "飞书记录", text: m.external_id.split("/").pop()! });
  return out;
}
