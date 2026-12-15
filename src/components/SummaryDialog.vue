<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { ai, aiSummarize, type SummaryKind } from "../api";
import { addDays, today } from "../utils/due";

const props = defineProps<{ modelValue: boolean; kind: SummaryKind; auto: boolean }>();
const emit = defineEmits<{ "update:modelValue": [boolean]; "update:kind": [SummaryKind]; settings: [] }>();

const from = ref(today());
const to = ref(today());
const markdown = ref("");
const busy = ref(false);
const failed = ref("");

const close = () => emit("update:modelValue", false);

/** 日报 = 今天；周报 = 本周一至今天 */
function resetRange(k: SummaryKind) {
  to.value = today();
  from.value = k === "daily" ? today() : addDays(1 - (new Date().getDay() || 7));
}
function setKind(k: SummaryKind) {
  emit("update:kind", k);
  resetRange(k);
}

function onKey(e: KeyboardEvent) {
  if (e.key === "Escape") close();
}

watch(
  () => props.modelValue,
  (open) => {
    if (!open) return window.removeEventListener("keydown", onKey);
    window.addEventListener("keydown", onKey);
    resetRange(props.kind);
    markdown.value = "";
    failed.value = "";
    if (props.auto && ai.configured) generate();
  },
);
onBeforeUnmount(() => window.removeEventListener("keydown", onKey));

async function generate() {
  const end = props.kind === "daily" ? from.value : to.value;
  if (!from.value || !end || from.value > end) return ElMessage.warning("请选择正确的日期范围");
  busy.value = true;
  markdown.value = "";
  failed.value = "";
  try {
    markdown.value = await aiSummarize(from.value, end, props.kind);
  } catch (e) {
    failed.value = String(e);
    ElMessage.error(String(e));
  } finally {
    busy.value = false;
  }
}

async function copy() {
  try {
    await writeText(markdown.value);
    ElMessage.success("已复制到剪贴板，可直接粘贴");
  } catch (e) {
    ElMessage.error(`复制失败：${e}`);
  }
}

/** 预览：标题行高亮 */
const lines = computed(() => markdown.value.split("\n").map((t) => ({ t, h: /^#+ /.test(t) })));
</script>

<template>
  <Transition name="mask">
    <div v-if="modelValue" class="mask" role="dialog" aria-modal="true" aria-labelledby="sTitle" @mousedown.self="close">
      <div class="dlg">
        <header>
          <h2 id="sTitle">生成总结</h2>
          <button class="x" aria-label="关闭" @click="close">✕</button>
        </header>
        <div class="bd">
          <div class="range">
            <div class="seg" role="group" aria-label="总结类型">
              <button :aria-pressed="kind === 'daily'" @click="setKind('daily')">日报</button>
              <button :aria-pressed="kind === 'weekly'" @click="setKind('weekly')">周报</button>
            </div>
            <input v-model="from" class="field" type="date" aria-label="开始日期" />
            <template v-if="kind === 'weekly'">
              <span>至</span>
              <input v-model="to" class="field" type="date" aria-label="结束日期" />
            </template>
            <button class="btn primary gen" :disabled="busy || !ai.configured" @click="generate">生成</button>
          </div>
          <p v-if="!ai.configured" class="noai">
            AI 未配置，暂不能生成总结。<button class="link" @click="emit('settings')">去设置</button>
          </p>
          <div class="md" :class="{ loading: !markdown }" aria-live="polite">
            <span v-if="busy" class="ai-pending">✨ 正在生成…</span>
            <template v-else-if="markdown"><span v-for="(l, k) in lines" :key="k" :class="{ h: l.h }">{{ l.t }}{{ "\n" }}</span></template>
            <template v-else-if="failed">生成失败：{{ failed }}</template>
            <template v-else>选好日期后点“生成”。已完成按完成时间统计，进行中取当前状态。</template>
          </div>
        </div>
        <footer>
          <span class="left">由 AI 根据条目标题与摘要生成，不会编造工作</span>
          <button class="btn" @click="close">关闭</button>
          <button class="btn primary" :disabled="!markdown || busy" @click="copy">一键复制</button>
        </footer>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.mask { position: fixed; inset: 0; z-index: 1000; background: var(--scrim); backdrop-filter: blur(6px); display: grid; place-items: center; }
.dlg { width: 760px; max-width: calc(100vw - 32px); max-height: calc(100vh - 48px); display: flex; flex-direction: column; border-radius: var(--r-lg);
  background: rgba(var(--c-hi), 0.92); backdrop-filter: blur(40px); box-shadow: 0 30px 70px rgba(var(--c-shadow), 0.28); border: 1px solid rgba(var(--c-edge), 0.9); }
.mask-enter-active, .mask-leave-active { transition: opacity 0.18s; }
.mask-enter-active .dlg { transition: transform 0.22s var(--ease); }
.mask-enter-from, .mask-leave-to { opacity: 0; }
.mask-enter-from .dlg { transform: translateY(8px) scale(0.985); }
header { display: flex; align-items: center; gap: 10px; padding: 18px 24px 6px; }
h2 { font: 600 17px var(--font-d); }
.x { margin-left: auto; width: 30px; height: 30px; border-radius: 8px; color: var(--ink-3); flex: none; }
.x:hover { background: rgba(var(--c-ink), 0.06); color: var(--ink); }
.bd { padding: 12px 24px 8px; overflow: auto; }
footer { display: flex; align-items: center; justify-content: flex-end; gap: 8px; padding: 12px 24px 20px; }
footer .left { margin-right: auto; font-size: 12px; color: var(--ink-3); }
.range { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.range .seg { margin-right: 8px; }
.range .field { width: 150px; }
.gen { margin-left: auto; }
.noai { margin-top: 10px; font-size: 12.5px; color: var(--ink-3); }
.link { font-size: 12.5px; color: var(--accent); }
.link:hover { text-decoration: underline; }
.md { margin-top: 12px; font: 12.5px/1.75 "Cascadia Mono", Consolas, "Microsoft YaHei UI", monospace; white-space: pre-wrap; padding: 14px 16px; border-radius: var(--r-md);
  background: var(--field); border: 1px solid var(--line); height: 330px; overflow: auto; color: var(--ink-2); }
.md .h { color: var(--accent); font-weight: 700; }
.md.loading { color: var(--ink-3); }
</style>
