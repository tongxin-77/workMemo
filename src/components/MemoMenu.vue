<script setup lang="ts">
import { ref } from "vue";

// §16 行 / 卡片的“更多”按钮（悬停时出现）：打开与右键相同的菜单（MemoCtxMenu），菜单位置在按钮下方
const emit = defineEmits<{ open: [x: number, y: number] }>();
const btn = ref<HTMLElement>();

function open() {
  const r = btn.value!.getBoundingClientRect();
  emit("open", r.left, r.bottom + 4);
}
</script>

<template>
  <button ref="btn" class="cc off more" title="更多操作" aria-label="更多操作" aria-haspopup="menu" @click.stop="open" @keydown.enter.stop>
    <svg viewBox="0 0 12 12" aria-hidden="true"><path d="M2.5 6h.01M6 6h.01M9.5 6h.01" style="stroke-width: 2.2" /></svg>
  </button>
</template>
