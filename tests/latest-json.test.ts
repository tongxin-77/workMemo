// 发布脚本从 CHANGELOG 截取更新说明。运行：npm test
import { test } from "node:test";
import assert from "node:assert/strict";
// @ts-expect-error 纯 JS 脚本，无类型声明
import { notesFrom, versionSection } from "../scripts/latest-json.mjs";

const log = `# 更新日志

## [未发布]

## [0.2.0] - 2026-01-02

- 新功能

## [0.1.0] - 2026-01-01

首个版本。

[未发布]: https://example.com/compare/v0.2.0...HEAD
[0.2.0]: https://example.com/v0.2.0
`;

test("notesFrom 取该版本及更早各段，不含链接定义", () => {
  assert.equal(notesFrom(log, "0.2.0"), "## [0.2.0] - 2026-01-02\n\n- 新功能\n\n## [0.1.0] - 2026-01-01\n\n首个版本。");
  assert.equal(notesFrom(log, "0.3.0"), null);
});

test("versionSection 只取该版本段正文", () => {
  assert.equal(versionSection(log, "0.2.0"), "- 新功能");
  assert.equal(versionSection(log, "0.1.0"), "首个版本。");
});
