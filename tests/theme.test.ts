// 外观模式切换规则。运行：npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { isDark, nextMode, parseMode } from "../src/utils/theme.ts";

test("导航按钮按 系统→浅色→深色 循环", () => {
  assert.deepEqual([nextMode("system"), nextMode("light"), nextMode("dark")], ["light", "dark", "system"]);
});

test("未保存或非法值默认跟随系统；跟随系统时取系统深浅", () => {
  assert.equal(parseMode(null), "system");
  assert.equal(parseMode("bogus"), "system");
  assert.equal(isDark("system", true), true);
  assert.equal(isDark("system", false), false);
  assert.equal(isDark("light", true), false);
  assert.equal(isDark("dark", false), true);
});
