// §16 推送到禅道：纯函数（无运行时依赖，npm test 直接测）
import type { Memo, Priority, PushInput, PushOptions } from "../api";

/** 本地优先级 → 禅道 pri：高 2 / 中 3 / 低 4 */
export const ZT_PRI: Record<Priority, number> = { high: 2, medium: 3, low: 4 };

/** 只对非禅道条目、且禅道已配置并选了项目时提供“同步到禅道” */
export function canPush(m: Pick<Memo, "source"> | null | undefined, zentaoReady: boolean) {
  return !!m && zentaoReady && m.source !== "zentao";
}

/** 弹窗初始字段：标题/内容/截止/优先级带过去，类型默认开发，预选项目与执行 */
export function draftOf(m: Pick<Memo, "title" | "content" | "due_date" | "priority">, o: Pick<PushOptions, "project_id" | "execution_id">): PushInput {
  return {
    project_id: o.project_id ?? 0,
    execution_id: o.execution_id ?? 0,
    name: m.title,
    desc: m.content,
    deadline: m.due_date ?? "",
    pri: ZT_PRI[m.priority],
    type: "devel",
    estimate: null,
  };
}

/** 选了项目后默认取它最近的未关闭执行（列表已按开始日期倒序） */
export function firstExecution(o: PushOptions, projectId: number) {
  return o.projects.find((p) => p.id === projectId)?.executions[0]?.id ?? 0;
}

/** 确认前的校验；返回第一条问题，无问题为空串 */
export function pushProblem(d: PushInput) {
  if (!d.project_id) return "请选择禅道项目";
  if (!d.execution_id) return "请选择执行";
  if (!d.name.trim()) return "请填写任务名";
  if (!/^\d{4}-\d{2}-\d{2}$/.test(d.deadline)) return "请填写截止日期（禅道创建任务必填）";
  if (d.estimate != null && !(d.estimate >= 0 && d.estimate <= 1000)) return "预计工时需为 0~1000 的数字";
  return "";
}

/** 推送后本地会怎样（弹窗底部说明） */
export function pushNotes(m: Pick<Memo, "status" | "source">) {
  const notes = ["建成后这条备忘转为禅道任务：标题、内容、截止以禅道为准，完成时自动回写；标签、本地备注、工作目录和 Claude 会话保留。"];
  if (m.status === "doing") notes.push("本地是进行中，会同时在禅道中「开始」这个任务。");
  if (m.status === "done") notes.push("本地已完成，建成后接着填本次消耗工时，完成禅道任务。");
  if (m.source === "feishu") notes.push("飞书记录保持原样，之后不再同步到这条备忘。");
  return notes;
}
