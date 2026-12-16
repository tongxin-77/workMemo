// §15 Claude 会话联动的前端纯函数。运行：npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { baseName, inDir, initialPrompt, mergeDirs, normDir, recentDirs, relTime, sameDir, statusLines } from "../src/utils/claude.ts";
import type { ClaudeSession } from "../src/api/index.ts";

test("相对时间", () => {
  const now = Date.UTC(2026, 11, 16, 12, 0);
  assert.equal(relTime(now - 20_000, now), "刚刚");
  assert.equal(relTime(now - 5 * 60_000, now), "5 分钟前");
  assert.equal(relTime(now - 3 * 3600_000, now), "3 小时前");
  assert.equal(relTime(now - 30 * 3600_000, now), "昨天");
  assert.equal(relTime(now - 5 * 86400_000, now), "5 天前");
  assert.match(relTime(now - 40 * 86400_000, now), /^\d{1,2}-\d{1,2}$/);
});

test("目录：比较、末段、最近目录去重", () => {
  assert.equal(normDir("C:/Work/My App/"), normDir("c:\\work\\my app"));
  assert.equal(baseName("C:\\代码\\my app\\"), "my app");
  assert.ok(inDir("c:/work/app/sub", "C:\\Work\\App\\"));
  assert.ok(inDir("C:\\work\\app", "C:\\work\\app"));
  assert.ok(!inDir("C:\\work\\app2", "C:\\work\\app"));
  assert.ok(!inDir("C:\\work\\app", ""));
  assert.equal(baseName("D:\\"), "D:");
  const s = (cwd: string, t: number) => ({ id: String(t), title: "", cwd, last_active: t }) as ClaudeSession;
  assert.deepEqual(recentDirs([s("C:\\a", 3), s("c:/a/", 2), s("C:\\b", 1)]), ["C:\\a", "C:\\b"]);
  assert.deepEqual(recentDirs([s("C:\\a", 3), s("C:\\b", 2)], 1), ["C:\\a"]);
});

test("工作目录候选：合并、去重、去空、限量；同目录判断", () => {
  assert.deepEqual(
    mergeDirs([["D:\\repo", null, " ", "C:\\a"], ["c:/a/", "C:\\b", "d:\\REPO\\"]]),
    ["D:\\repo", "C:\\a", "C:\\b"],
  );
  assert.deepEqual(mergeDirs([["C:\\a", "C:\\b", "C:\\c"]], 2), ["C:\\a", "C:\\b"]);
  assert.deepEqual(mergeDirs([]), []);
  assert.ok(sameDir("C:/Work/App/", "c:\\work\\app"));
  assert.ok(!sameDir("C:\\work\\app", "C:\\work\\app\\sub"));
  assert.ok(!sameDir(null, "C:\\a"));
  assert.ok(!sameDir("", ""));
});

test("初始提示 = 标题 + 内容", () => {
  assert.equal(initialPrompt(" 修复登录 ", "记住我失效\n"), "修复登录\n\n记住我失效");
  assert.equal(initialPrompt("只有标题", "  "), "只有标题");
});

test("设置里的检测状态", () => {
  const base = { claude_path: "C:\\c.exe", claude_version: "2.1.348", tether_path: "C:\\t.exe", tether_version: "0.8.1", tether_supported: false, opener: "wt" };
  assert.deepEqual(statusLines(base), { claude: "已安装 v2.1.348", tether: "v0.8.1（不支持一键打开，需 ≥0.9.0）", ok: true });
  assert.equal(statusLines({ ...base, tether_version: "0.9.0", tether_supported: true }).tether, "v0.9.0（支持一键打开）");
  assert.equal(statusLines({ ...base, claude_path: null, claude_version: null }).claude, "未检测到");
  assert.equal(statusLines({ ...base, tether_path: null, tether_version: null }).tether, "未安装（用 Windows Terminal 等打开）");
  assert.equal(statusLines(null).claude, "检测中…");
});
