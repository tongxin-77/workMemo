<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { attBase, externalHref, renderMarkdown } from "../utils/markdown";

// Markdown 只读展示（内容 / 备注）；renderMarkdown 已转义全部原始 HTML，可直接 v-html。
// attDir：备注附件目录（条目 id，新建时 _tmp）；不给则 att: 图片不显示（内容字段）
const props = defineProps<{ src: string; empty?: string; attDir?: string }>();
const html = computed(() => renderMarkdown(props.src, props.attDir ? attBase(props.attDir) : undefined));

// 点图片看大图：Esc 或点击关闭；「用默认程序打开」走系统关联程序（https 图片用浏览器）
const big = ref<{ src: string; alt: string; att: string | null } | null>(null);

function onKey(e: KeyboardEvent) {
  if (e.key !== "Escape") return;
  e.stopImmediatePropagation();
  big.value = null;
}
watch(big, (v) => (v ? window.addEventListener("keydown", onKey, true) : window.removeEventListener("keydown", onKey, true)));
onBeforeUnmount(() => window.removeEventListener("keydown", onKey, true));

async function openOutside() {
  const b = big.value!;
  try {
    if (b.att) await invoke("attachment_open", { dir: props.attDir, name: b.att });
    else await openUrl(b.src);
  } catch (err) {
    ElMessage.error(`打开图片失败：${err}`);
  }
}

/** 链接一律在系统浏览器中打开，webview 自身不跳转 */
async function onClick(e: MouseEvent) {
  const img = (e.target as Element).closest?.("img");
  if (img) {
    big.value = { src: img.getAttribute("src") ?? "", alt: img.getAttribute("alt") ?? "", att: img.getAttribute("data-att") };
    return;
  }
  if (!(e.target as Element).closest?.("a")) return;
  e.preventDefault();
  const href = externalHref(e.target);
  if (!href) return;
  try {
    await openUrl(href);
  } catch (err) {
    ElMessage.error(`打开链接失败：${err}`);
  }
}
</script>

<template>
  <div v-if="src.trim()" class="md" @click="onClick" v-html="html" />
  <p v-else class="md-empty">{{ empty ?? "（空）" }}</p>
  <Teleport to="body">
    <div v-if="big" class="lb" role="dialog" aria-modal="true" aria-label="查看图片" @click="big = null">
      <img :src="big.src" :alt="big.alt" />
      <div class="lb-bar" @click.stop>
        <button type="button" @click="openOutside">用默认程序打开</button>
        <button type="button" @click="big = null">关闭（Esc）</button>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.md { font-size: 13.5px; line-height: 1.7; color: var(--ink); overflow-wrap: anywhere; }
.md :deep(> :first-child) { margin-top: 0; }
.md :deep(> :last-child) { margin-bottom: 0; }
.md :deep(p), .md :deep(ul), .md :deep(ol), .md :deep(pre), .md :deep(table), .md :deep(blockquote) { margin: 0 0 10px; }
.md :deep(h1), .md :deep(h2), .md :deep(h3), .md :deep(h4), .md :deep(h5), .md :deep(h6) { font-family: var(--font-d); font-weight: 600; line-height: 1.35; margin: 16px 0 6px; color: var(--ink); }
.md :deep(h1) { font-size: 18px; }
.md :deep(h2) { font-size: 16px; }
.md :deep(h3) { font-size: 14.5px; }
.md :deep(h4), .md :deep(h5), .md :deep(h6) { font-size: 13.5px; color: var(--ink-2); }
.md :deep(ul), .md :deep(ol) { padding-left: 1.5em; }
.md :deep(ul) { list-style: disc; }
.md :deep(ol) { list-style: decimal; }
.md :deep(li) { margin: 2px 0; }
.md :deep(li::marker) { color: var(--ink-3); }
.md :deep(li.task) { list-style: none; margin-left: -1.3em; }
.md :deep(.cbx) { display: inline-block; width: 13px; height: 13px; margin-right: 7px; vertical-align: -2px; border-radius: 4px; box-shadow: inset 0 0 0 1.5px rgba(var(--c-accent), 0.45); }
.md :deep(.cbx.on) { background: var(--green) url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 10 8'%3E%3Cpath d='M1 4l3 3 5-6' stroke='white' stroke-width='1.7' fill='none'/%3E%3C/svg%3E") center / 9px no-repeat; box-shadow: none; }
.md :deep(a) { color: var(--accent); text-decoration: underline; text-decoration-color: rgba(var(--c-accent), 0.35); text-underline-offset: 2px; cursor: pointer; }
.md :deep(a:hover) { text-decoration-color: currentColor; }
.md :deep(code) { font: 12px/1.5 "Cascadia Mono", Consolas, monospace; padding: 1px 5px; border-radius: 5px; background: rgba(var(--c-ink), 0.06); }
.md :deep(pre) { padding: 10px 12px; border-radius: var(--r-sm); background: rgba(var(--c-ink), 0.05); border: 1px solid var(--line-2); overflow: auto; scrollbar-width: thin; }
.md :deep(pre code) { padding: 0; background: none; font-size: 12px; line-height: 1.6; }
.md :deep(blockquote) { padding: 2px 0 2px 12px; border-left: 3px solid rgba(var(--c-lilac), 0.55); color: var(--ink-2); }
.md :deep(table) { border-collapse: collapse; display: block; max-width: 100%; overflow: auto; font-size: 12.5px; }
.md :deep(th), .md :deep(td) { padding: 5px 10px; border: 1px solid var(--line-2); text-align: left; }
.md :deep(th) { background: rgba(var(--c-ink), 0.04); font-weight: 600; }
.md :deep(hr) { border: 0; border-top: 1px solid var(--line-2); margin: 14px 0; }
.md :deep(img) { display: block; max-width: 100%; max-height: 420px; margin: 4px 0; border-radius: var(--r-sm); border: 1px solid var(--line-2); cursor: zoom-in; background: rgba(var(--c-ink), 0.04); }
.md :deep(.img-off) { color: var(--ink-3); font-size: 12.5px; }
.lb { position: fixed; inset: 0; z-index: 3000; display: flex; align-items: center; justify-content: center; padding: 48px 48px 84px; background: rgba(12, 14, 20, 0.82); cursor: zoom-out; }
.lb > img { max-width: 100%; max-height: 100%; object-fit: contain; border-radius: var(--r-sm); box-shadow: 0 12px 40px rgba(0, 0, 0, 0.45); background: #fff; }
.lb-bar { position: absolute; bottom: 28px; left: 50%; transform: translateX(-50%); display: flex; gap: 4px; padding: 4px; border-radius: var(--r-pill); background: rgba(255, 255, 255, 0.12); cursor: default; }
.lb-bar button { font-size: 12.5px; color: #fff; padding: 5px 14px; border-radius: var(--r-pill); }
.lb-bar button:hover, .lb-bar button:focus-visible { background: rgba(255, 255, 255, 0.18); }
.md-empty { font-size: 13px; color: var(--ink-3); }
</style>
