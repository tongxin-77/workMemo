<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import DictSelect from "./DictSelect.vue";
import { dict, meetingAudioUrl, meetingGet, meetingRediarize, meetingSpeakerSet, type MeetingDetail, type MeetingSegment, type MeetingSpeaker } from "../api";
import { meetingLive } from "../utils/meetingState";
import { currentIndex, fmtMs, fmtStarted, speakerHue, speakerName, statusText } from "../utils/meeting";

/** 会议详情：回放、逐句列表（点句跳转、播放时高亮当前句）、说话人管理、重新校正；纪要和待办在下一步 */
const props = defineProps<{ id: number }>();
defineEmits<{ back: [] }>();

const d = ref<MeetingDetail | null>(null);
const count = ref("");

async function load() {
  try {
    const r = await meetingGet(props.id);
    if (r.meeting.id !== props.id) return;
    if (d.value?.meeting.id !== r.meeting.id) count.value = r.meeting.speaker_count == null ? "" : String(r.meeting.speaker_count);
    d.value = r;
  } catch (e) {
    ElMessage.error(String(e));
  }
}
watch(() => props.id, load, { immediate: true });
// 校正进度 / 完成 / 失败（含 corrected）后刷新
watch(() => meetingLive.changed, load);

const m = computed(() => d.value?.meeting);
const busy = computed(() => m.value?.status === "processing" || m.value?.status === "recording");
const progress = computed(() => Math.floor((meetingLive.progress[props.id] ?? 0) * 100));
const spk = computed(() => new Map((d.value?.speakers ?? []).map((s) => [s.idx, s])));
const personName = (id: number) => dict.person.find((p) => p.id === id)?.name;
const nameOf = (idx: number | null) => (idx == null ? "未识别" : speakerName(spk.value.get(idx), personName) || `说话人${idx + 1}`);

// ---- 回放
const audio = ref<HTMLAudioElement>();
const curMs = ref(-1);
const cur = computed(() => currentIndex(d.value?.segments ?? [], curMs.value));
const listEl = ref<HTMLElement>();
function onTime() {
  if (audio.value) curMs.value = audio.value.currentTime * 1000;
}
watch(cur, (i) => {
  if (i >= 0 && audio.value && !audio.value.paused) nextTick(() => listEl.value?.querySelector(".seg.on")?.scrollIntoView({ block: "nearest" }));
});
function seek(s: MeetingSegment) {
  const a = audio.value;
  if (!a) return;
  a.currentTime = s.start_ms / 1000;
  curMs.value = s.start_ms;
  a.play().catch((e) => ElMessage.error(`播放失败：${e}`));
}

// ---- 说话人：改名 / 关联人员，整场生效
async function saveSpeaker(s: MeetingSpeaker, label: string, personId: number | null) {
  try {
    const r = await meetingSpeakerSet(props.id, s.idx, label.trim() || null, personId);
    if (d.value) d.value.speakers = d.value.speakers.map((x) => (x.idx === r.idx ? r : x));
  } catch (e) {
    ElMessage.error(String(e));
  }
}
function onLabel(s: MeetingSpeaker, e: Event) {
  const v = (e.target as HTMLInputElement).value;
  if (v.trim() !== s.label) saveSpeaker(s, v, s.person_id);
}

// ---- 重新校正
const countBad = ref(false);
async function rediarize() {
  const n = count.value === "" ? null : Number(count.value);
  if (n !== null && !(Number.isInteger(n) && n >= 1 && n <= 100)) return (countBad.value = true);
  try {
    const r = await meetingRediarize(props.id, n);
    meetingLive.progress[props.id] = 0;
    if (d.value) d.value.meeting = r;
  } catch (e) {
    ElMessage.error(String(e));
  }
}
</script>

<template>
  <div v-if="m && d" class="md">
    <div class="md-h">
      <button class="btn ghost sm" @click="$emit('back')">← 会议列表</button>
      <h2 :title="m.title">{{ m.title }}</h2>
      <span class="meta">{{ fmtStarted(m.started_at) }} · {{ fmtMs(m.duration_ms) }}</span>
      <span class="st" :class="m.status">{{ statusText(m.status, meetingLive.progress[id]) }}</span>
    </div>
    <div v-if="m.status === 'processing'" class="prog">
      <span>正在重新区分说话人，完成后自动刷新</span>
      <el-progress :percentage="progress" :indeterminate="!progress" :show-text="false" />
    </div>
    <div class="md-b">
      <div class="left">
        <audio ref="audio" class="player" controls preload="metadata" :src="meetingAudioUrl(id)" @timeupdate="onTime" @seeked="onTime" />
        <ul ref="listEl" class="segs">
          <li v-if="!d.segments.length" class="empty">这场会议没有转写出文字</li>
          <li v-for="(s, i) in d.segments" :key="s.id" class="seg" :class="{ on: i === cur }" tabindex="0" @click="seek(s)" @keydown.enter="seek(s)">
            <span class="at">{{ fmtMs(s.start_ms) }}</span>
            <span class="spk" :class="{ none: s.speaker_idx == null }" :style="{ '--h': speakerHue(s.speaker_idx) ?? undefined }">{{ nameOf(s.speaker_idx) }}</span>
            <span class="tx">{{ s.text }}</span>
          </li>
        </ul>
      </div>
      <aside class="side">
        <section class="mcard">
          <h3>说话人</h3>
          <p class="help">改名或关联人员后，整场会议的句子一起更新</p>
          <p v-if="!d.speakers.length" class="help">还没有识别出说话人</p>
          <div v-for="s in d.speakers" :key="s.idx" class="sp">
            <span class="sw" :style="{ '--h': speakerHue(s.idx) ?? undefined }" aria-hidden="true" />
            <input class="field" :value="s.label" maxlength="30" :disabled="busy" :aria-label="`说话人${s.idx + 1}的名称`" @change="onLabel(s, $event)" @keydown.enter="($event.target as HTMLInputElement).blur()" />
            <DictSelect
              :model-value="s.person_id"
              kind="person"
              placeholder="关联人员"
              :class="{ off: busy }"
              @update:model-value="(v: number | null) => saveSpeaker(s, s.label, v)"
            />
          </div>
        </section>
        <section class="mcard">
          <h3>重新校正</h3>
          <p class="help">说话人分得不对时，填上实际人数后重新区分（不填自动判断）</p>
          <div class="re">
            <input v-model="count" class="field cnt" :class="{ bad: countBad }" type="number" min="1" max="100" step="1" placeholder="人数" aria-label="参会人数" @input="countBad = false" />
            <button class="btn primary sm" :disabled="busy" @click="rediarize">重新校正</button>
          </div>
          <p v-if="countBad" class="help bad">人数需为 1–100 的整数</p>
        </section>
        <section class="mcard todo">
          <h3>纪要和待办</h3>
          <p class="help">下一步实现：根据转写文字生成会议纪要和待办</p>
        </section>
      </aside>
    </div>
  </div>
</template>

<style scoped>
.md { flex: 1; min-height: 0; display: flex; flex-direction: column; }
.md-h { display: flex; align-items: center; gap: 12px; padding: 12px 0 10px; }
h2 { font: 600 17px var(--font-d); min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.meta { font-size: 12.5px; color: var(--ink-3); font-variant-numeric: tabular-nums; white-space: nowrap; margin-left: auto; }
.st { font-size: 12px; line-height: 20px; padding: 0 10px; border-radius: var(--r-pill); background: rgba(var(--c-ink), 0.05); color: var(--ink-2); white-space: nowrap; }
.st.recording { background: var(--red-bg); color: var(--red); }
.st.processing { background: var(--accent-soft); color: var(--accent); }
.st.done { background: var(--green-bg); color: var(--green); }
.st.failed { background: var(--amber-bg); color: var(--amber); }
.prog { display: flex; flex-direction: column; gap: 4px; font-size: 12px; color: var(--ink-3); padding-bottom: 10px; }
.md-b { flex: 1; min-height: 0; display: grid; grid-template-columns: 1fr 280px; gap: 20px; border-top: 1px solid var(--line); }
.left { min-height: 0; display: flex; flex-direction: column; }
.player { width: 100%; margin: 12px 0 8px; height: 40px; }
.segs { list-style: none; padding: 0 0 16px; flex: 1; min-height: 0; overflow: auto; }
.seg { display: flex; align-items: baseline; gap: 10px; padding: 7px 8px; border-radius: var(--r-sm); cursor: pointer; transition: background 0.15s; }
.seg:hover { background: rgba(var(--c-hi), 0.7); }
html.dark .seg:hover { background: var(--hover); }
.seg.on { background: var(--accent-soft); box-shadow: inset 3px 0 0 var(--accent); }
.at { font-size: 12px; color: var(--ink-3); font-variant-numeric: tabular-nums; width: 48px; flex: none; text-align: right; }
.seg .spk { flex: none; }
.tx { font-size: 14px; line-height: 1.6; }
.empty { padding: 40px 0; text-align: center; color: var(--ink-3); font-size: 13px; cursor: default; }
.side { overflow: auto; padding: 12px 0 16px; display: flex; flex-direction: column; gap: 12px; scrollbar-width: none; }
.side h3 { font: 600 14px/1.2 var(--font-d); }
.help { font-size: 12px; color: var(--ink-3); margin: 4px 0 8px; }
.help.bad { color: var(--red); margin-bottom: 0; }
.sp { display: grid; grid-template-columns: 10px 1fr 1fr; align-items: center; gap: 6px; margin-top: 6px; }
.sp .field { height: 34px; font-size: 13px; padding: 0 8px; }
.sw { width: 10px; height: 10px; border-radius: 50%; background: hsl(var(--h, 0) 60% 52%); }
.off { pointer-events: none; opacity: 0.5; }
.re { display: flex; gap: 8px; align-items: center; }
.cnt { width: 90px; height: 28px; }
.todo { border-style: dashed; }
@container (max-width: 900px) {
  .md-b { grid-template-columns: 1fr 220px; }
  .sp { grid-template-columns: 10px 1fr; }
  .sp :deep(.dsel) { grid-column: 2; }
}
</style>
