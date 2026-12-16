<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import { claudeLinkSession, claudeListSessions, getMemo, SESSION_GONE, type ClaudeSession, type Memo } from "../api";
import { baseName, inDir, relTime } from "../utils/claude";
import { askNewSession, changeWorkDir, claude, openClaude } from "../utils/claudeState";

// §15 编辑弹窗里的“Claude 会话”：一个任务关联一个会话（可换）。下拉列出本机会话（按最后活动排序），
// 默认只看工作目录下的，可切到“全部”；选中即关联。任务还没有工作目录时用会话的 cwd 填上，已有则保留
// （不同时提示，可一键改用会话目录）；取消关联不清目录。改动即时生效，不经过“保存”
const props = defineProps<{ memo: Memo }>();

const cur = ref<Memo>(props.memo);
const sessions = ref<ClaudeSession[] | null>(null);
const open = ref(false);
const all = ref(false);
const busy = ref(false);
const root = ref<HTMLElement>();

watch(() => props.memo, (m) => (cur.value = m));
// 新开会话等在别处改了关联：重新取该条
watch(
  () => claude.changed,
  async () => {
    try {
      cur.value = await getMemo(cur.value.id);
      sessions.value = null;
      load();
    } catch {
      /* 条目已删除 */
    }
  },
);

async function load() {
  try {
    sessions.value = await claudeListSessions();
  } catch (e) {
    sessions.value = [];
    ElMessage.error(String(e));
  }
}
load();

const dir = computed(() => cur.value.work_dir ?? "");
const linked = computed(() => sessions.value?.find((s) => s.id === cur.value.claude_session_id) ?? null);
/** 关联了但会话文件已不在（过期或被清理）；列表未加载完时不判断 */
const gone = computed(() => !!cur.value.claude_session_id && sessions.value != null && !linked.value);
const inThisDir = computed(() => (sessions.value ?? []).filter((s) => inDir(s.cwd, dir.value)));
const shown = computed(() => (all.value || !dir.value ? sessions.value ?? [] : inThisDir.value));

function toggle() {
  open.value = !open.value;
  if (open.value) {
    all.value = !dir.value || !inThisDir.value.length;
    load();
  }
}

async function link(s: ClaudeSession | null) {
  busy.value = true;
  try {
    cur.value = await claudeLinkSession(cur.value.id, s?.id ?? null, s?.cwd ?? null);
    open.value = false;
    claude.changed++;
  } catch (e) {
    ElMessage.error(String(e));
  } finally {
    busy.value = false;
  }
}

/** 关联的会话不在工作目录（或其子目录）里 */
const otherDir = computed(() => !!linked.value && !!dir.value && !inDir(linked.value.cwd, dir.value));
async function useSessionDir() {
  if (!linked.value) return;
  busy.value = true;
  const r = await changeWorkDir(cur.value, linked.value.cwd);
  busy.value = false;
  if (r) cur.value = r;
}

function onDoc(e: MouseEvent) {
  if (open.value && root.value && !root.value.contains(e.target as Node)) open.value = false;
}
document.addEventListener("mousedown", onDoc);
onBeforeUnmount(() => document.removeEventListener("mousedown", onDoc));

function onKey(e: KeyboardEvent) {
  if (e.key === "Escape" && open.value) {
    e.stopPropagation();
    open.value = false;
  }
}
</script>

<template>
  <div ref="root" class="cl" @keydown="onKey">
    <div class="bar">
      <button type="button" class="pick field" :class="{ gone, empty: !cur.claude_session_id }" :aria-expanded="open" aria-haspopup="listbox" @click="toggle">
        <template v-if="gone"><span class="t">{{ SESSION_GONE }}</span></template>
        <template v-else-if="linked">
          <span class="t">{{ linked.title }}</span>
          <span class="m">{{ baseName(linked.cwd) }} · {{ relTime(linked.last_active) }}</span>
        </template>
        <template v-else-if="cur.claude_session_id"><span class="t">读取会话…</span></template>
        <template v-else><span class="t">未关联，选择一个会话</span></template>
        <svg class="caret" viewBox="0 0 10 6" aria-hidden="true"><path d="M1 1l4 4 4-4" /></svg>
      </button>
      <button v-if="cur.claude_session_id && !gone" type="button" class="btn" @click="openClaude(cur)">打开</button>
      <button type="button" class="btn" :class="{ primary: gone }" @click="askNewSession(cur)">新开会话</button>
    </div>
    <p v-if="otherDir" class="diff">
      <span class="msg" :title="linked!.cwd">会话目录与工作目录不同：{{ linked!.cwd }}</span>
      <button type="button" class="link" :disabled="busy" @click="useSessionDir">改用会话目录</button>
    </p>

    <div v-if="open" class="pop" role="listbox" aria-label="Claude 会话">
      <div class="pop-h">
        <div class="seg" role="group" aria-label="范围">
          <button type="button" :aria-pressed="!all" :disabled="!dir" :title="dir || '任务还没有工作目录'" @click="all = false">本目录 {{ dir ? inThisDir.length : "" }}</button>
          <button type="button" :aria-pressed="all || !dir" @click="all = true">全部 {{ sessions?.length ?? "" }}</button>
        </div>
        <button v-if="cur.claude_session_id" type="button" class="link" :disabled="busy" @click="link(null)">取消关联</button>
      </div>
      <ul>
        <li v-if="sessions == null" class="none">读取本机会话…</li>
        <li v-else-if="!shown.length" class="none">{{ dir && !all ? "这个目录下还没有 Claude 会话，可切到“全部”或新开会话" : "本机还没有 Claude 会话" }}</li>
        <li v-for="s in shown" :key="s.id">
          <button type="button" role="option" :aria-selected="s.id === cur.claude_session_id" :disabled="busy" :title="s.cwd" @click="link(s)">
            <span class="t">{{ s.title }}</span>
            <span class="d">{{ s.cwd }}</span>
            <span class="r">{{ relTime(s.last_active) }}</span>
          </button>
        </li>
      </ul>
    </div>
  </div>
</template>

<style scoped>
.cl { position: relative; min-width: 0; }
.bar { display: flex; gap: 8px; align-items: center; }
.pick { flex: 1; min-width: 0; display: flex; align-items: center; gap: 10px; text-align: left; cursor: pointer; }
.pick .t { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 13.5px; }
.pick .m { flex: none; font-size: 12px; color: var(--ink-3); white-space: nowrap; }
.pick.empty .t { color: var(--ink-3); }
.pick.gone { border-color: var(--amber); border-style: dashed; }
.pick.gone .t { color: var(--amber); }
.caret { flex: none; width: 10px; height: 6px; margin-left: auto; fill: none; stroke: var(--ink-3); stroke-width: 1.4; }
.pick[aria-expanded="true"] .caret { transform: rotate(180deg); }
.diff { display: flex; align-items: baseline; gap: 10px; margin-top: 5px; font-size: 12px; color: var(--amber); }
.diff .msg { min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.diff .link { flex: none; margin-left: 0; color: var(--accent); }
.pop { position: absolute; z-index: 5; left: 0; right: 0; top: 40px; border-radius: var(--r-md); background: rgb(var(--c-hi)); border: 1px solid rgba(var(--c-edge), 0.9);
  box-shadow: 0 18px 40px -12px rgba(var(--c-shadow), 0.35); overflow: hidden; }
.pop-h { display: flex; align-items: center; gap: 8px; padding: 8px 10px; border-bottom: 1px solid var(--line); }
.seg { display: inline-flex; padding: 2px; border-radius: var(--r-pill); background: rgba(var(--c-ink), 0.06); }
.seg button { height: 24px; padding: 0 12px; border-radius: var(--r-pill); font-size: 12px; color: var(--ink-2); font-variant-numeric: tabular-nums; }
.seg button[aria-pressed="true"] { background: rgb(var(--c-hi)); color: var(--ink); box-shadow: 0 1px 3px rgba(var(--c-shadow), 0.15); font-weight: 600; }
.seg button:disabled { opacity: 0.45; }
.link { margin-left: auto; font-size: 12px; color: var(--red); }
.link:hover { text-decoration: underline; }
ul { list-style: none; max-height: 248px; overflow: auto; padding: 4px; scrollbar-width: thin; }
li button { width: 100%; display: grid; grid-template-columns: 1fr auto; column-gap: 12px; row-gap: 1px; padding: 6px 10px; border-radius: var(--r-sm); text-align: left; }
li button:hover:not(:disabled) { background: rgba(var(--c-ink), 0.045); }
li button[aria-selected="true"] { background: var(--accent-soft); box-shadow: inset 2px 0 0 var(--accent); }
li .t { font-size: 13px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
li .d { grid-column: 1; font-size: 11.5px; color: var(--ink-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
li .r { grid-column: 2; grid-row: 1 / 3; align-self: center; font-size: 12px; color: var(--ink-3); white-space: nowrap; font-variant-numeric: tabular-nums; }
.none { padding: 12px 10px; font-size: 12.5px; color: var(--ink-3); }
</style>
