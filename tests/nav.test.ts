// 左侧导航的筛选规则。运行：npm test（Node 内置测试 + 类型剥离，无额外依赖）
import { test } from "node:test";
import assert from "node:assert/strict";
import * as nav from "../src/utils/scope.ts";
import { addDays, archiveGroups, byDue, bySort, dropPlace, groupOf } from "../src/utils/due.ts";
import type { Memo } from "../src/api/index.ts";

const T = "2026-12-15";

test("今日到期 = 截止 ≤ 今天的未完成条目（含逾期，不含已搁置）", () => {
  const q = nav.buildQuery("today", {}, T)!;
  assert.equal(q.due_from, null);
  assert.equal(q.due_to, T);
  assert.deepEqual(q.status, ["todo", "doing"]);
});

test("今日到期与筛选行状态取交集", () => {
  assert.deepEqual(nav.buildQuery("today", { status: ["doing"] }, T)!.status, ["doing"]);
  assert.equal(nav.buildQuery("today", { status: ["done"] }, T), null);
});

test("类型只由筛选行决定", () => {
  assert.equal(nav.buildQuery("all", { type: "requirement" }, T)!.type, "requirement");
  assert.equal(nav.buildQuery("today", { type: "task" }, T)!.type, "task");
  assert.equal(nav.buildQuery("all", {}, T)!.type, null);
});

test("状态筛选为已完成时时间线显示全部已完成，不限近 7 天", () => {
  assert.ok(nav.onlyDone({ status: ["done"] }));
  assert.ok(!nav.onlyDone({}));
  assert.ok(!nav.onlyDone({ status: ["todo", "done"] }));
  assert.deepEqual(nav.buildQuery("all", { status: ["done"] }, T)!.status, ["done"]);
  const old = { status: "done", completed_at: `${addDays(-30)} 10:00:00`, due_date: null } as Memo;
  assert.equal(groupOf(old), null); // 默认仍只看近 7 天
  assert.equal(groupOf(old, true), "done");
});

test("点导航写入筛选行；筛选行改得与导航矛盾时导航回到全部", () => {
  for (const s of ["all", "today", "questions"] as const) {
    const p = nav.scopePreset(s);
    assert.equal(p.type, "", s);
    assert.ok(nav.scopeFits(s, p.status), s);
  }
  assert.ok(nav.scopeFits("today", "doing"));
  assert.ok(!nav.scopeFits("today", "done"));
});

test("待确认 = 有 AI 追问的条目，可与筛选行（含项目）组合", () => {
  const q = nav.buildQuery("questions", { type: "requirement", project_id: 3 }, T)!;
  assert.equal(q.has_questions, true);
  assert.equal(q.type, "requirement");
  assert.equal(q.project_id, 3);
  assert.equal(nav.buildQuery("all", {}, T)!.has_questions, null);
  assert.deepEqual(nav.scopePreset("questions"), { type: "", status: "" });
  assert.ok(nav.scopeFits("questions", "done"));
});

test("归档：其他范围排除已归档的，归档范围只看已归档的并可与筛选行组合", () => {
  assert.equal(nav.buildQuery("all", {}, T)!.archived, null);
  assert.equal(nav.buildQuery("today", {}, T)!.archived, null);
  const q = nav.buildQuery("archive", { keyword: "报表", status: ["done"] }, T)!;
  assert.equal(q.archived, "only");
  assert.equal(q.keyword, "报表");
  assert.deepEqual(q.status, ["done"]);
  assert.deepEqual(nav.scopePreset("archive"), { type: "", status: "" });
  assert.ok(nav.scopeFits("archive", "shelved"));
});

test("会议：不是条目范围，点导航清空类型 / 状态预设，任何状态都不会把导航打回全部", () => {
  assert.deepEqual(nav.scopePreset("meeting"), { type: "", status: "" });
  assert.ok(nav.scopeFits("meeting", "done"));
  assert.ok(nav.scopeFits("meeting", "open"));
  const q = nav.buildQuery("meeting", {}, T)!;
  assert.equal(q.archived, null);
  assert.equal(q.has_questions, null);
});

const mk = (id: number, sort_key: number | null, due_date: string | null = null, archived_at: string | null = null) =>
  ({ id, sort_key, due_date, archived_at, priority: "medium" }) as Memo;

test("组内排序：有 sort_key 的升序在前，都没有的按原规则", () => {
  const rows = [mk(1, null, "2026-12-01"), mk(2, 5), mk(3, null, "2026-11-01"), mk(4, -1)];
  rows.sort(bySort(byDue));
  assert.deepEqual(rows.map((m) => m.id), [4, 2, 3, 1]);
});

test("归档视图按归档月份分组，新的在前", () => {
  const g = archiveGroups([mk(1, null, null, "2026-11-30T10:00:00"), mk(2, null, null, "2026-12-02T09:00:00"), mk(3, null, null, "2026-12-20T09:00:00")]);
  assert.deepEqual(g.map((x) => [x.name, x.rows.map((m) => m.id)]), [["2026年12月", [3, 2]], ["2026年11月", [1]]]);
});

test("拖动落点：上下相邻条目与新顺序", () => {
  assert.deepEqual(dropPlace([1, 2, 3], 2), { before: 1, after: 3, group: [1, 2, 3] });
  assert.deepEqual(dropPlace([2, 1, 3], 2), { before: null, after: 1, group: [2, 1, 3] });
  assert.deepEqual(dropPlace([1, 3, 2], 2), { before: 3, after: null, group: [1, 3, 2] });
});
