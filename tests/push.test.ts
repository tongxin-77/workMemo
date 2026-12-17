// §16 推送到禅道的前端纯函数。运行：npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { canPush, draftOf, firstExecution, pushNotes, pushProblem } from "../src/utils/push.ts";
import type { PushOptions } from "../src/api/index.ts";

test("同步到禅道入口：禅道条目不提供；禅道未就绪不提供", () => {
  assert.equal(canPush({ source: "local" }, true), true);
  assert.equal(canPush({ source: "feishu" }, true), true, "飞书条目也能推");
  assert.equal(canPush({ source: "zentao" }, true), false);
  assert.equal(canPush({ source: "local" }, false), false, "未配置或未选项目");
  assert.equal(canPush(null, true), false, "新建中的条目");
});

const opts: PushOptions = {
  projects: [
    { id: 1, name: "演示项目甲", executions: [{ id: 13, name: "迭代3", status: "wait", begin: "2026-12-01", end: "2026-12-31" }, { id: 11, name: "迭代1", status: "doing", begin: "2026-10-01", end: "" }], error: null },
    { id: 2, name: "项目乙", executions: [], error: "禅道 GET /projects/2/executions 返回的不是 JSON（可能无权访问该项目）" },
  ],
  project_id: 1,
  execution_id: 13,
  account: "demo",
  types: [{ value: "devel", label: "开发" }],
};

test("弹窗初始字段：带过标题/内容/截止，优先级映射，类型默认开发，预选执行", () => {
  const m = { title: "导出报表", content: "加一列", due_date: "2026-12-30", priority: "high" as const };
  assert.deepEqual(draftOf(m, opts), { project_id: 1, execution_id: 13, name: "导出报表", desc: "加一列", deadline: "2026-12-30", pri: 2, type: "devel", estimate: null });
  assert.equal(draftOf({ ...m, priority: "medium" }, opts).pri, 3);
  assert.equal(draftOf({ ...m, priority: "low", due_date: null }, { project_id: null, execution_id: null }).pri, 4);
  assert.equal(draftOf({ ...m, due_date: null }, opts).deadline, "");
  assert.equal(firstExecution(opts, 1), 13);
  assert.equal(firstExecution(opts, 2), 0, "无执行");
});

test("确认前校验与说明", () => {
  const d = draftOf({ title: "t", content: "", due_date: "2026-12-30", priority: "medium" }, opts);
  assert.equal(pushProblem(d), "");
  assert.equal(pushProblem({ ...d, execution_id: 0 }), "请选择执行");
  assert.match(pushProblem({ ...d, deadline: "" }), /截止日期/);
  assert.match(pushProblem({ ...d, estimate: -1 }), /预计工时/);
  assert.equal(pushNotes({ status: "todo", source: "local" }).length, 1);
  assert.match(pushNotes({ status: "doing", source: "feishu" }).join(), /开始.*飞书记录保持原样/);
  assert.match(pushNotes({ status: "done", source: "local" })[1], /本次消耗工时/);
});
