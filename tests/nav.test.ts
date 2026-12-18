// 左侧导航的筛选规则。运行：npm test（Node 内置测试 + 类型剥离，无额外依赖）
import { test } from "node:test";
import assert from "node:assert/strict";
import * as nav from "../src/utils/scope.ts";
import { addDays, groupOf } from "../src/utils/due.ts";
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
