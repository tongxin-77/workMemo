<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, reactive, ref } from "vue";
import type { Memo } from "../api";
import { baseName } from "../utils/claude";
import { askNewSession, browseDir, changeWorkDir, claude, openClaude, openFolder } from "../utils/claudeState";

// §15 行 / 卡片上的快捷入口：已关联会话 → 打开该会话（常显）；只有工作目录 → 📁 小标（常显），点开菜单
// 打开文件夹 / 新开 Claude 会话 / 更改目录；都没有 → 悬停时出现，点开“新开会话”
const props = defineProps<{ memo: Memo }>();

const hasClaude = computed(() => !!claude.status?.claude_path);
const dirOnly = computed(() => !!props.memo.work_dir && !(hasClaude.value && props.memo.claude_session_id));

const btn = ref<HTMLElement>();
const menu = ref<HTMLElement>();
const pop = reactive({ open: false, x: 0, y: 0 });

function toggle() {
  if (pop.open) return close();
  const r = btn.value!.getBoundingClientRect();
  Object.assign(pop, { open: true, x: Math.min(r.left, window.innerWidth - 228), y: r.bottom + 4 });
  // preventScroll：聚焦引起的滚动会触发下面的 scroll 监听而立刻关闭菜单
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

function run(f: () => unknown) {
  close();
  f();
}
async function change() {
  const d = await browseDir(props.memo.work_dir);
  if (d) changeWorkDir(props.memo, d);
}
</script>

<template>
  <template v-if="dirOnly">
    <button
      ref="btn"
      class="cc dir"
      :title="`工作目录\n${memo.work_dir}`"
      :aria-label="`工作目录 ${memo.work_dir}`"
      aria-haspopup="menu"
      :aria-expanded="pop.open"
      @click.stop="toggle"
    >
      <svg viewBox="0 0 12 12" aria-hidden="true"><path d="M1.5 3.2c0-.5.4-.9.9-.9h2.2l1 1.1h4c.5 0 .9.4.9.9v4.6c0 .5-.4.9-.9.9H2.4c-.5 0-.9-.4-.9-.9z" /></svg>
      <span>{{ baseName(memo.work_dir!) }}</span>
    </button>
    <Teleport to="body">
      <div v-if="pop.open" ref="menu" class="cc-menu" role="menu" :style="{ left: pop.x + 'px', top: pop.y + 'px' }" @click.stop @keydown.esc.stop="close">
        <p class="cc-path" :title="memo.work_dir!">{{ memo.work_dir }}</p>
        <button type="button" role="menuitem" @click="run(() => openFolder(memo))">打开文件夹</button>
        <button v-if="hasClaude" type="button" role="menuitem" @click="run(() => askNewSession(memo))">新开 Claude 会话</button>
        <button type="button" role="menuitem" @click="run(change)">更改目录</button>
      </div>
    </Teleport>
  </template>
  <button
    v-else-if="hasClaude"
    class="cc"
    :class="{ off: !memo.claude_session_id }"
    :title="memo.claude_session_id ? `打开关联的 Claude 会话\n${memo.work_dir ?? ''}` : '为这个任务新开 Claude 会话'"
    :aria-label="memo.claude_session_id ? '打开 Claude 会话' : '新开 Claude 会话'"
    @click.stop="openClaude(memo)"
  >
    <svg viewBox="0 0 12 12" aria-hidden="true"><path d="M2 3l3 3-3 3M6.5 9.5H10" /></svg>Claude
  </button>
</template>
