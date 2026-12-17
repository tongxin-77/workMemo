<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, reactive, ref } from "vue";
import { zentao, type Memo } from "../api";
import { canPush } from "../utils/push";
import { askPush } from "../utils/pushState";

// §16 行 / 卡片的“更多”菜单（悬停时出现）；目前只有“同步到禅道”，不可推送的条目不显示
const props = defineProps<{ memo: Memo }>();
const show = computed(() => canPush(props.memo, zentao.ready));

const btn = ref<HTMLElement>();
const menu = ref<HTMLElement>();
const pop = reactive({ open: false, x: 0, y: 0 });

function toggle() {
  if (pop.open) return close();
  const r = btn.value!.getBoundingClientRect();
  Object.assign(pop, { open: true, x: Math.min(r.left, window.innerWidth - 228), y: r.bottom + 4 });
  nextTick(() => menu.value?.querySelector("button")?.focus({ preventScroll: true }));
  document.addEventListener("mousedown", onDoc, true);
  window.addEventListener("scroll", close, true);
  window.addEventListener("resize", close);
}
function close() {
  pop.open = false;
  document.removeEventListener("mousedown", onDoc, true);
  window.removeEventListener("scroll", close, true);
  window.removeEventListener("resize", close);
}
function onDoc(e: MouseEvent) {
  const t = e.target as Node;
  if (!menu.value?.contains(t) && !btn.value?.contains(t)) close();
}
onBeforeUnmount(close);

function push() {
  close();
  askPush(props.memo);
}
</script>

<template>
  <template v-if="show">
    <button ref="btn" class="cc off more" title="更多操作" aria-label="更多操作" aria-haspopup="menu" :aria-expanded="pop.open" @click.stop="toggle" @keydown.enter.stop>
      <svg viewBox="0 0 12 12" aria-hidden="true"><path d="M2.5 6h.01M6 6h.01M9.5 6h.01" style="stroke-width: 2.2" /></svg>
    </button>
    <Teleport to="body">
      <div v-if="pop.open" ref="menu" class="cc-menu" role="menu" :style="{ left: pop.x + 'px', top: pop.y + 'px' }" @click.stop @keydown.esc.stop="close">
        <button type="button" role="menuitem" @click="push">同步到禅道…</button>
      </div>
    </Teleport>
  </template>
</template>
