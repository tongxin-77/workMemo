<script setup lang="ts">
import { ElMessage } from "element-plus";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";

/** 点击复制 ID；label 给出时为弹窗里带名称和复制图标的样式 */
const props = defineProps<{ text: string; tip: string; label?: string }>();

async function copy() {
  try {
    await writeText(props.text);
    ElMessage.success(`已复制 ${props.text}`);
  } catch (e) {
    ElMessage.error(`复制失败：${e}`);
  }
}
</script>

<!-- 卡片可拖：自身设为可拖再取消，按住小标拖动不会带走卡片；click/enter 不冒泡，不会打开编辑 -->
<template>
  <button
    type="button"
    class="idc"
    :class="{ lab: label }"
    :title="tip"
    draggable="true"
    @dragstart.stop.prevent
    @click.stop="copy"
    @keydown.enter.stop
  >
    <span v-if="label" class="l">{{ label }}</span>
    <code>{{ text }}</code>
    <svg v-if="label" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
      <rect x="3.5" y="3.5" width="7" height="7" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.2" />
      <path d="M8.5 1.5h-5a2 2 0 0 0-2 2v5" fill="none" stroke="currentColor" stroke-width="1.2" />
    </svg>
  </button>
</template>

<style scoped>
.idc { display: inline-flex; align-items: center; gap: 5px; flex: none; padding: 0 5px; border-radius: 5px; line-height: 18px; color: var(--ink-3); cursor: copy;
  transition: background 0.15s, color 0.15s; }
.idc code { font: 11px/18px "Cascadia Mono", Consolas, monospace; letter-spacing: 0.02em; }
.idc:hover { background: rgba(var(--c-ink), 0.06); color: var(--ink-2); }
.idc:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
.idc.lab { padding: 2px 8px; line-height: 20px; font-size: 12px; background: rgba(var(--c-ink), 0.045); }
.idc.lab code { font-size: 12px; color: var(--ink-2); }
.idc.lab svg { opacity: 0.6; }
.idc.lab:hover { background: var(--accent-soft); color: var(--accent); }
.idc.lab:hover code, .idc.lab:hover svg { color: var(--accent); opacity: 1; }
</style>
