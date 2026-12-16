<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from "vue";
import { getMemo, type Memo } from "../api";
import { baseName, sameDir } from "../utils/claude";
import { browseDir, changeWorkDir, claude, dirInfo, dirOptions } from "../utils/claudeState";

// §15 编辑弹窗里的“工作目录”：与 Claude 会话相互独立（AI 预填工时按它查 git 提交）。
// 下拉 = 其他任务用过的目录 + 最近的 Claude 会话目录；浏览… / 清除。改动即时生效，不经过“保存”
const props = defineProps<{ memo: Memo }>();

const cur = ref<Memo>(props.memo);
const open = ref(false);
const opts = ref<string[] | null>(null);
const busy = ref(false);
const info = ref<{ exists: boolean; git: boolean } | null>(null);
const root = ref<HTMLElement>();

watch(() => props.memo, (m) => (cur.value = m));
// 会话关联、“改用会话目录”、行上的“更改目录”等在别处改了目录：重新取该条
watch(
  () => claude.changed,
  async () => {
    try {
      cur.value = await getMemo(cur.value.id);
    } catch {
      /* 条目已删除 */
    }
  },
);
watch(
  () => cur.value.work_dir,
  async (d) => {
    info.value = null;
    if (!d) return;
    const r = await dirInfo(d);
    if (d === cur.value.work_dir) info.value = r;
  },
  { immediate: true },
);

async function toggle() {
  open.value = !open.value;
  if (open.value) opts.value = await dirOptions();
}

async function set(dir: string | null) {
  busy.value = true;
  const r = await changeWorkDir(cur.value, dir);
  busy.value = false;
  if (r) {
    cur.value = r;
    open.value = false;
  }
}

async function browse() {
  const d = await browseDir(cur.value.work_dir);
  if (d) set(d);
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
  <div ref="root" class="wd" @keydown="onKey">
    <div class="bar">
      <button type="button" class="pick field" :class="{ empty: !cur.work_dir }" :aria-expanded="open" aria-haspopup="listbox" :title="cur.work_dir ?? ''" @click="toggle">
        <template v-if="cur.work_dir">
          <span class="t">{{ baseName(cur.work_dir) }}</span>
          <span class="p">{{ cur.work_dir }}</span>
        </template>
        <span v-else class="t">未设置，选择目录后预填工时可查 git 记录</span>
        <svg class="caret" viewBox="0 0 10 6" aria-hidden="true"><path d="M1 1l4 4 4-4" /></svg>
      </button>
      <button type="button" class="btn" :disabled="busy" @click="browse">浏览…</button>
      <button v-if="cur.work_dir" type="button" class="btn" :disabled="busy" @click="set(null)">清除</button>
    </div>
    <p v-if="cur.work_dir" class="git" :class="info ? (!info.exists ? 'bad' : info.git ? 'ok' : '') : 'ing'">
      {{ !info ? "检查目录…" : !info.exists ? "目录不存在" : info.git ? "Git 仓库 ✓" : "非 Git 目录，预填工时查不到提交" }}
    </p>

    <div v-if="open" class="pop" role="listbox" aria-label="工作目录">
      <ul>
        <li v-if="opts == null" class="none">读取最近的目录…</li>
        <li v-else-if="!opts.length" class="none">还没有用过的目录，点“浏览…”选择</li>
        <li v-for="d in opts" :key="d">
          <button type="button" role="option" :aria-selected="sameDir(d, cur.work_dir)" :disabled="busy" :title="d" @click="set(d)">
            <b>{{ baseName(d) }}</b><span>{{ d }}</span>
          </button>
        </li>
      </ul>
    </div>
  </div>
</template>

<style scoped>
.wd { position: relative; min-width: 0; }
.bar { display: flex; gap: 8px; align-items: center; }
.pick { flex: 1; min-width: 0; display: flex; align-items: baseline; gap: 10px; text-align: left; cursor: pointer; }
.pick .t { flex: none; max-width: 45%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 13.5px; }
.pick .p { flex: 1; min-width: 0; font-size: 12px; color: var(--ink-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.pick.empty .t { flex: 1; max-width: none; color: var(--ink-3); }
.caret { flex: none; align-self: center; width: 10px; height: 6px; margin-left: auto; fill: none; stroke: var(--ink-3); stroke-width: 1.4; }
.pick[aria-expanded="true"] .caret { transform: rotate(180deg); }
.git { margin-top: 5px; font-size: 12px; color: var(--ink-3); }
.git.ok { color: var(--green); }
.git.bad { color: var(--amber); }
.pop { position: absolute; z-index: 6; left: 0; right: 0; top: 40px; border-radius: var(--r-md); background: rgb(var(--c-hi)); border: 1px solid rgba(var(--c-edge), 0.9);
  box-shadow: 0 18px 40px -12px rgba(var(--c-shadow), 0.35); overflow: hidden; }
ul { list-style: none; max-height: 248px; overflow: auto; padding: 4px; scrollbar-width: thin; }
li button { width: 100%; display: flex; align-items: baseline; gap: 10px; min-height: 30px; padding: 4px 10px; border-radius: var(--r-sm); text-align: left; font-size: 13px; }
li button:hover:not(:disabled) { background: rgba(var(--c-ink), 0.045); }
li button[aria-selected="true"] { background: var(--accent-soft); box-shadow: inset 2px 0 0 var(--accent); }
li b { font-weight: 600; flex: none; max-width: 40%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
li span { flex: 1; min-width: 0; font-size: 12px; color: var(--ink-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.none { padding: 12px 10px; font-size: 12.5px; color: var(--ink-3); }
</style>
