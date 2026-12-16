<script setup lang="ts">
import { computed } from "vue";
import { closeDialog, install, upd } from "../updater";
import { mb, progressPct } from "../utils/update";

const pct = computed(() => progressPct(upd.done, upd.total));
const notes = computed(() => upd.update?.body?.trim() || "（无更新说明）");
const progressText = computed(() => {
  if (upd.total && upd.done >= upd.total) return "下载完成，正在启动安装程序…";
  if (!upd.total) return upd.done ? `已下载 ${mb(upd.done)}` : "正在连接…";
  return `已下载 ${mb(upd.done)} / ${mb(upd.total)}`;
});

function onKey(e: KeyboardEvent) {
  if (e.key === "Escape") {
    e.stopPropagation();
    closeDialog();
  }
}
</script>

<template>
  <Transition name="mask">
    <div v-if="upd.open && upd.update" class="mask" role="dialog" aria-modal="true" aria-labelledby="uTitle" @mousedown.self="closeDialog()" @keydown.capture="onKey">
      <div class="dlg">
        <header>
          <h2 id="uTitle">发现新版本</h2>
          <button type="button" class="x" aria-label="关闭" :disabled="upd.installing" @click="closeDialog()">✕</button>
        </header>
        <div class="bd">
          <p class="ver">
            <span class="old">{{ upd.update.currentVersion }}</span>
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h13M13 6l6 6-6 6" /></svg>
            <span class="new">{{ upd.update.version }}</span>
            <span v-if="upd.update.date" class="date">{{ upd.update.date.slice(0, 10) }} 发布</span>
          </p>
          <div class="notes" tabindex="0" aria-label="更新说明">{{ notes }}</div>
          <div v-if="upd.installing" class="prog" role="status">
            <div class="bar" :class="{ indet: pct == null }"><i :style="pct != null ? { width: pct + '%' } : undefined" /></div>
            <div class="prog-t"><span>{{ progressText }}</span><b v-if="pct != null">{{ pct }}%</b></div>
          </div>
          <p v-else class="hint">安装时应用会自动退出，安装完成后重新打开；数据保存在本机，不受影响。</p>
        </div>
        <footer>
          <button type="button" class="btn ghost skip" :disabled="upd.installing" @click="closeDialog(true)">跳过此版本</button>
          <button type="button" class="btn" :disabled="upd.installing" @click="closeDialog()">稍后</button>
          <button type="button" class="btn primary" :disabled="upd.installing" @click="install">{{ upd.installing ? "正在更新…" : "下载并安装" }}</button>
        </footer>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.mask { position: fixed; inset: 0; z-index: 1040; background: var(--scrim); backdrop-filter: blur(6px); display: grid; place-items: center; }
.dlg { width: 480px; max-width: calc(100vw - 32px); border-radius: var(--r-lg); background: rgba(var(--c-hi), 0.94); backdrop-filter: blur(40px);
  box-shadow: 0 30px 70px rgba(var(--c-shadow), 0.28); border: 1px solid rgba(var(--c-edge), 0.9); }
.mask-enter-active, .mask-leave-active { transition: opacity 0.18s; }
.mask-enter-from, .mask-leave-to { opacity: 0; }
header { display: flex; align-items: center; padding: 18px 24px 4px; }
h2 { font: 600 17px var(--font-d); }
.x { margin-left: auto; width: 30px; height: 30px; border-radius: 8px; color: var(--ink-3); }
.x:hover:not(:disabled) { background: rgba(var(--c-ink), 0.06); color: var(--ink); }
.x:disabled { opacity: 0.4; }
.bd { padding: 6px 24px 4px; }
.ver { display: flex; align-items: center; gap: 10px; margin-bottom: 14px; font: 600 22px var(--font-d); font-variant-numeric: tabular-nums; }
.ver .old { color: var(--ink-3); font-weight: 500; }
.ver svg { width: 18px; height: 18px; fill: none; stroke: var(--ink-3); stroke-width: 1.8; stroke-linecap: round; stroke-linejoin: round; }
.ver .new { color: var(--ink); }
.ver .date { margin-left: auto; font: 400 12px var(--font); color: var(--ink-3); }
.notes { max-height: 220px; overflow: auto; padding: 10px 14px; border-radius: var(--r-md); border: 1px solid var(--line); background: rgba(var(--c-ink), 0.03);
  font-size: 13px; line-height: 1.65; color: var(--ink-2); white-space: pre-wrap; overflow-wrap: anywhere; }
.hint { margin-top: 12px; font-size: 12px; color: var(--ink-3); }
.prog { margin-top: 14px; }
.bar { height: 6px; border-radius: var(--r-pill); background: rgba(var(--c-accent), 0.14); overflow: hidden; }
.bar i { display: block; height: 100%; width: 0; border-radius: inherit; background: linear-gradient(90deg, var(--accent), var(--lilac)); transition: width 0.2s linear; }
.bar.indet i { width: 30%; animation: slide 1.2s var(--ease) infinite; }
@keyframes slide { from { transform: translateX(-100%); } to { transform: translateX(340%); } }
.prog-t { display: flex; justify-content: space-between; margin-top: 6px; font-size: 12px; color: var(--ink-3); font-variant-numeric: tabular-nums; }
.prog-t b { color: var(--accent); font-weight: 600; }
footer { display: flex; justify-content: flex-end; gap: 8px; padding: 16px 24px 20px; }
.skip { margin-right: auto; padding: 0 8px; color: var(--ink-3); }
html.dark .bar i { background: var(--accent); }
@media (prefers-reduced-motion: reduce) { .bar.indet i { animation: none; width: 100%; opacity: 0.5; } }
</style>
