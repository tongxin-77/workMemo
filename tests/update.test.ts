// 检查更新的弹窗与进度规则。运行：npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { autoEnabled, mb, progressPct, shouldPrompt } from "../src/utils/update.ts";

test("启动自动检查默认开启，存过 0 才关闭", () => {
  assert.equal(autoEnabled(null), true);
  assert.equal(autoEnabled("1"), true);
  assert.equal(autoEnabled("0"), false);
});

test("自动检查不再弹出已跳过的版本，手动检查总是弹", () => {
  assert.equal(shouldPrompt(false, "0.1.1", "0.1.1"), false);
  assert.equal(shouldPrompt(false, "0.1.2", "0.1.1"), true);
  assert.equal(shouldPrompt(false, "0.1.1", null), true);
  assert.equal(shouldPrompt(true, "0.1.1", "0.1.1"), true);
});

test("下载进度：总大小未知为 null，其余取整且不超过 100", () => {
  assert.equal(progressPct(100, 0), null);
  assert.equal(progressPct(0, 200), 0);
  assert.equal(progressPct(199, 200), 99);
  assert.equal(progressPct(250, 200), 100);
  assert.equal(mb(3 * 1048576 + 104858), "3.1 MB");
});
