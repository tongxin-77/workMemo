<script setup lang="ts">
import AiQuestions from "./AiQuestions.vue";
import { computed, ref, watch } from "vue";
import { VueDraggable, type SortableEvent } from "vue-draggable-plus";
import { STATUS_LABEL, TYPE_LABEL, PRIORITY_LABEL, type Memo, type MemoStatus } from "../api";
import { addDays, archiveGroups, byDue, bySort, dropPlace, dueBadge, groupOf, md, tagList, weekday, weekEnd, whoText, type GroupKey } from "../utils/due";
import { idChip, srcBadge } from "../utils/sync";
import { openExternal } from "../utils/hours";
import SyncWarn from "./SyncWarn.vue";
import ClaudeChip from "./ClaudeChip.vue";
import MemoMenu from "./MemoMenu.vue";
import IdChip from "./IdChip.vue";

/** pending：AI 补全中的条目 id，暂列于顶部“刚刚添加”分组；allDone：已完成组不限近 7 天（状态筛选为“已完成”）；
 * archive：归档视图，按归档月份分组；dragOff：不能拖动排序的原因（空 = 可以组内拖动） */
const props = defineProps<{ list: Memo[]; flashId: number | null; pending: number[]; allDone?: boolean; archive?: boolean; dragOff?: string }>();
const emit = defineEmits<{
  detail: [Memo];
  menu: [Memo, number, number];
  status: [Memo, MemoStatus];
  answered: [Memo];
  retry: [Memo];
  reorder: [Memo, number | null, number | null, number[]];
}>();

const GROUPS: [GroupKey | "new", string][] = [
  ["new", "刚刚添加"],
  ["over", "已逾期"],
  ["today", "今天"],
  ["tomorrow", "明天"],
  ["week", "本周"],
  ["later", "以后"],
  ["none", "无截止"],
  ["done", "已完成"],
];

function sub(k: GroupKey | "new") {
  if (k === "today") return `${md(addDays(0))} ${weekday(addDays(0))}`;
  if (k === "tomorrow") return `${md(addDays(1))} ${weekday(addDays(1))}`;
  if (k === "week") return `${md(addDays(2))} 至 ${md(addDays(weekEnd()))}`;
  if (k === "done") return props.allDone ? "" : "近 7 天";
  return "";
}

const byDone = (a: Memo, b: Memo) => (b.completed_at ?? "").localeCompare(a.completed_at ?? "");
const computedGroups = computed(() =>
  props.archive
    ? archiveGroups(props.list).map((g) => ({ ...g, sub: "" }))
    : GROUPS.map(([key, name]) => {
        const rows = props.list.filter((m) => (props.pending.includes(m.id) ? "new" : groupOf(m, props.allDone)) === key);
        rows.sort(bySort(key === "done" ? byDone : byDue));
        return { key: key as string, name, sub: sub(key), rows };
      }).filter((g) => g.rows.length),
);
// 拖动时由 VueDraggable 改写各组的 rows；列表刷新后按新数据重建
const groups = ref(computedGroups.value);
watch(computedGroups, (v) => (groups.value = v));

/** 组内拖动结束：取拖动后的顺序，交给上层写入 sort_key（只能组内拖动，不能跨组） */
function onEnd(e: SortableEvent, key: string) {
  if (e.oldIndex === e.newIndex) return;
  const rows = groups.value.find((g) => g.key === key)?.rows ?? [];
  const id = Number((e.item as HTMLElement).dataset.id);
  const m = rows.find((r) => r.id === id);
  if (!m) return;
  const p = dropPlace(rows.map((r) => r.id), id);
  emit("reorder", m, p.before, p.after, p.group);
}

/** 右键菜单；菜单键 / Shift+F10 触发时没有鼠标坐标，菜单放在行标题下方 */
function onMenu(e: MouseEvent, m: Memo) {
  const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
  if (e.clientX || e.clientY) emit("menu", m, e.clientX, e.clientY);
  else emit("menu", m, r.left + 40, r.bottom - 4);
}

// 勾选时先播放打勾动画再提交
const checking = ref<number | null>(null);
function toggle(m: Memo) {
  if (m.status === "done") return emit("status", m, "todo");
  checking.value = m.id;
  window.setTimeout(() => {
    checking.value = null;
    emit("status", m, "done");
  }, 260);
}
</script>

<template>
  <main class="list" :class="{ nodrag: dragOff || archive }" :aria-label="archive ? '按归档月份分组' : '按截止时间分组'">
    <section v-for="g in groups" :key="g.key" class="group" :class="'g-' + g.key">
      <div class="ghead">
        <h2>{{ g.name }}</h2>
        <span v-if="g.sub" class="d">{{ g.sub }}</span>
        <span class="n">{{ g.rows.length }}</span>
      </div>
      <VueDraggable
        v-model="g.rows"
        :disabled="!!dragOff || archive || g.key === 'new'"
        :group="'tl-' + g.key"
        :animation="150"
        ghost-class="ghost"
        @end="onEnd($event, g.key)"
      >
      <!-- 行必须是 v-for 的直接元素（不能用 <template v-for> 包 v-if，否则每行成为 Fragment，拖动后 Vue 删行会漏删节点，见 BoardView） -->
      <template v-if="g.key === 'new'">
      <div v-for="m in g.rows" :key="m.id" class="row pending">
        <button class="chk" disabled aria-label="AI 识别中" />
        <div class="rmain">
          <span class="pri" style="opacity: 0.1" />
          <span class="title" :title="m.title">{{ m.title }}</span>
          <span class="ai-pending">✨ AI 识别中…</span>
        </div>
        <span /><span />
      </div>
      </template>
      <template v-else>
      <div
        v-for="m in g.rows"
        :key="m.id"
        class="row"
        :class="[m.status, { flash: flashId === m.id, checking: checking === m.id }]"
        :data-id="m.id"
        tabindex="0"
        @click="emit('detail', m)"
        @keydown.enter.self="emit('detail', m)"
        @contextmenu.prevent="onMenu($event, m)"
      >
        <button
          class="chk"
          :aria-label="m.status === 'done' ? '重新打开' : '标记完成'"
          :aria-pressed="m.status === 'done'"
          @click.stop="toggle(m)"
        >
          <svg width="10" height="8" aria-hidden="true"><path d="M1 4l3 3 5-6" stroke="#fff" stroke-width="1.7" fill="none" /></svg>
        </button>
        <div class="rmain">
          <span class="pri" :class="m.priority" :title="'优先级 ' + PRIORITY_LABEL[m.priority]" />
          <button v-if="srcBadge(m)" class="src" :class="srcBadge(m)!.cls" :title="srcBadge(m)!.tip" @click.stop="openExternal(m.external_url)">{{ srcBadge(m)!.text }}</button>
          <span class="title" :title="m.title">{{ m.title }}</span>
          <SyncWarn :memo="m" @retry="emit('retry', m)" />
          <span class="chips">
            <IdChip v-bind="idChip(m)" />
            <span v-if="m.project_name" class="proj" :class="{ off: !m.project_active }" :title="m.project_active ? '项目' : '项目（已停用）'">{{ m.project_name }}</span>
            <span class="chip" :class="{ req: m.type === 'requirement' }">{{ TYPE_LABEL[m.type] }}</span>
            <span v-if="m.status === 'doing' || m.status === 'shelved'" class="chip" :class="'st-' + m.status">{{ STATUS_LABEL[m.status] }}</span>
            <span v-if="whoText(m)" class="chip who">{{ whoText(m) }}</span>
            <span v-for="t in tagList(m)" :key="t" class="chip tag">#{{ t }}</span>
            <AiQuestions :memo="m" @answered="emit('answered', $event)" />
            <ClaudeChip :memo="m" />
            <MemoMenu @open="(x, y) => emit('menu', m, x, y)" />
          </span>
        </div>
        <span class="due" :class="dueBadge(m).cls" :title="dueBadge(m).tip">{{ dueBadge(m).text }}</span>
        <span class="acts">详情</span>
      </div>
      </template>
      </VueDraggable>
    </section>
    <p v-if="!groups.length" class="empty">没有符合条件的条目。换个筛选条件，或在上方一句话新建。</p>
  </main>
</template>

<style scoped>
.list { overflow: auto; padding: 0 8px 24px 0; scrollbar-width: thin; scrollbar-color: rgba(var(--c-accent), 0.25) transparent; }
.group { position: relative; }
.group::before { content: ""; position: absolute; left: 15px; top: 0; bottom: 0; width: 2px; border-radius: 1px; background: linear-gradient(var(--mist-1), rgba(var(--c-lilac), 0.45)); }
.ghead { position: sticky; top: 0; z-index: 2; border-radius: 10px; display: flex; align-items: center; gap: 10px; padding: 14px 0 6px;
  background: linear-gradient(rgba(var(--c-ghead), 0.96) 70%, rgba(var(--c-ghead), 0)); backdrop-filter: blur(6px); }
.ghead::before { content: ""; width: 12px; height: 12px; flex: none; margin: 0 10px; border-radius: 50%; background: rgb(var(--c-hi)); box-shadow: 0 0 0 2px var(--lilac); }
.ghead h2 { font: 600 15px/1 var(--font-d); letter-spacing: 0.04em; }
.ghead .d { font-size: 12px; color: var(--ink-3); }
.ghead .n { font-size: 12px; color: var(--ink-2); background: rgba(var(--c-ink), 0.06); padding: 0 8px; border-radius: 9px; line-height: 18px; }
.g-over .ghead::before { background: var(--red); box-shadow: 0 0 0 4px var(--red-bg); }
.g-over .ghead h2 { color: var(--red); }
.g-today .ghead::before { background: var(--accent); box-shadow: 0 0 0 4px var(--accent-soft); }
.g-tomorrow .ghead::before { background: var(--amber-dot); box-shadow: 0 0 0 4px var(--amber-bg); }
.g-new .ghead::before { background: linear-gradient(135deg, var(--accent), var(--lilac)); box-shadow: 0 0 0 4px rgba(var(--c-lilac), 0.25); }
.g-new .ghead h2 { color: var(--accent); }
.row.pending { cursor: default; }
.row.pending:hover { background: none; box-shadow: none; }
.row.pending .title { color: var(--ink-3); }
.chk:disabled { opacity: 0.4; }
.g-done .ghead::before { background: var(--green); box-shadow: 0 0 0 4px var(--green-bg); }

.row { position: relative; display: grid; grid-template-columns: 32px 1fr auto 52px; align-items: center; column-gap: 10px; min-height: 46px; padding: 4px 8px 4px 0;
  border-radius: var(--r-md); cursor: pointer; transition: background 0.15s, box-shadow 0.15s; }
.row:hover { background: rgba(var(--c-hi), 0.8); box-shadow: 0 4px 16px -8px rgba(var(--c-shadow), 0.25); }
.chk { width: 20px; height: 20px; margin-left: 6px; border-radius: 50%; background: var(--chk-bg); box-shadow: inset 0 0 0 1.5px rgba(var(--c-accent), 0.4); display: grid; place-items: center;
  position: relative; z-index: 1; transition: box-shadow 0.15s, background 0.2s, transform 0.2s var(--ease); }
.chk:hover { box-shadow: inset 0 0 0 2px var(--accent); background: rgb(var(--c-hi)); }
.chk svg { opacity: 0; transform: scale(0.5); transition: all 0.2s var(--ease); }
.chk path { stroke: var(--on-accent); }
.row.done .chk, .row.checking .chk { background: var(--green); box-shadow: none; }
.row.done .chk svg, .row.checking .chk svg { opacity: 1; transform: none; }
.row.checking .chk { transform: scale(1.15); }
.rmain { display: flex; align-items: center; gap: 8px; min-width: 0; }
.title { font-size: 14.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; max-width: 340px; }
.row.done .title { color: var(--ink-3); text-decoration: line-through; text-decoration-color: rgba(var(--c-ink), 0.3); }
.row.shelved .title { color: var(--ink-3); }
.chips { display: flex; gap: 4px; flex: none; align-items: center; }
.acts { opacity: 0; transition: opacity 0.15s; font-size: 12px; color: var(--accent); text-align: right; }
.row:hover .acts, .row:focus-within .acts { opacity: 1; }
.list:not(.nodrag) .row:not(.pending) { cursor: grab; }
.row.ghost { opacity: 0.4; background: var(--accent-soft); }
.empty { padding: 48px 0; text-align: center; color: var(--ink-3); font-size: 13px; }
</style>
