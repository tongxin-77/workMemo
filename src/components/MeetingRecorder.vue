<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import { openUrl } from "@tauri-apps/plugin-opener";
import { meetingStop } from "../api";
import { endRecording, rec } from "../utils/meetingState";
import { fmtMs, levelPct, speakerHue } from "../utils/meeting";

/** 录音中：实时字幕（按句追加、说话人着色、自动滚到底）、音量条、时长、停止。数据都在 meetingState 的 rec 里 */
const now = ref(Date.now());
const timer = window.setInterval(() => (now.value = Date.now()), 500);
onBeforeUnmount(() => window.clearInterval(timer));

const elapsed = computed(() => now.value - rec.t0);
const label = (idx: number | null) => (idx == null ? "未识别" : rec.speakers[idx] ?? `说话人${idx + 1}`);

const box = ref<HTMLElement>();
const toBottom = () => box.value && (box.value.scrollTop = box.value.scrollHeight);
// 新句子出来时滚到底；用户往上翻看时（离底部较远）不打扰
watch(
  () => rec.lines.length,
  () => {
    const el = box.value;
    const near = !el || el.scrollHeight - el.scrollTop - el.clientHeight < 120;
    if (near) nextTick(toBottom);
  },
);
onMounted(() => nextTick(toBottom));

async function stop() {
  const m = rec.meeting;
  if (!m || rec.stopping) return;
  rec.stopping = true;
  try {
    await meetingStop(m.id);
  } catch (e) {
    ElMessage.error(String(e));
  } finally {
    endRecording(m.id);
  }
}

async function openMicSettings() {
  try {
    await openUrl("ms-settings:privacy-microphone");
  } catch (e) {
    ElMessage.error(`打开系统设置失败：${e}`);
  }
}
</script>

<template>
  <div v-if="rec.meeting" class="rc">
    <div class="rc-h">
      <i class="dot" aria-hidden="true" />
      <h2 :title="rec.meeting.title">{{ rec.meeting.title }}</h2>
      <span class="time">{{ fmtMs(elapsed) }}</span>
      <span class="lvl" role="meter" aria-label="音量" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="levelPct(rec.level)"><i :style="{ width: levelPct(rec.level) + '%' }" /></span>
      <button class="btn primary stop" :disabled="rec.stopping" @click="stop">
        <svg viewBox="0 0 24 24" fill="currentColor"><rect x="6" y="6" width="12" height="12" rx="2" /></svg>{{ rec.stopping ? "正在保存…" : "停止" }}
      </button>
    </div>
    <div v-if="rec.silent" class="warn-bar" role="alert">
      没有采集到声音，可能是 Windows 禁止了麦克风。
      <button class="btn sm" @click="openMicSettings">打开麦克风隐私设置</button>
    </div>
    <div ref="box" class="lines" aria-live="polite">
      <p v-if="!rec.lines.length" class="empty">正在聆听…说话后会逐句显示在这里</p>
      <div v-for="l in rec.lines" :key="l.id" class="ln">
        <span class="at">{{ fmtMs(l.startMs) }}</span>
        <span class="spk" :class="{ none: l.speakerIdx == null }" :style="{ '--h': speakerHue(l.speakerIdx) ?? undefined }">{{ label(l.speakerIdx) }}</span>
        <span class="tx">{{ l.text }}</span>
      </div>
    </div>
    <p class="foot">停止后会在后台重新区分说话人（校正），期间可以先回放和查看文字</p>
  </div>
</template>

<style scoped>
.rc { flex: 1; min-height: 0; display: flex; flex-direction: column; }
.rc-h { display: flex; align-items: center; gap: 12px; padding: 14px 0 12px; }
.dot { width: 10px; height: 10px; border-radius: 50%; background: var(--red); box-shadow: 0 0 0 4px var(--red-bg); animation: blink 1.2s ease-in-out infinite; flex: none; }
@keyframes blink { 50% { opacity: 0.35; } }
h2 { font: 600 17px var(--font-d); min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.time { font: 600 16px var(--font-d); font-variant-numeric: tabular-nums; color: var(--red); margin-left: auto; }
.lvl { width: 140px; height: 6px; border-radius: 3px; background: rgba(var(--c-ink), 0.1); overflow: hidden; flex: none; }
.lvl i { display: block; height: 100%; background: var(--green); border-radius: 3px; transition: width 0.1s linear; }
.warn-bar { display: flex; align-items: center; gap: 12px; padding: 8px 12px; margin-bottom: 8px; border-radius: var(--r-sm); background: var(--amber-bg); color: var(--amber); font-size: 13px; }
.warn-bar .btn { margin-left: auto; }
.lines { flex: 1; min-height: 0; overflow: auto; padding: 4px 0 12px; border-top: 1px solid var(--line); }
.ln { display: flex; align-items: baseline; gap: 10px; padding: 7px 4px; }
.at { font-size: 12px; color: var(--ink-3); font-variant-numeric: tabular-nums; width: 48px; flex: none; text-align: right; }
.ln .spk { flex: none; }
.tx { font-size: 15px; line-height: 1.6; }
.empty { padding: 40px 0; text-align: center; color: var(--ink-3); font-size: 13px; }
.foot { height: 40px; line-height: 40px; border-top: 1px solid var(--line); font-size: 12.5px; color: var(--ink-3); }
</style>
