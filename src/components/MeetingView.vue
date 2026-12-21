<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from "vue";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import MeetingList from "./MeetingList.vue";
import MeetingRecorder from "./MeetingRecorder.vue";
import MeetingDetail from "./MeetingDetail.vue";
import { modelDownload, modelImport, modelStatus, onModelProgress, type ModelProgress, type ModelStatus } from "../api";
import { initMeetingEvents, meetingNav, rec } from "../utils/meetingState";

/** 第 19 节会议页：录音中显示实时字幕，否则列表 / 详情；转写模型未就绪时在列表上方引导下载或导入 */
const models = ref<ModelStatus | null>(null);
const ready = computed(() => !!models.value?.models.every((m) => m.ready));
const dl = reactive({ busy: false, msg: "", bad: false, progress: null as ModelProgress | null });

async function loadModels() {
  try {
    models.value = await modelStatus();
  } catch (e) {
    Object.assign(dl, { msg: String(e), bad: true });
  }
}
const unlisten = onModelProgress((p) => (dl.progress = p));
onBeforeUnmount(() => unlisten.then((f) => f()));

async function download() {
  Object.assign(dl, { busy: true, msg: "", bad: false, progress: null });
  try {
    models.value = await modelDownload();
  } catch (e) {
    Object.assign(dl, { msg: String(e), bad: true });
    await loadModels();
  } finally {
    Object.assign(dl, { busy: false, progress: null });
  }
}

async function importDir() {
  let dir: string | string[] | null;
  try {
    dir = await openDialog({ directory: true, multiple: false, title: "选择模型所在目录" });
  } catch (e) {
    return Object.assign(dl, { msg: `打开目录选择失败：${e}`, bad: true });
  }
  if (typeof dir !== "string" || !dir) return;
  Object.assign(dl, { busy: true, msg: "正在导入…", bad: false });
  try {
    await modelImport(dir);
    dl.msg = "";
  } catch (e) {
    Object.assign(dl, { msg: String(e), bad: true });
  } finally {
    dl.busy = false;
    await loadModels();
  }
}

const mb = (n: number) => (n / 1048576).toFixed(1);
const prog = computed(() => {
  const p = dl.progress;
  if (!p) return null;
  const name = models.value?.models.find((m) => m.id === p.id)?.name ?? p.id;
  return { text: `正在下载${name} ${mb(p.received)}${p.total ? `/${mb(p.total)}` : ""} MB`, pct: p.total ? Math.min(100, Math.floor((p.received * 100) / p.total)) : 0 };
});

onMounted(() => {
  initMeetingEvents();
  loadModels();
});
</script>

<template>
  <div class="mtg">
    <MeetingRecorder v-if="rec.meeting" />
    <MeetingDetail v-else-if="meetingNav.detailId != null" :id="meetingNav.detailId" @back="meetingNav.detailId = null" />
    <template v-else>
      <div v-if="models && !ready" class="guide mcard">
        <h3>先下载会议转写模型</h3>
        <p>会议记录在本机实时转写并区分说话人，音频不出本机。需要先下载约 200MB 模型（解压后约 280MB），从 GitHub 下载，需要能访问 GitHub 或开着系统代理。下载不了时，可在别处下好，用「手动导入」选中所在目录。</p>
        <div v-if="prog" class="prog">
          <span>{{ prog.text }}</span>
          <el-progress :percentage="prog.pct" :indeterminate="!dl.progress?.total" :show-text="false" />
        </div>
        <div class="acts">
          <span class="msg" :class="{ bad: dl.bad }" role="status">{{ dl.msg }}</span>
          <button class="btn sm" :disabled="dl.busy" @click="importDir">手动导入</button>
          <button class="btn sm primary" :disabled="dl.busy" @click="download">{{ dl.busy && dl.progress ? "下载中…" : "去下载" }}</button>
        </div>
      </div>
      <MeetingList :ready="ready" />
    </template>
  </div>
</template>

<style scoped>
.mtg { flex: 1; min-height: 0; border-top: 1px solid var(--line); display: flex; flex-direction: column; }
.guide { margin: 14px 0 0; }
.guide h3 { font: 600 14px/1.2 var(--font-d); }
.guide p { font-size: 12.5px; color: var(--ink-2); margin: 6px 0 10px; }
.prog { display: flex; flex-direction: column; gap: 4px; font-size: 12px; color: var(--ink-3); margin-bottom: 10px; }
.acts { display: flex; align-items: center; gap: 8px; }
.msg { margin-right: auto; font-size: 12px; color: var(--ink-3); overflow-wrap: anywhere; }
.msg.bad { color: var(--red); }
</style>
