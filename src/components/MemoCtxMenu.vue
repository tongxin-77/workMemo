<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, reactive, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { STATUS_LABEL, zentao, type Memo, type MemoStatus } from "../api";
import { memoActions } from "../utils/actions";
import { askNewSession, claude, openClaude, openFolder } from "../utils/claudeState";
import { askPush } from "../utils/pushState";

// 行 / 卡片的右键菜单（也由 ⋯ 按钮、菜单键、Shift+F10 打开）；全局一个，由 MemoList 渲染
const props = defineProps<{ memo: Memo | null; x: number; y: number }>();
const emit = defineEmits<{ close: []; detail: [Memo]; edit: [Memo]; status: [Memo, MemoStatus]; delete: [Memo]; archive: [Memo, boolean] }>();

const el = ref<HTMLElement>();
const pos = reactive({ x: 0, y: 0 });
const acts = computed(() => props.memo && memoActions(props.memo, { zentaoReady: zentao.ready, hasClaude: !!claude.status?.claude_path }));

const close = () => emit("close");
function onDoc(e: Event) {
  if (!el.value?.contains(e.target as Node)) close();
}
function listen(on: boolean) {
  const f = on ? "addEventListener" : "removeEventListener";
  document[f]("mousedown", onDoc, true);
  window[f]("scroll", close, true);
  window[f]("resize", close);
  window[f]("blur", close);
}

watch(
  () => props.memo,
  async (m, old) => {
    if (old && !m) return listen(false);
    if (!m) return;
    if (!old) listen(true);
    Object.assign(pos, { x: props.x, y: props.y });
    await nextTick();
    // 贴着视口边缘时向左 / 向上翻
    const r = el.value!.getBoundingClientRect();
    if (pos.x + r.width > window.innerWidth - 8) pos.x = Math.max(8, pos.x - r.width);
    if (pos.y + r.height > window.innerHeight - 8) pos.y = Math.max(8, window.innerHeight - 8 - r.height);
    el.value!.querySelector("button")?.focus({ preventScroll: true });
  },
);
onBeforeUnmount(() => listen(false));

function run(f: (m: Memo) => unknown) {
  const m = props.memo!;
  close();
  f(m);
}
async function copyId(m: Memo) {
  const t = memoActions(m, { zentaoReady: false, hasClaude: false }).copyId;
  try {
    await writeText(t);
    ElMessage.success(`已复制 ${t}`);
  } catch (e) {
    ElMessage.error(`复制失败：${e}`);
  }
}

/** 上下方向键在菜单项间移动 */
function onKey(e: KeyboardEvent) {
  if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
  e.preventDefault();
  const items = [...el.value!.querySelectorAll<HTMLButtonElement>("button")];
  const k = items.indexOf(document.activeElement as HTMLButtonElement);
  items[(k + (e.key === "ArrowDown" ? 1 : -1) + items.length) % items.length]?.focus();
}
</script>

<template>
  <Teleport to="body">
    <div
      v-if="memo && acts"
      ref="el"
      class="cc-menu ctx"
      role="menu"
      :aria-label="memo.title"
      :style="{ left: pos.x + 'px', top: pos.y + 'px' }"
      @contextmenu.prevent
      @keydown.esc.stop="close"
      @keydown.tab.prevent
      @keydown="onKey"
    >
      <button type="button" role="menuitem" @click="run((m) => emit('detail', m))">查看详情</button>
      <button type="button" role="menuitem" @click="run((m) => emit('edit', m))">编辑</button>
      <hr />
      <p class="lab">改为</p>
      <div class="sts">
        <button v-for="s in acts.statuses" :key="s" type="button" role="menuitem" :class="'s-' + s" @click="run((m) => emit('status', m, s))">
          {{ STATUS_LABEL[s] }}
        </button>
      </div>
      <button v-if="memo.archived_at" type="button" role="menuitem" @click="run((m) => emit('archive', m, false))">取消归档</button>
      <button v-else-if="memo.status === 'done' || memo.status === 'shelved'" type="button" role="menuitem" @click="run((m) => emit('archive', m, true))">归档</button>
      <hr />
      <button type="button" role="menuitem" @click="run(copyId)">复制 ID <code>{{ acts.copyId }}</code></button>
      <button v-if="acts.claude === 'open'" type="button" role="menuitem" @click="run(openClaude)">打开 Claude 会话</button>
      <button v-if="acts.claude" type="button" role="menuitem" @click="run(askNewSession)">新开 Claude 会话</button>
      <button v-if="acts.folder" type="button" role="menuitem" @click="run(openFolder)">打开文件夹</button>
      <button v-if="acts.push" type="button" role="menuitem" @click="run(askPush)">同步到禅道…</button>
      <hr />
      <button type="button" role="menuitem" class="danger" @click="run((m) => emit('delete', m))">删除…</button>
    </div>
  </Teleport>
</template>

<style scoped>
.ctx hr { margin: 4px 6px; border: 0; border-top: 1px solid var(--line); }
.ctx .lab { padding: 2px 10px 2px; font-size: 11.5px; color: var(--ink-3); }
.ctx .sts { display: flex; gap: 4px; padding: 2px 6px 4px; }
.ctx .sts button { flex: 1; width: auto; height: 26px; padding: 0; text-align: center; font-size: 12.5px; border-radius: var(--r-pill); background: rgba(var(--c-ink), 0.05); }
.ctx .sts button:hover, .ctx .sts button:focus-visible { background: var(--accent-soft); color: var(--accent); }
.ctx .sts .s-done:hover, .ctx .sts .s-done:focus-visible { background: var(--green-bg); color: var(--green); }
.ctx code { float: right; font: 11.5px/30px "Cascadia Mono", Consolas, monospace; color: var(--ink-3); }
.ctx .danger { color: var(--red); }
.ctx .danger:hover, .ctx .danger:focus-visible { background: var(--red-bg); }
</style>
