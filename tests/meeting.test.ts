// 会议页的纯函数（第 19 节）。运行：npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { SPEAKER_HUES, canAdopt, currentIndex, defaultTitle, fmtMs, fmtStarted, levelPct, parseTodos, speakerHue, speakerName, statusText, todoDraft } from "../src/utils/meeting.ts";

test("说话人颜色：相邻说话人颜色不同，按 idx 循环，无说话人为 null", () => {
  const n = SPEAKER_HUES.length;
  assert.equal(new Set(SPEAKER_HUES).size, n, "色相不重复");
  for (let i = 0; i < n - 1; i++) assert.notEqual(speakerHue(i), speakerHue(i + 1));
  assert.equal(speakerHue(n), speakerHue(0));
  assert.equal(speakerHue(n + 3), speakerHue(3));
  assert.equal(speakerHue(null), null);
  assert.equal(speakerHue(-1), null);
});

const segs = [
  { start_ms: 0, end_ms: 1500 },
  { start_ms: 1500, end_ms: 4000 },
  { start_ms: 5000, end_ms: 8000 },
];

test("当前播放句：开始 ≤ t < 结束；句间空隙、开头之前、结尾之后都没有当前句", () => {
  assert.equal(currentIndex(segs, 0), 0);
  assert.equal(currentIndex(segs, 1499), 0);
  assert.equal(currentIndex(segs, 1500), 1, "边界归下一句");
  assert.equal(currentIndex(segs, 4500), -1, "句间空隙");
  assert.equal(currentIndex(segs, 7999), 2);
  assert.equal(currentIndex(segs, 8000), -1);
  assert.equal(currentIndex(segs, -1), -1);
  assert.equal(currentIndex([], 100), -1);
});

test("当前播放句：长列表二分结果与线性查找一致", () => {
  const many = Array.from({ length: 500 }, (_, i) => ({ start_ms: i * 1000, end_ms: i * 1000 + 700 }));
  for (const t of [0, 699, 700, 999, 123_456, 499_699, 499_700, 600_000]) {
    const lin = many.findIndex((s) => s.start_ms <= t && t < s.end_ms);
    assert.equal(currentIndex(many, t), lin, String(t));
  }
});

test("时长与时间格式", () => {
  assert.equal(fmtMs(0), "0:00");
  assert.equal(fmtMs(61_999), "1:01");
  assert.equal(fmtMs(3_600_000 + 5 * 60_000 + 7_000), "1:05:07");
  assert.equal(fmtMs(-5), "0:00");
  assert.equal(defaultTitle(new Date(2026, 0, 5, 9, 3)), "会议 2026-01-05 09:03");
  assert.equal(fmtStarted("2026-12-21T10:05:33"), "2026-12-21 10:05");
});

test("状态文字：校正中带进度", () => {
  assert.equal(statusText("recording"), "录音中");
  assert.equal(statusText("processing"), "校正中");
  assert.equal(statusText("processing", 0.426), "校正中 42%");
  assert.equal(statusText("done"), "完成");
  assert.equal(statusText("failed"), "失败");
});

test("句子上的说话人名：关联了人员显示人员名，人员找不到时退回说话人名称", () => {
  const names: Record<number, string> = { 7: "张三" };
  const pn = (id: number) => names[id];
  assert.equal(speakerName({ label: "说话人1", person_id: 7 }, pn), "张三");
  assert.equal(speakerName({ label: "产品", person_id: null }, pn), "产品");
  assert.equal(speakerName({ label: "说话人2", person_id: 99 }, pn), "说话人2");
  assert.equal(speakerName(undefined, pn), "");
});

test("音量条：-60 dB 以下为 0，0 dB 为 100", () => {
  assert.equal(levelPct(0), 0);
  assert.equal(levelPct(NaN), 0);
  assert.equal(levelPct(0.0005), 0);
  assert.equal(levelPct(1), 100);
  assert.equal(levelPct(0.01), 33);
  assert.equal(levelPct(2), 100);
});

const todo = { index: 2, title: "报表加一列", content: "", owner: "张三", project: "项目A", due_date: "2026-12-25", quote: "加一列", start_ms: 65000, memo_id: null };

test("待办 JSON：没有或损坏时为空列表", () => {
  assert.deepEqual(parseTodos(null), []);
  assert.deepEqual(parseTodos(""), []);
  assert.deepEqual(parseTodos("{bad"), []);
  assert.deepEqual(parseTodos('{"a":1}'), []);
  assert.deepEqual(parseTodos(JSON.stringify([todo])), [todo]);
});

test("待办编辑副本：负责人、项目按名称找 id，找不到为 null", () => {
  const people = [{ id: 7, name: "张三" }];
  const projects = [{ id: 3, name: "项目A" }];
  assert.deepEqual(todoDraft(todo, people, projects), { title: "报表加一列", person_id: 7, project_id: 3, due_date: "2026-12-25" });
  assert.deepEqual(todoDraft({ ...todo, owner: "王五", project: null, due_date: null }, people, projects), {
    title: "报表加一列",
    person_id: null,
    project_id: null,
    due_date: null,
  });
});

test("接上录音：只在空闲且后端确实在录这场会议时接上", () => {
  assert.equal(canAdopt(5, { busy: false, recordingId: 5 }), true);
  assert.equal(canAdopt(5, { busy: true, recordingId: 5 }), false, "已有录音或正在开始录音时不接");
  assert.equal(canAdopt(5, { busy: false, recordingId: null }), false, "后端没在录音（如开始失败、记录已删）");
  assert.equal(canAdopt(5, { busy: false, recordingId: 6 }), false, "后端在录别的会议");
});
