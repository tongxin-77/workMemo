<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { ElMessage } from "element-plus";
import { baseName, normDir, OPENER_LABEL } from "../utils/claude";
import { claude, newAsk, startNewSession } from "../utils/claudeState";

// §15 新开 Claude 会话：选项目目录（最近的目录 / 浏览…，默认工作目录）+ 可改可清空的初始提示，确认后才启动
const dirEl = ref<HTMLInputElement>();

watch(
  () => newAsk.open,
  (open) => open && nextTick(() => dirEl.value?.focus()),
);

const dirs = computed(() => {
  const own = newAsk.memo?.work_dir;
  const list = own && !newAsk.dirs.some((d) => normDir(d) === normDir(own)) ? [own, ...newAsk.dirs] : newAsk.dirs;
  return list.slice(0, 6);
});
const isSel = (d: string) => normDir(d) === normDir(newAsk.dir);
const opener = computed(() => OPENER_LABEL[claude.status?.opener ?? ""] ?? "");

async function browse() {
  try {
    const p = await openDialog({ directory: true, multiple: false, defaultPath: newAsk.dir || undefined, title: "选择项目目录" });
    if (typeof p === "string" && p) newAsk.dir = p;
  } catch (e) {
    ElMessage.error(`打开目录选择失败：${e}`);
  }
}

const close = () => !newAsk.busy && (newAsk.open = false);
function onKey(e: KeyboardEvent) {
  if (e.key === "Escape") {
    e.stopPropagation();
    close();
  }
}
</script>

<template>
  <Transition name="mask">
    <div v-if="newAsk.open" class="mask" role="dialog" aria-modal="true" aria-labelledby="cnTitle" @mousedown.self="close" @keydown.capture="onKey">
      <form class="dlg" @submit.prevent="startNewSession">
        <header>
          <h2 id="cnTitle">新开 Claude 会话</h2>
          <button type="button" class="x" aria-label="关闭" @click="close">✕</button>
        </header>
        <div class="bd">
          <p class="task" :title="newAsk.memo?.title">{{ newAsk.memo?.title }}</p>

          <label class="lbl" for="cnDir">项目目录</label>
          <div class="dir">
            <input id="cnDir" ref="dirEl" v-model="newAsk.dir" class="field" spellcheck="false" placeholder="选择下方最近的目录，或浏览…" />
            <button type="button" class="btn" @click="browse">浏览…</button>
          </div>
          <ul v-if="dirs.length" class="recent" aria-label="最近的目录">
            <li v-for="d in dirs" :key="d">
              <button type="button" :aria-pressed="isSel(d)" :title="d" @click="newAsk.dir = d">
                <b>{{ baseName(d) }}</b><span>{{ d }}</span>
                <em v-if="d === newAsk.memo?.work_dir">工作目录</em>
              </button>
            </li>
          </ul>

          <div class="p-h">
            <label class="lbl" for="cnPrompt">初始提示</label>
            <button v-if="newAsk.prompt" type="button" class="link" @click="newAsk.prompt = ''">清空</button>
          </div>
          <textarea id="cnPrompt" v-model="newAsk.prompt" class="field" placeholder="留空则只打开会话，不发送提示" />
          <p class="help">会话以任务标题命名，会话 id 会立即存到这个任务上；任务还没有工作目录时，这个目录也一并存上。{{ opener ? `将在 ${opener} 中打开。` : "" }}</p>
        </div>
        <footer>
          <button type="button" class="btn" :disabled="newAsk.busy" @click="close">取消</button>
          <button class="btn primary" :disabled="newAsk.busy || !newAsk.dir.trim()">{{ newAsk.busy ? "启动中…" : "启动会话" }}</button>
        </footer>
      </form>
    </div>
  </Transition>
</template>

<style scoped>
.mask { position: fixed; inset: 0; z-index: 1040; background: var(--scrim); backdrop-filter: blur(6px); display: grid; place-items: center; }
.dlg { width: 540px; max-width: calc(100vw - 32px); max-height: calc(100vh - 48px); display: flex; flex-direction: column; border-radius: var(--r-lg);
  background: rgba(var(--c-hi), 0.94); backdrop-filter: blur(40px); box-shadow: 0 30px 70px rgba(var(--c-shadow), 0.28); border: 1px solid rgba(var(--c-edge), 0.9); }
.mask-enter-active, .mask-leave-active { transition: opacity 0.18s; }
.mask-enter-from, .mask-leave-to { opacity: 0; }
header { display: flex; align-items: center; padding: 18px 24px 6px; }
h2 { font: 600 17px var(--font-d); }
.x { margin-left: auto; width: 30px; height: 30px; border-radius: 8px; color: var(--ink-3); }
.x:hover { background: rgba(var(--c-ink), 0.06); color: var(--ink); }
.bd { padding: 4px 24px 4px; overflow: auto; }
.task { font-size: 13px; color: var(--ink-2); margin-bottom: 14px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.lbl { display: block; font-size: 13px; color: var(--ink-2); margin-bottom: 6px; }
.dir { display: flex; gap: 8px; }
.dir .field { flex: 1; font-size: 13px; }
.recent { list-style: none; margin: 6px 0 0; padding: 4px; border: 1px solid var(--line); border-radius: var(--r-md); background: rgba(var(--c-hi), 0.6); }
.recent button { width: 100%; display: flex; align-items: baseline; gap: 10px; min-height: 30px; padding: 4px 10px; border-radius: var(--r-sm); text-align: left; font-size: 13px; }
.recent button:hover { background: rgba(var(--c-ink), 0.045); }
.recent button[aria-pressed="true"] { background: var(--accent-soft); box-shadow: inset 2px 0 0 var(--accent); }
.recent b { font-weight: 600; flex: none; max-width: 40%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.recent span { flex: 1; min-width: 0; font-size: 12px; color: var(--ink-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.recent em { font-style: normal; font-size: 11px; color: var(--accent); flex: none; }
.p-h { display: flex; align-items: baseline; justify-content: space-between; margin-top: 16px; }
.link { font-size: 12px; color: var(--accent); }
.link:hover { text-decoration: underline; }
textarea.field { height: 120px; font-size: 13px; }
.help { margin-top: 8px; font-size: 12px; color: var(--ink-3); line-height: 1.5; }
footer { display: flex; justify-content: flex-end; gap: 8px; padding: 16px 24px 20px; }
</style>
