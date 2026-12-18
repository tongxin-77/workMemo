<script setup lang="ts">
import AiQuestions from "./AiQuestions.vue";
import { ref } from "vue";
import { PRIORITY_LABEL, TYPE_LABEL, type Memo, type MemoStatus } from "../api";
import { byDue, dueBadge, tagList, whoText } from "../utils/due";
import { idChip, srcBadge } from "../utils/sync";
import { openExternal } from "../utils/hours";
import SyncWarn from "./SyncWarn.vue";
import ClaudeChip from "./ClaudeChip.vue";
import MemoMenu from "./MemoMenu.vue";
import IdChip from "./IdChip.vue";

/** pending：AI 补全中的条目 id，显示为虚线卡片置于“待处理”列顶部 */
const props = defineProps<{ list: Memo[]; flashId: number | null; pending: number[] }>();
const emit = defineEmits<{ detail: [Memo]; menu: [Memo, number, number]; status: [Memo, MemoStatus]; answered: [Memo]; retry: [Memo] }>();

const LANES: [MemoStatus, string, string][] = [
  ["todo", "待处理", "rgba(var(--c-ink), .3)"],
  ["doing", "进行中", "var(--accent)"],
  ["done", "已完成", "var(--green)"],
  ["shelved", "已搁置", "rgba(var(--c-ink), .15)"],
];

const isPending = (m: Memo) => props.pending.includes(m.id);
const cards = (st: MemoStatus) =>
  props.list.filter((m) => m.status === st).sort((a, b) => +isPending(b) - +isPending(a) || byDue(a, b));

// HTML5 拖放：拖到另一列即改状态
const dragging = ref<Memo | null>(null);
const overLane = ref<MemoStatus | null>(null);

function onDragStart(e: DragEvent, m: Memo) {
  dragging.value = m;
  if (e.dataTransfer) {
    e.dataTransfer.effectAllowed = "move";
    e.dataTransfer.setData("text/plain", String(m.id));
  }
}
function onDragEnd() {
  dragging.value = null;
  overLane.value = null;
}
/** 右键菜单；菜单键 / Shift+F10 触发时没有鼠标坐标，菜单放在卡片左下 */
function onMenu(e: MouseEvent, m: Memo) {
  const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
  if (e.clientX || e.clientY) emit("menu", m, e.clientX, e.clientY);
  else emit("menu", m, r.left + 12, r.bottom - 4);
}
function onDrop(st: MemoStatus) {
  const m = dragging.value;
  onDragEnd();
  if (m && m.status !== st) emit("status", m, st);
}
</script>

<template>
  <div class="board">
    <section
      v-for="[st, name, color] in LANES"
      :key="st"
      class="lane"
      :class="['l-' + st, { over: overLane === st }]"
      @dragover.prevent="dragging && (overLane = st)"
      @dragleave.self="overLane === st && (overLane = null)"
      @drop.prevent="onDrop(st)"
    >
      <header>
        <i :style="{ background: color }" />
        <h2>{{ name }}</h2>
        <span class="n">{{ cards(st).length }}</span>
      </header>
      <p v-if="st === 'done'" class="hint">拖到这里即完成</p>
      <div class="cards">
        <template v-for="m in cards(st)" :key="m.id">
        <article v-if="isPending(m)" class="card pending">
          <div class="t"><span>{{ m.title }}</span></div>
          <div class="meta"><span class="ai-pending">✨ AI 识别中…</span></div>
        </article>
        <article
          v-else
          class="card"
          :class="{ dragging: dragging?.id === m.id, flash: flashId === m.id }"
          draggable="true"
          tabindex="0"
          @dragstart="onDragStart($event, m)"
          @dragend="onDragEnd"
          @click="emit('detail', m)"
          @keydown.enter.self="emit('detail', m)"
          @contextmenu.prevent="onMenu($event, m)"
        >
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
        </article>
        </template>
      </div>
    </section>
  </div>
</template>

<style scoped>
.board { position: absolute; inset: 0; display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; padding: 12px 0 16px; }
.lane { display: flex; flex-direction: column; min-height: 0; border-radius: var(--r-lg); background: rgba(var(--c-hi), 0.38); border: 1px solid rgba(var(--c-edge), 0.6); transition: background 0.15s, box-shadow 0.15s; }
.lane.over { background: rgba(var(--c-hi), 0.7); box-shadow: inset 0 0 0 2px rgba(var(--c-accent), 0.45); }
.lane header { display: flex; align-items: center; gap: 8px; padding: 12px 14px 6px; }
.lane header i { width: 8px; height: 8px; border-radius: 50%; }
.lane h2 { font: 600 13.5px var(--font-d); }
.lane header .n { margin-left: auto; font-size: 12px; color: var(--ink-3); font-variant-numeric: tabular-nums; }
.lane .hint { padding: 0 14px 6px; font-size: 11.5px; color: var(--ink-3); }
.cards { flex: 1; overflow: auto; padding: 4px 8px 12px; display: flex; flex-direction: column; gap: 8px; scrollbar-width: thin; scrollbar-color: rgba(var(--c-accent), 0.2) transparent; }
.card { position: relative; background: rgba(var(--c-hi), 0.88); border-radius: var(--r-md); padding: 10px 12px 10px 16px; border: 1px solid transparent; cursor: grab;
  box-shadow: 0 1px 2px rgba(var(--c-shadow), 0.06); transition: border-color 0.15s, box-shadow 0.15s; }
.card:hover { border-color: rgba(var(--c-accent), 0.25); box-shadow: 0 6px 18px -8px rgba(var(--c-shadow), 0.3); }
.card.dragging { opacity: 0.45; }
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
