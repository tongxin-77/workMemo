// 第 5 步同步相关的前端纯函数。运行：npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { groupPlan, idChip, lastSyncText, memoIds, previewMessage, srcBadge, syncMessage } from "../src/utils/sync.ts";
import type { PlanItem } from "../src/api/index.ts";

test("同步结果提示：四个计数，有问题时附第一条", () => {
  const r = { created: 2, updated: 1, completed: 0, removed: 1, skipped: 0, writeback_ok: 0, errors: [], at: "2026-12-15T09:42:00" };
  assert.equal(syncMessage(r), "同步完成：新增 2 · 更新 1 · 完成 0 · 移除 1");
  assert.equal(
    syncMessage({ ...r, errors: ["禅道：无法连接禅道", "x"] }),
    "同步完成：新增 2 · 更新 1 · 完成 0 · 移除 1；2 个问题：禅道：无法连接禅道",
  );
  assert.equal(
    syncMessage({ ...r, skipped: 1, writeback_ok: 2 }),
    "同步完成：新增 2 · 更新 1 · 完成 0 · 移除 1；回写成功 2 条；已跳过 1 条：本地已修改",
  );
});

test("预览无变化：已是最新，带回写结果；取消时说明未写入", () => {
  const pv = { preview_id: "pv1", items: [], errors: [], writeback_ok: 0, writeback_failed: 0, at: "2026-12-15T09:42:00" };
  assert.equal(previewMessage(pv), "已是最新");
  assert.equal(previewMessage({ ...pv, writeback_ok: 1, errors: ["1 条回写仍失败"] }), "已是最新；回写成功 1 条；1 个问题：1 条回写仍失败");
  assert.equal(previewMessage({ ...pv, writeback_ok: 1 }, true), "已取消同步，本地未写入；回写成功 1 条");
});

test("预览分组：新增 / 更新 / 完成 / 来源已移除，顺序固定，空组不显示", () => {
  const it = (id: number, kind: PlanItem["kind"]) => ({ id, kind }) as PlanItem;
  const g = groupPlan([it(1, "remove"), it(2, "create"), it(3, "remove"), it(4, "complete")]);
  assert.deepEqual(g.map((x) => [x.label, x.items.map((i) => i.id)]), [["新增", [2]], ["完成", [4]], ["来源已移除", [1, 3]]]);
});

test("已同步时间：今天只显示时分，其他日子带月-日", () => {
  assert.equal(lastSyncText("2026-12-15T09:42:10", "2026-12-15"), "09:42");
  assert.equal(lastSyncText("2026-12-14T18:05:00", "2026-12-15"), "12-14 18:05");
  assert.equal(lastSyncText("", "2026-12-15"), "");
});

test("来源小标：飞书蓝、禅道青，本地没有", () => {
  assert.deepEqual(srcBadge({ source: "feishu", external_type: "record", external_id: "a/b/c" })?.cls, "fs");
  const zt = srcBadge({ source: "zentao", external_type: "bug", external_id: "201" })!;
  assert.equal(zt.cls, "zt");
  assert.equal(zt.tip, "在禅道中打开Bug #201");
  assert.equal(srcBadge({ source: "local", external_type: null, external_id: null }), null);
});

test("ID 小标：禅道任务/Bug 显示禅道号，本地与飞书显示本地 id", () => {
  const base = { id: 12, source: "local" as const, external_type: null, external_id: null };
  assert.deepEqual(idChip(base), { text: "#12", tip: "点击复制本地 ID" });
  assert.equal(idChip({ ...base, source: "zentao", external_type: "task", external_id: "5306" }).text, "#5306");
  assert.deepEqual(idChip({ ...base, source: "zentao", external_type: "bug", external_id: "123" }), { text: "Bug#123", tip: "点击复制禅道 Bug 号" });
  assert.equal(idChip({ ...base, source: "feishu", external_type: "record", external_id: "app/tbl/recA1" }).text, "#12");
});

test("编辑弹窗的 ID 列表：本地 id 加来源 id；飞书只取记录 id", () => {
  const base = { id: 12, source: "local" as const, external_type: null, external_id: null };
  assert.deepEqual(memoIds(base), [{ label: "本地 ID", text: "#12" }]);
  assert.deepEqual(memoIds({ ...base, source: "zentao", external_type: "bug", external_id: "123" })[1], { label: "禅道 Bug", text: "#123" });
  assert.deepEqual(memoIds({ ...base, source: "feishu", external_type: "record", external_id: "app/tbl/recA1" })[1], { label: "飞书记录", text: "recA1" });
});
