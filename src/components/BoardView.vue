<script setup lang="ts">
import AiQuestions from "./AiQuestions.vue";
import { computed, ref, watch } from "vue";
import { VueDraggable, type SortableEvent } from "vue-draggable-plus";
import { PRIORITY_LABEL, TYPE_LABEL, type Memo, type MemoStatus } from "../api";
import { byDue, bySort, dropPlace, dueBadge, tagList, whoText } from "../utils/due";
import { idChip, srcBadge } from "../utils/sync";
import { openExternal } from "../utils/hours";
import SyncWarn from "./SyncWarn.vue";
import ClaudeChip from "./ClaudeChip.vue";
import MemoMenu from "./MemoMenu.vue";
import IdChip from "./IdChip.vue";

/** pending：AI 补全中的条目 id，显示为虚线卡片置于“待处理”列顶部；dragOff：不能拖动排序的原因（空 = 列内可排序；跨列改状态始终可用） */
const props = defineProps<{ list: Memo[]; flashId: number | null; pending: number[]; dragOff?: string }>();
const emit = defineEmits<{
  detail: [Memo];
  menu: [Memo, number, number];
  answered: [Memo];
  retry: [Memo];
  reorder: [Memo, number | null, number | null, number[]];
  /** 跨列：改状态，并放在落点（before / after / 该列新顺序；不能排序时只改状态） */
  move: [Memo, MemoStatus, number | null, number | null, number[]];
}>();

const LANES: [MemoStatus, string, string][] = [
  ["todo", "待处理", "rgba(var(--c-ink), .3)"],
  ["doing", "进行中", "var(--accent)"],
  ["done", "已完成", "var(--green)"],
  ["shelved", "已搁置", "rgba(var(--c-ink), .15)"],
];

const isPending = (m: Memo) => props.pending.includes(m.id);
const lanesOf = () =>
  Object.fromEntries(
    LANES.map(([st]) => [st, props.list.filter((m) => m.status === st).sort((a, b) => +isPending(b) - +isPending(a) || bySort(byDue)(a, b))]),
  ) as Record<MemoStatus, Memo[]>;
// 拖动时由 VueDraggable 改写各列；列表刷新（含改状态被取消后的重新加载）后按新数据重建
const source = computed(lanesOf);
const lanes = ref(source.value);
watch(source, (v) => (lanes.value = v));

// vue-draggable-plus：列内拖动 = 排序；拖到另一列 = 改状态并放在落点
const dragging = ref<number | null>(null);
function onEnd(e: SortableEvent) {
  dragging.value = null;
  const from = (e.from as HTMLElement).dataset.st as MemoStatus;
  const to = (e.to as HTMLElement).dataset.st as MemoStatus;
  const id = Number((e.item as HTMLElement).dataset.id);
  if (from === to && e.oldIndex === e.newIndex) return;
  const m = props.list.find((x) => x.id === id);
  if (!m) return;
  const p = dropPlace(lanes.value[to].filter((x) => !isPending(x)).map((x) => x.id), id);
  if (from === to) emit("reorder", m, p.before, p.after, p.group);
  else emit("move", m, to, p.before, p.after, p.group);
}
/** 右键菜单；菜单键 / Shift+F10 触发时没有鼠标坐标，菜单放在卡片左下 */
function onMenu(e: MouseEvent, m: Memo) {
  e.preventDefault();
  const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
  if (e.clientX || e.clientY) emit("menu", m, e.clientX, e.clientY);
  else emit("menu", m, r.left + 12, r.bottom - 4);
}
</script>

<template>
  <div class="board">
    <section v-for="[st, name, color] in LANES" :key="st" class="lane" :class="'l-' + st">
      <header>
        <i :style="{ background: color }" />
        <h2>{{ name }}</h2>
        <span class="n">{{ lanes[st].length }}</span>
      </header>
      <p v-if="st === 'done'" class="hint">拖到这里即完成</p>
      <VueDraggable
        v-model="lanes[st]"
        class="cards"
        :data-st="st"
        group="board"
        :sort="!dragOff"
        :animation="150"
        filter=".pending"
        ghost-class="ghost"
        @start="dragging = Number(($event.item as HTMLElement).dataset.id)"
        @end="onEnd"
      >
        <!-- 卡片必须是 v-for 的直接元素：包一层 <template v-for> + v-if 会让每张卡片成为带首尾锚点的 Fragment，
             跨列时 SortableJS 把卡片节点搬回原列后它已不在锚点之间，Vue 移除 Fragment 时漏删它，原列留下半透明残影 -->
        <article
          v-for="m in lanes[st]"
          :key="m.id"
          class="card"
          :class="isPending(m) ? 'pending' : { dragging: dragging === m.id, flash: flashId === m.id }"
          :data-id="isPending(m) ? undefined : m.id"
          :tabindex="isPending(m) ? undefined : 0"
          @click="isPending(m) || emit('detail', m)"
          @keydown.enter.self="isPending(m) || emit('detail', m)"
          @contextmenu="isPending(m) || onMenu($event, m)"
        >
          <template v-if="isPending(m)">
            <div class="t"><span>{{ m.title }}</span></div>
            <div class="meta"><span class="ai-pending">✨ AI 识别中…</span></div>
          </template>
          <template v-else>
          <span class="pri" :class="m.priority" :title="'优先级 ' + PRIORITY_LABEL[m.priority]" />
          <div class="t">
            <button v-if="srcBadge(m)" class="src" :class="srcBadge(m)!.cls" :title="srcBadge(m)!.tip" @click.stop="openExternal(m.external_url)">{{ srcBadge(m)!.text }}</button>
            <span>{{ m.title }}</span>
            <SyncWarn :memo="m" @retry="emit('retry', m)" />
          </div>
          <div class="meta">
            <IdChip v-bind="idChip(m)" />
            <span v-if="m.project_name" class="proj" :class="{ off: !m.project_active }" :title="m.project_active ? '项目' : '项目（已停用）'">{{ m.project_name }}</span>
            <span class="chip" :class="{ req: m.type === 'requirement' }">{{ TYPE_LABEL[m.type] }}</span>
            <span v-if="whoText(m)" class="chip who">{{ whoText(m) }}</span>
            <AiQuestions :memo="m" @answered="emit('answered', $event)" />
            <ClaudeChip :memo="m" />
            <MemoMenu @open="(x, y) => emit('menu', m, x, y)" />
            <span class="due" :class="dueBadge(m).cls" :title="dueBadge(m).tip">{{ dueBadge(m).text }}</span>
          </div>
          <div v-if="tagList(m).length" class="tags">
            <span v-for="t in tagList(m)" :key="t">#{{ t }}</span>
          </div>
          </template>
        </article>
      </VueDraggable>
    </section>
  </div>
</template>

<style scoped>
.board { position: absolute; inset: 0; display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; padding: 12px 0 16px; }
.lane { display: flex; flex-direction: column; min-height: 0; border-radius: var(--r-lg); background: rgba(var(--c-hi), 0.38); border: 1px solid rgba(var(--c-edge), 0.6); transition: background 0.15s, box-shadow 0.15s; }
.lane:has(.ghost) { background: rgba(var(--c-hi), 0.7); box-shadow: inset 0 0 0 2px rgba(var(--c-accent), 0.45); }
.lane header { display: flex; align-items: center; gap: 8px; padding: 12px 14px 6px; }
.lane header i { width: 8px; height: 8px; border-radius: 50%; }
.lane h2 { font: 600 13.5px var(--font-d); }
.lane header .n { margin-left: auto; font-size: 12px; color: var(--ink-3); font-variant-numeric: tabular-nums; }
.lane .hint { padding: 0 14px 6px; font-size: 11.5px; color: var(--ink-3); }
.cards { flex: 1; overflow: auto; padding: 4px 8px 12px; display: flex; flex-direction: column; gap: 8px; scrollbar-width: thin; scrollbar-color: rgba(var(--c-accent), 0.2) transparent; }
.card { position: relative; background: rgba(var(--c-hi), 0.88); border-radius: var(--r-md); padding: 10px 12px 10px 16px; border: 1px solid transparent; cursor: grab;
  box-shadow: 0 1px 2px rgba(var(--c-shadow), 0.06); transition: border-color 0.15s, box-shadow 0.15s; }
.card:hover { border-color: rgba(var(--c-accent), 0.25); box-shadow: 0 6px 18px -8px rgba(var(--c-shadow), 0.3); }
.card.dragging, .card.ghost { opacity: 0.45; }
.card .pri { position: absolute; left: 6px; top: 12px; bottom: 12px; height: auto; width: 3px; }
.card .t { display: flex; align-items: flex-start; gap: 6px; font-weight: 500; line-height: 1.45; }
.card .t span { flex: 1; min-width: 0; overflow-wrap: anywhere; }
.card .t .warn, .l-done .card .t .warn { flex: none; color: var(--amber); text-decoration: none; }
.card .t .src { margin-top: 1px; }
.card .meta { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin-top: 8px; }
.card .meta .due { margin-left: auto; }
.card .tags { margin-top: 6px; font-size: 11.5px; color: var(--ink-3); display: flex; flex-wrap: wrap; gap: 8px; }
.card.pending { border: 1px dashed rgba(var(--c-accent), 0.45); cursor: default; }
.card.pending .t span { color: var(--ink-3); }
.l-done .card .t span { color: var(--ink-3); text-decoration: line-through; text-decoration-color: rgba(var(--c-ink), 0.3); }
.l-shelved .card { background: rgba(var(--c-hi), 0.62); }
</style>
