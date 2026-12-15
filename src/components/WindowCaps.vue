<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from "vue";
import { getCurrentWindow } from "@tauri-apps/api/window";

// 无系统标题栏（decorations: false）时的最小化 / 最大化-还原 / 关闭；关闭走 CloseRequested，由 Rust 端隐藏到托盘
const win = getCurrentWindow();
const maximized = ref(false);
const sync = async () => (maximized.value = await win.isMaximized());
let unlisten: (() => void) | undefined;

onMounted(async () => {
  sync();
  unlisten = await win.onResized(sync);
});
onBeforeUnmount(() => unlisten?.());
</script>

<template>
  <div class="caps">
    <button aria-label="最小化" title="最小化" @click="win.minimize()">
      <svg width="10" height="10"><path d="M0 5h10" stroke="currentColor" /></svg>
    </button>
    <button :aria-label="maximized ? '还原' : '最大化'" :title="maximized ? '还原' : '最大化'" @click="win.toggleMaximize()">
      <svg v-if="maximized" width="10" height="10" fill="none" stroke="currentColor">
        <rect x=".5" y="2.5" width="7" height="7" rx="1.5" /><path d="M2.5 2.5V2A1.5 1.5 0 0 1 4 .5h4A1.5 1.5 0 0 1 9.5 2v4A1.5 1.5 0 0 1 8 7.5h-.5" />
      </svg>
      <svg v-else width="10" height="10"><rect x=".5" y=".5" width="9" height="9" rx="1.5" fill="none" stroke="currentColor" /></svg>
    </button>
    <button class="close" aria-label="关闭到托盘" title="关闭到托盘" @click="win.close()">
      <svg width="10" height="10"><path d="M0 0l10 10M10 0L0 10" stroke="currentColor" /></svg>
    </button>
  </div>
</template>

<style scoped>
/* title-02：主面板右上角的悬浮玻璃胶囊；按钮 34×28，比稿子略大，好点 */
.caps { position: absolute; top: 14px; right: 14px; z-index: 3; display: flex; gap: 2px; padding: 3px; border-radius: var(--r-pill);
  background: rgba(var(--c-hi), 0.78); border: 1px solid rgba(var(--c-edge), 0.9); box-shadow: 0 6px 18px -6px rgba(var(--c-shadow), 0.28); backdrop-filter: blur(20px); }
.caps button { width: 34px; height: 28px; border-radius: var(--r-pill); display: grid; place-items: center; color: var(--ink-2); transition: background 0.12s, color 0.12s; }
.caps button:hover { background: var(--accent-soft); color: var(--accent); }
.caps .close:hover { background: #c42b1c; color: #fff; }
</style>
