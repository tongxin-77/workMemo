// 拖动列表模板的结构约束。运行：npm test
// 跨列 / 组内拖动时 SortableJS 会把卡片节点搬走再由 vue-draggable-plus 插回原列（按元素下标，不认 Vue 的文本锚点）。
// 若列表项写成 <template v-for> 包 v-if，每项会编译成带首尾锚点的 Fragment，插回后节点不在锚点之间，
// Vue 删除该项时只删锚点，卡片节点残留（看板“进行中”列留下半透明残影）。所以 v-for 必须直接写在卡片元素上。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { parse } from "vue/compiler-sfc";

type Node = { type: number; tag?: string; props?: { type: number; name: string }[]; children?: Node[]; branches?: Node[] };
const ELEMENT = 1;
const IF = 9;
const DIRECTIVE = 7;

/** 列表项（带 v-for 的节点）是否都是元素本身而不是 <template>；返回违规的 v-for 数 */
function badLoops(file: string): { draggables: number; bad: number } {
  const ast = parse(readFileSync(new URL(`../src/components/${file}`, import.meta.url), "utf8")).descriptor.template!.ast as Node;
  let draggables = 0;
  let bad = 0;
  const hasFor = (n: Node) => n.props?.some((p) => p.type === DIRECTIVE && p.name === "for");
  // 看 VueDraggable 的直接子节点，穿过不带 v-for 的 <template v-if> 包装
  const checkItems = (nodes: Node[]) => {
    for (const n of nodes) {
      if (n.type === IF) checkItems(n.branches!.flatMap((b) => b.children ?? []));
      if (n.type !== ELEMENT) continue;
      if (hasFor(n)) bad += +(n.tag === "template");
      else if (n.tag === "template") checkItems(n.children ?? []);
    }
  };
  const walk = (n: Node) => {
    if (n.type === ELEMENT && n.tag === "VueDraggable") {
      draggables++;
      checkItems(n.children ?? []);
    }
    for (const c of [...(n.children ?? []), ...(n.branches ?? [])]) walk(c);
  };
  walk(ast);
  return { draggables, bad };
}

for (const file of ["BoardView.vue", "TimelineView.vue"]) {
  test(`${file}：拖动列表项直接用 v-for 渲染元素，不用 <template v-for> 包装`, () => {
    const r = badLoops(file);
    assert.ok(r.draggables > 0, "应找到 VueDraggable");
    assert.equal(r.bad, 0);
  });
}
