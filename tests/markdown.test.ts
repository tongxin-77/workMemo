// 内容 / 备注的 Markdown 渲染与右键菜单可用操作。运行：npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { attBase, externalHref, imageSrc, renderMarkdown } from "../src/utils/markdown.ts";
import { memoActions } from "../src/utils/actions.ts";
import type { Memo } from "../src/api/index.ts";

test("原始 HTML 一律转义，不产生标签", () => {
  const h = renderMarkdown('<script>alert(1)</script>\n\n<img src=x onerror="alert(1)">\n\n<a href="javascript:alert(1)">x</a>');
  assert.ok(!/<script|<img|<a /i.test(h), h);
  assert.match(h, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/);
});

test("javascript: / vbscript: / data: 链接不生成 <a>", () => {
  for (const u of ["javascript:alert(1)", "JAVASCRIPT:alert(1)", "vbscript:msgbox(1)", "data:text/html;base64,PHNjcmlwdD4="]) {
    const h = renderMarkdown(`[点我](${u})`);
    assert.ok(!h.includes("<a"), `${u} → ${h}`);
  }
});

test("外部链接带 target/rel，裸网址自动成链接", () => {
  const h = renderMarkdown("见 [文档](https://example.com/a) 和 https://example.org");
  assert.match(h, /<a href="https:\/\/example\.com\/a" target="_blank" rel="noopener noreferrer">文档<\/a>/);
  assert.match(h, /<a href="https:\/\/example\.org" target="_blank" rel="noopener noreferrer">/);
});

test("点击只放行 http(s) / mailto", () => {
  const el = (href: string | null) => ({ closest: () => (href == null ? null : { getAttribute: () => href }) }) as unknown as EventTarget;
  assert.equal(externalHref(el("https://example.com")), "https://example.com");
  assert.equal(externalHref(el("mailto:zhangsan@example.com")), "mailto:zhangsan@example.com");
  assert.equal(externalHref(el("javascript:alert(1)")), null);
  assert.equal(externalHref(el("#x")), null);
  assert.equal(externalHref(el(null)), null);
  assert.equal(externalHref(null), null);
});

test("标题、列表、代码、表格、换行、待办", () => {
  const h = renderMarkdown("# 标题\n- 一\n- 二\n\n```\nlet a = 1;\n```\n\n| 列 | 值 |\n| - | - |\n| 甲 | 1 |\n\n第一行\n第二行\n\n- [ ] 待办\n- [x] 已办");
  for (const t of ["<h1>标题</h1>", "<li>一</li>", "<pre><code>let a = 1;", "<table>", "<td>甲</td>", "第一行<br>", '<li class="task"><span class="cbx" aria-hidden="true"></span>待办', '<span class="cbx on"']) {
    assert.ok(h.includes(t), `缺少 ${t}\n${h}`);
  }
  // 原文里写的 <li>[ ] 只是文字，不会被当成待办
  assert.ok(!renderMarkdown("`<li>[ ] x`").includes("cbx"));
});

test("附件图片：att: 改写到 wmatt 协议，懒加载，带 data-att", () => {
  const base = attBase("12", true);
  assert.equal(base, "http://wmatt.localhost/12/");
  assert.equal(attBase("_tmp", false), "wmatt://localhost/_tmp/");
  const h = renderMarkdown("截图：\n\n![image](att:0a1b-c2.png)", base);
  assert.match(h, /<img src="http:\/\/wmatt\.localhost\/12\/0a1b-c2\.png" alt="image" loading="lazy" data-att="0a1b-c2\.png">/);
  assert.ok(!renderMarkdown("![image](att:0a1b-c2.png)").includes("<img"), "没给 base（如内容字段）不显示");
});

test("图片地址只放行 att: 与 https，其余显示为文字", () => {
  const base = attBase("3", true);
  assert.match(renderMarkdown("![logo](https://example.com/a.png)", base), /<img src="https:\/\/example\.com\/a\.png" alt="logo" loading="lazy">/);
  for (const u of ["http://example.com/a.png", "data:image/png;base64,iVBORw0KGgo=", "file:///C:/a.png", "javascript:alert(1)", "att:../../x.png", "att:a/b.png", "att:x.svg", "att:x.png.exe", "wmatt://localhost/1/a.png", "//example.com/a.png", "C:/a.png", "/etc/a.png"]) {
    const h = renderMarkdown(`![x](${u})`, base);
    assert.ok(!h.includes("<img"), `${u} → ${h}`);
  }
  assert.match(renderMarkdown("![a\"b](http://example.com/a.png)", base), /<span class="img-off"[^>]*>\[图片：a&quot;b\]<\/span>/);
  assert.equal(imageSrc("att:a.JPG", "b/"), null, "扩展名按小写");
  assert.equal(imageSrc("att:a.jpeg", "b/"), "b/a.jpeg");
  assert.equal(imageSrc("https://x.example/a b.png"), null);
});

const memo = (o: Partial<Memo> = {}) =>
  ({ id: 7, status: "todo", source: "local", external_type: null, external_id: null, work_dir: null, claude_session_id: null, ...o }) as Memo;

test("右键菜单：状态为除当前外的其余三项，复制本地 ID", () => {
  const a = memoActions(memo({ status: "doing" }), { zentaoReady: false, hasClaude: false });
  assert.deepEqual(a.statuses, ["todo", "done", "shelved"]);
  assert.equal(a.copyId, "#7");
  assert.equal(a.claude, null);
  assert.equal(a.folder, false);
  assert.equal(a.push, false);
});

test("右键菜单：Claude 打开/新开、文件夹、同步到禅道按条件出现", () => {
  const c = { zentaoReady: true, hasClaude: true };
  assert.equal(memoActions(memo(), c).claude, "new");
  const linked = memoActions(memo({ claude_session_id: "s1", work_dir: "C:\\w" }), c);
  assert.equal(linked.claude, "open");
  assert.equal(linked.folder, true);
  assert.equal(linked.push, true);
  const zt = memoActions(memo({ source: "zentao", external_type: "bug", external_id: "123" }), c);
  assert.equal(zt.push, false, "禅道条目不再推送");
  assert.equal(zt.copyId, "Bug#123");
  assert.equal(memoActions(memo({ source: "feishu" }), { zentaoReady: false, hasClaude: true }).push, false, "禅道未就绪");
});
