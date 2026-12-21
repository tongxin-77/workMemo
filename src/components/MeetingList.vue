<script setup lang="ts">
import { nextTick, onMounted, reactive, ref, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import DictSelect from "./DictSelect.vue";
import { dict, meetingDelete, meetingList, meetingRecordingId, meetingRename, meetingStart, type Meeting } from "../api";
import { adopt, beginRecording, meetingLive, meetingNav, rec } from "../utils/meetingState";
import { canAdopt, defaultTitle, fmtMs, fmtStarted, statusText } from "../utils/meeting";

/** 会议列表（按开始时间倒序，后端已排好）与新建会议 */
const props = defineProps<{ ready: boolean }>();

const list = ref<Meeting[]>([]);

async function load() {
  try {
    list.value = await meetingList();
    // 界面重新加载等情况下 store 丢了，而后端仍在录音：接上
    const cur = list.value.find((m) => m.status === "recording");
    if (cur) await tryAdopt(cur);
  } catch (e) {
    ElMessage.error(String(e));
  }
}

/** 正在开始录音时，库里已有这条 recording 记录但可能随后失败被删：不接；接之前向后端确认确实在录这场会议 */
async function tryAdopt(m: Meeting) {
  const recordingId = await meetingRecordingId();
  if (canAdopt(m.id, { busy: !!rec.meeting || form.busy, recordingId })) await adopt(m);
}
watch(() => meetingLive.changed, load);
onMounted(load);

const projectName = (id: number | null) => dict.project.find((p) => p.id === id)?.name;

function open(m: Meeting) {
  if (m.status !== "recording") meetingNav.detailId = m.id;
  else tryAdopt(m).catch((e) => ElMessage.error(String(e)));
}

async function rename(m: Meeting) {
  let title: string;
  try {
    ({ value: title } = await ElMessageBox.prompt("会议标题", "重命名", {
      inputValue: m.title,
      confirmButtonText: "保存",
      cancelButtonText: "取消",
      inputValidator: (v) => !!v.trim() || "标题不能为空",
    }));
  } catch {
    return;
  }
  try {
    await meetingRename(m.id, title);
    await load();
  } catch (e) {
    ElMessage.error(String(e));
  }
}

async function remove(m: Meeting) {
  try {
    await ElMessageBox.confirm(`删除『${m.title}』？录音、转写文字和说话人都会删除，不能恢复。`, "删除会议", {
      type: "warning",
      confirmButtonText: "删除",
      cancelButtonText: "取消",
      confirmButtonClass: "el-button--danger",
    });
  } catch {
    return;
  }
  try {
    await meetingDelete(m.id);
    await load();
  } catch (e) {
    ElMessage.error(String(e));
  }
}

// ---- 新建会议
const form = reactive({ open: false, busy: false, title: "", project: null as number | null, count: "" });
const titleIn = ref<HTMLInputElement>();
const countBad = ref(false);

function openNew() {
  Object.assign(form, { open: true, busy: false, title: defaultTitle(new Date()), project: null, count: "" });
  countBad.value = false;
  nextTick(() => titleIn.value?.select());
}

async function start() {
  const n = form.count === "" ? null : Number(form.count);
  if (n !== null && !(Number.isInteger(n) && n >= 1 && n <= 100)) return (countBad.value = true);
  form.busy = true;
  try {
    // 先加载模型再打开麦克风，要几秒
    beginRecording(await meetingStart(form.title, form.project, n));
    form.open = false;
  } catch (e) {
    ElMessage.error(String(e));
  } finally {
    form.busy = false;
  }
}

function onKey(e: KeyboardEvent) {
  if (e.key === "Escape" && !form.busy) {
    e.stopPropagation();
    form.open = false;
  }
}
</script>

<template>
  <div class="ml">
    <div class="ml-h">
      <span>共 {{ list.length }} 场会议</span>
      <button class="btn primary" :disabled="!props.ready || !!rec.meeting" :title="props.ready ? '' : '请先下载会议转写模型'" @click="openNew">+ 新建会议</button>
    </div>
    <ul v-if="list.length" class="rows">
      <li v-for="m in list" :key="m.id" class="row" tabindex="0" @click="open(m)" @keydown.enter="open(m)">
        <span class="t" :title="m.title">{{ m.title }}</span>
        <span v-if="projectName(m.project_id)" class="proj">{{ projectName(m.project_id) }}</span>
        <span class="d">{{ fmtStarted(m.started_at) }}</span>
        <span class="d dur">{{ m.status === "recording" ? "—" : fmtMs(m.duration_ms) }}</span>
        <span class="st" :class="m.status">{{ statusText(m.status, meetingLive.progress[m.id]) }}</span>
        <span class="ops">
          <button class="btn ghost sm" @click.stop="rename(m)">重命名</button>
          <button class="btn danger sm" :disabled="m.status === 'recording' || m.status === 'processing'" @click.stop="remove(m)">删除</button>
        </span>
      </li>
    </ul>
    <p v-else class="empty">还没有会议记录。{{ props.ready ? "点「新建会议」开始录音，说话会实时转成文字。" : "" }}</p>

    <Transition name="mask">
      <div v-if="form.open" class="mask" role="dialog" aria-modal="true" aria-labelledby="mnTitle" @mousedown.self="!form.busy && (form.open = false)" @keydown.capture="onKey">
        <form class="dlg" @submit.prevent="start">
          <header>
            <h2 id="mnTitle">新建会议</h2>
            <button type="button" class="x" aria-label="关闭" :disabled="form.busy" @click="form.open = false">✕</button>
          </header>
          <div class="bd">
            <label class="lbl" for="mnT">标题</label>
            <input id="mnT" ref="titleIn" v-model="form.title" class="field" maxlength="100" />
            <label class="lbl" for="mnP">项目（可选）</label>
            <DictSelect id="mnP" v-model="form.project" kind="project" />
            <label class="lbl" for="mnC">参会人数（可选）</label>
            <input id="mnC" v-model="form.count" class="field cnt" :class="{ bad: countBad }" type="number" min="1" max="100" step="1" placeholder="自动" @input="countBad = false" />
            <p class="tip" :class="{ bad: countBad }">{{ countBad ? "人数需为 1–100 的整数" : "填了会后区分说话人更准；不填自动判断" }}</p>
          </div>
          <footer>
            <span class="hint">音频只在本机处理</span>
            <button type="button" class="btn" :disabled="form.busy" @click="form.open = false">取消</button>
            <button class="btn primary" :disabled="form.busy">{{ form.busy ? "正在加载模型…" : "开始录音" }}</button>
          </footer>
        </form>
      </div>
    </Transition>
  </div>
</template>

<style scoped>
.ml { flex: 1; min-height: 0; display: flex; flex-direction: column; }
.ml-h { display: flex; align-items: center; justify-content: space-between; padding: 12px 0; font-size: 12.5px; color: var(--ink-3); }
.rows { list-style: none; padding: 0 0 16px; overflow: auto; flex: 1; min-height: 0; }
.row { display: flex; align-items: center; gap: 12px; padding: 10px 12px; border-radius: var(--r-md); cursor: pointer; transition: background 0.15s; }
.row:hover { background: rgba(var(--c-hi), 0.7); }
html.dark .row:hover { background: var(--card); }
.t { flex: 1; min-width: 0; font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.d { font-size: 12.5px; color: var(--ink-3); font-variant-numeric: tabular-nums; white-space: nowrap; }
.dur { width: 64px; text-align: right; }
.st { width: 92px; font-size: 12px; text-align: center; line-height: 20px; border-radius: var(--r-pill); background: rgba(var(--c-ink), 0.05); color: var(--ink-2); white-space: nowrap; }
.st.recording { background: var(--red-bg); color: var(--red); font-weight: 600; }
.st.processing { background: var(--accent-soft); color: var(--accent); }
.st.done { background: var(--green-bg); color: var(--green); }
.st.failed { background: var(--amber-bg); color: var(--amber); }
.ops { display: flex; gap: 2px; opacity: 0; transition: opacity 0.15s; }
.row:hover .ops, .row:focus-within .ops { opacity: 1; }
.empty { padding: 40px 0; text-align: center; color: var(--ink-3); font-size: 13px; }

.mask { position: fixed; inset: 0; z-index: 1030; background: var(--scrim); backdrop-filter: blur(6px); display: grid; place-items: center; }
.dlg { width: 440px; max-width: calc(100vw - 32px); border-radius: var(--r-lg); background: rgba(var(--c-hi), 0.94); backdrop-filter: blur(40px);
  box-shadow: 0 30px 70px rgba(var(--c-shadow), 0.28); border: 1px solid rgba(var(--c-edge), 0.9); }
.mask-enter-active, .mask-leave-active { transition: opacity 0.18s; }
.mask-enter-from, .mask-leave-to { opacity: 0; }
header { display: flex; align-items: center; padding: 18px 24px 6px; }
h2 { font: 600 17px var(--font-d); }
.x { margin-left: auto; width: 30px; height: 30px; border-radius: 8px; color: var(--ink-3); }
.x:hover { background: rgba(var(--c-ink), 0.06); color: var(--ink); }
.bd { padding: 4px 24px; }
.lbl { display: block; margin: 12px 0 6px; font-size: 13px; color: var(--ink-2); }
.cnt { width: 120px; }
.tip { margin-top: 6px; font-size: 12px; color: var(--ink-3); }
.tip.bad { color: var(--red); }
footer { display: flex; align-items: center; justify-content: flex-end; gap: 8px; padding: 18px 24px 20px; }
.hint { margin-right: auto; font-size: 12px; color: var(--ink-3); }
</style>
