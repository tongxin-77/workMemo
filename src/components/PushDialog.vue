<script setup lang="ts">
import { computed, nextTick, reactive, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import { setMemoStatus, zentaoPush, zentaoPushOptions, ZT_PROJECT_STATUS, PRIORITY_LABEL, SOURCE_LABEL, type PushInput, type PushOptions } from "../api";
import { afterDone, askHours } from "../utils/hours";
import { draftOf, firstExecution, pushNotes, pushProblem, ZT_PRI } from "../utils/push";
import { pushAsk } from "../utils/pushState";

// §16 推送到禅道：选 项目 → 执行，确认字段后在禅道建任务；成功后条目转为禅道任务（进行中的随即开始，已完成的接着填工时完成）
const opts = ref<PushOptions | null>(null);
const loadErr = ref("");
const err = ref("");
const busy = ref(false);
const est = ref<string | number>("");
const d = reactive<PushInput>({ project_id: 0, execution_id: 0, name: "", desc: "", deadline: "", pri: 3, type: "devel", estimate: null });
const nameEl = ref<HTMLInputElement>();

const memo = computed(() => pushAsk.memo);
const project = computed(() => opts.value?.projects.find((p) => p.id === d.project_id) ?? null);
const execution = computed(() => project.value?.executions.find((e) => e.id === d.execution_id) ?? null);
const notes = computed(() => (memo.value ? pushNotes(memo.value) : []));

watch(
  () => pushAsk.open,
  async (open) => {
    if (!open || !pushAsk.memo) return;
    const m = pushAsk.memo;
    Object.assign(d, draftOf(m, { project_id: null, execution_id: null }));
    opts.value = null;
    est.value = "";
    loadErr.value = err.value = "";
    try {
      const o = await zentaoPushOptions(m.id);
      if (pushAsk.memo?.id !== m.id) return;
      opts.value = o;
      Object.assign(d, { project_id: o.project_id ?? 0, execution_id: o.execution_id ?? 0 });
      await nextTick();
      nameEl.value?.focus();
    } catch (e) {
      loadErr.value = String(e);
    }
  },
);

function onProject() {
  d.execution_id = opts.value ? firstExecution(opts.value, d.project_id) : 0;
}

const close = () => {
  if (!busy.value) pushAsk.open = false;
};
const range = (b: string, e: string) => (b || e ? `${b.slice(5) || "?"} ~ ${e.slice(5) || "?"}` : "");

async function ok() {
  d.estimate = est.value === "" || est.value == null ? null : Number(est.value);
  err.value = pushProblem(d);
  if (err.value || !memo.value) return;
  busy.value = true;
  let m;
  try {
    m = await zentaoPush(memo.value.id, { ...d, name: d.name.trim() });
  } catch (e) {
    err.value = String(e); // 创建失败：本地什么都没变
    return;
  } finally {
    busy.value = false;
  }
  pushAsk.open = false;
  pushAsk.changed++;
  const no = `#${m.external_id}`;
  if (m.status === "done") {
    // 本地已完成：接着走正常的完成流程（AI 预填工时）
    const f = await askHours(m);
    if (f == null) {
      ElMessage.warning(`已建成禅道任务 ${no}；禅道中尚未完成，点 ⚠ 补填工时`);
    } else {
      try {
        await afterDone(await setMemoStatus(m.id, "done", f.hours, f.comment));
      } catch (e) {
        ElMessage.error(String(e));
      }
    }
    pushAsk.changed++;
  } else if (m.sync_error) {
    ElMessage.warning({ message: `已建成禅道任务 ${no}；${m.sync_error}`, duration: 6000 });
  } else {
    ElMessage.success(`已同步到禅道：任务 ${no}${m.status === "doing" ? "，已开始" : ""}`);
  }
}

function onKey(e: KeyboardEvent) {
  if (e.key === "Escape") {
    e.stopPropagation();
    close();
  }
}
</script>

<template>
  <Transition name="mask">
    <div v-if="pushAsk.open && memo" class="mask" role="dialog" aria-modal="true" aria-labelledby="pTitle" @mousedown.self="close" @keydown.capture="onKey">
      <form class="dlg" @submit.prevent="ok">
        <header>
          <h2 id="pTitle">同步到禅道</h2>
          <button type="button" class="x" aria-label="关闭" @click="close">✕</button>
        </header>
        <div class="bd">
          <p class="route" aria-label="推送去向">
            <span class="src" :class="memo.source === 'feishu' ? 'fs' : 'local'">{{ SOURCE_LABEL[memo.source] }}</span>
            <svg viewBox="0 0 24 8" aria-hidden="true"><path d="M0 4h21M18 1l3 3-3 3" /></svg>
            <span class="src zt">禅道</span>
            <span class="dest" :class="{ empty: !execution }">{{ execution ? `${project!.name} / ${execution.name}` : "选择项目和执行" }}</span>
          </p>

          <p v-if="loadErr" class="err">{{ loadErr }}</p>
          <p v-else-if="!opts" class="loading" role="status">正在从禅道读取执行…</p>

          <div class="form">
            <label for="pProj">项目</label>
            <select id="pProj" v-model.number="d.project_id" class="field" :disabled="!opts" @change="onProject">
              <option :value="0" disabled>选择项目</option>
              <option v-for="p in opts?.projects ?? []" :key="p.id" :value="p.id">{{ p.name }}{{ p.error ? "（读取失败）" : !p.executions.length ? "（没有未关闭的执行）" : "" }}</option>
            </select>
            <label for="pExec">执行</label>
            <select id="pExec" v-model.number="d.execution_id" class="field" :disabled="!project?.executions.length">
              <option :value="0" disabled>{{ project?.error ? "读取失败" : project && !project.executions.length ? "没有未关闭的执行" : "选择执行" }}</option>
              <option v-for="e in project?.executions ?? []" :key="e.id" :value="e.id">
                {{ e.name }}{{ range(e.begin, e.end) ? `　${range(e.begin, e.end)}` : "" }}{{ e.status !== "doing" ? `　${ZT_PROJECT_STATUS[e.status] ?? e.status}` : "" }}
              </option>
            </select>
            <p v-if="project?.error" class="full perr" :title="project.error">{{ project.error }}</p>

            <label for="pName">任务名<i>*</i></label>
            <input id="pName" ref="nameEl" v-model="d.name" class="field full" maxlength="200" />

            <label for="pType">类型</label>
            <select id="pType" v-model="d.type" class="field">
              <option v-for="t in opts?.types ?? [{ value: 'devel', label: '开发' }]" :key="t.value" :value="t.value">{{ t.label }}</option>
            </select>
            <label for="pPri">优先级</label>
            <select id="pPri" v-model.number="d.pri" class="field">
              <option v-for="(l, k) in PRIORITY_LABEL" :key="k" :value="ZT_PRI[k]">{{ l }}</option>
            </select>

            <label for="pDue">截止<i>*</i></label>
            <input id="pDue" v-model="d.deadline" class="field" type="date" required />
            <label for="pEst">预计工时</label>
            <span class="est"><input id="pEst" v-model="est" class="field" type="number" min="0" max="1000" step="0.5" placeholder="可不填" /> 小时</span>

            <label>指派给</label>
            <span class="full who">{{ opts?.account ?? "…" }}（我）</span>

            <label for="pDesc" class="top">描述</label>
            <textarea id="pDesc" v-model="d.desc" class="field full" placeholder="可不填" />
          </div>

          <ul class="notes">
            <li v-for="n in notes" :key="n">{{ n }}</li>
          </ul>
          <p v-if="err" class="err" role="alert">{{ err }}</p>
        </div>
        <footer>
          <button type="button" class="btn" :disabled="busy" @click="close">取消</button>
          <button class="btn primary" :disabled="busy || !opts">{{ busy ? "正在创建…" : "在禅道中创建" }}</button>
        </footer>
      </form>
    </div>
  </Transition>
</template>

<style scoped>
.mask { position: fixed; inset: 0; z-index: 1020; background: var(--scrim); backdrop-filter: blur(6px); display: grid; place-items: center; }
.dlg { width: 600px; max-width: calc(100vw - 32px); max-height: calc(100vh - 48px); display: flex; flex-direction: column; border-radius: var(--r-lg);
  background: rgba(var(--c-hi), 0.94); backdrop-filter: blur(40px); box-shadow: 0 30px 70px rgba(var(--c-shadow), 0.28); border: 1px solid rgba(var(--c-edge), 0.9); }
.mask-enter-active, .mask-leave-active { transition: opacity 0.18s; }
.mask-enter-from, .mask-leave-to { opacity: 0; }
header { display: flex; align-items: center; padding: 18px 24px 6px; }
h2 { font: 600 17px var(--font-d); }
.x { margin-left: auto; width: 30px; height: 30px; border-radius: 8px; color: var(--ink-3); }
.x:hover { background: rgba(var(--c-ink), 0.06); color: var(--ink); }
.bd { padding: 8px 24px 4px; overflow: auto; }
footer { display: flex; align-items: center; justify-content: flex-end; gap: 8px; padding: 14px 24px 20px; }

/* 去向：来源小标 → 禅道 项目 / 执行，随选择实时变化 */
.route { display: flex; align-items: center; gap: 8px; margin-bottom: 14px; padding: 10px 12px; border-radius: var(--r-md);
  background: rgba(var(--c-ink), 0.035); font-size: 13px; min-width: 0; }
.route svg { width: 22px; height: 8px; flex: none; fill: none; stroke: var(--ink-3); stroke-width: 1.4; stroke-linecap: round; stroke-linejoin: round; }
.src.local { color: var(--ink-2); background: rgba(var(--c-ink), 0.08); }
.dest { font-weight: 500; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
.dest.empty { font-weight: 400; color: var(--ink-3); }
.loading { margin: -4px 0 12px; font-size: 12.5px; color: var(--ink-3); }

.form { display: grid; grid-template-columns: 64px 1fr 64px 1fr; gap: 12px 14px; align-items: center; }
.form > label { font-size: 13px; color: var(--ink-2); }
.form > label.top { align-self: start; padding-top: 8px; }
.form label i { color: var(--red); font-style: normal; margin-left: 2px; }
.form .full { grid-column: 2 / -1; }
.form select, .form input { min-width: 0; width: 100%; }
.est { display: flex; align-items: center; gap: 8px; font-size: 13px; color: var(--ink-2); }
.est .field { width: 90px; flex: none; font-variant-numeric: tabular-nums; }
.who { font-size: 13.5px; }
textarea.field { height: 96px; }
.perr { margin-top: -6px; font-size: 12px; color: var(--amber); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.notes { margin: 14px 0 0; padding: 0 0 0 16px; font-size: 12px; line-height: 1.6; color: var(--ink-3); }
.err { margin: 12px 0 0; padding: 8px 12px; border-radius: var(--r-sm); background: var(--amber-bg); color: var(--amber); font-size: 12.5px; overflow-wrap: anywhere; }
</style>
