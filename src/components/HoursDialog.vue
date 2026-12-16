<script setup lang="ts">
import { nextTick, ref, watch } from "vue";
import { closeHours, hoursAsk } from "../utils/hours";

// 第 5 步：完成禅道任务前填“本次消耗工时”（默认 0）；禅道拒绝时带原因再次弹出（Q10）。
// §15：打开时 AI 预填工时与完成说明，显示“依据：…”；AI 运行中也可直接填写，确认前不会提交任何东西
const input = ref<HTMLInputElement>();
const bad = ref(false);

watch(
  () => hoursAsk.open,
  (open) => {
    bad.value = false;
    if (open) nextTick(() => input.value?.select());
  },
);

function ok() {
  const h = Number(hoursAsk.value);
  if (hoursAsk.value === "" || !Number.isFinite(h) || h < 0 || h > 1000) {
    bad.value = true;
    return input.value?.focus();
  }
  closeHours({ hours: h, comment: hoursAsk.comment.trim() });
}

function onKey(e: KeyboardEvent) {
  if (e.key === "Escape") {
    e.stopPropagation();
    closeHours(null);
  }
}
</script>

<template>
  <Transition name="mask">
    <div v-if="hoursAsk.open" class="mask" role="dialog" aria-modal="true" aria-labelledby="hTitle" @mousedown.self="closeHours(null)" @keydown.capture="onKey">
      <form class="dlg" @submit.prevent="ok">
        <header>
          <h2 id="hTitle">完成禅道任务</h2>
          <button type="button" class="x" aria-label="关闭" @click="closeHours(null)">✕</button>
        </header>
        <div class="bd">
          <p class="name" :title="hoursAsk.name"><span class="src zt">禅道</span>{{ hoursAsk.name }}</p>
          <p v-if="hoursAsk.error" class="err">{{ hoursAsk.error }}<br />请补填本次消耗工时，再重试回写。</p>
          <div class="hours">
            <label for="hIn">本次消耗工时</label>
            <input
              id="hIn"
              ref="input"
              v-model="hoursAsk.value"
              class="field"
              :class="{ bad }"
              type="number"
              min="0"
              max="1000"
              step="0.5"
              @input="hoursAsk.touched.value = true; bad = false"
            />
            <span>小时</span>
            <span v-if="hoursAsk.loading" class="ai-pending" role="status">✨ AI 预填中…</span>
          </div>
          <p v-if="bad" class="tip">工时需为 0~1000 的数字</p>
          <p v-else-if="hoursAsk.basis && !hoursAsk.loading" class="basis" role="status">依据：{{ hoursAsk.basis }}</p>
          <label class="cm-l" for="hCm">完成说明</label>
          <textarea
            id="hCm"
            v-model="hoursAsk.comment"
            class="field cm"
            maxlength="2000"
            :placeholder="hoursAsk.loading ? 'AI 正在根据提交记录起草，也可以直接写' : '可不填；留空时禅道备注为「由 workMemo 标记完成」'"
            @input="hoursAsk.touched.comment = true"
          />
        </div>
        <footer>
          <span class="hint">确认后才会回写禅道</span>
          <button type="button" class="btn" @click="closeHours(null)">取消</button>
          <button class="btn primary">{{ hoursAsk.error ? "重试回写" : "完成并回写" }}</button>
        </footer>
      </form>
    </div>
  </Transition>
</template>

<style scoped>
.mask { position: fixed; inset: 0; z-index: 1030; background: var(--scrim); backdrop-filter: blur(6px); display: grid; place-items: center; }
.dlg { width: 480px; max-width: calc(100vw - 32px); border-radius: var(--r-lg); background: rgba(var(--c-hi), 0.94); backdrop-filter: blur(40px);
  box-shadow: 0 30px 70px rgba(var(--c-shadow), 0.28); border: 1px solid rgba(var(--c-edge), 0.9); }
.mask-enter-active, .mask-leave-active { transition: opacity 0.18s; }
.mask-enter-from, .mask-leave-to { opacity: 0; }
header { display: flex; align-items: center; padding: 18px 24px 6px; }
h2 { font: 600 17px var(--font-d); }
.x { margin-left: auto; width: 30px; height: 30px; border-radius: 8px; color: var(--ink-3); }
.x:hover { background: rgba(var(--c-ink), 0.06); color: var(--ink); }
.bd { padding: 8px 24px 4px; }
.name { display: flex; align-items: center; gap: 8px; font-size: 13px; color: var(--ink-2); margin-bottom: 14px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.err { margin: -4px 0 14px; padding: 8px 12px; border-radius: var(--r-sm); background: var(--amber-bg); color: var(--amber); font-size: 12.5px; overflow-wrap: anywhere; }
.hours { display: flex; align-items: center; gap: 10px; font-size: 14px; }
.hours .field { width: 90px; text-align: center; font-variant-numeric: tabular-nums; }
.hours .ai-pending { margin-left: auto; }
.tip { margin-top: 6px; font-size: 12px; color: var(--red); }
.basis { margin-top: 6px; padding-left: 2px; font-size: 12px; line-height: 1.5; color: var(--ink-3); overflow-wrap: anywhere; }
.cm-l { display: block; margin: 14px 0 6px; font-size: 13px; color: var(--ink-2); }
.cm { height: 104px; font-size: 13px; }
footer { display: flex; align-items: center; justify-content: flex-end; gap: 8px; padding: 16px 24px 20px; }
.hint { margin-right: auto; font-size: 12px; color: var(--ink-3); }
</style>
