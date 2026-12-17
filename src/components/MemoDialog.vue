<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, reactive, ref, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import AiQuestions from "./AiQuestions.vue";
import DictSelect from "./DictSelect.vue";
import {
  ai,
  aiRefineRequirement,
  createMemo,
  deleteMemo,
  listTags,
  updateMemo,
  isZentaoTask,
  zentao,
  SOURCE_LABEL,
  NEXT_STATUS,
  PRIORITY_LABEL,
  STATUS_LABEL,
  type AiQuestion,
  type Memo,
  type MemoInput,
} from "../api";
import { afterDone, askHours, openExternal, type Finish } from "../utils/hours";
import { srcBadge } from "../utils/sync";
import SyncWarn from "./SyncWarn.vue";
import ClaudeLink from "./ClaudeLink.vue";
import WorkDirField from "./WorkDirField.vue";
import { claude } from "../utils/claudeState";
import { canPush } from "../utils/push";
import { askPush } from "../utils/pushState";

/** aiFrom：从“已识别 · 点此修改”打开时为快速录入的原句，用于提示并高亮 AI 填过的字段 */
const props = defineProps<{ modelValue: boolean; memo: Memo | null; aiFrom?: string | null }>();
const emit = defineEmits<{ "update:modelValue": [boolean]; saved: [number]; deleted: []; settings: []; answered: [] }>();

const CHANNELS = ["飞书", "会议", "口头", "禅道", "邮件"];

const empty = (): MemoInput => ({
  title: "",
  content: "",
  type: "task",
  status: "todo",
  priority: "medium",
  project_id: null,
  person_id: null,
  source_channel: "",
  due_date: null,
  tags: "",
});

const form = reactive<MemoInput>(empty());
const tags = ref<string[]>([]);
const tagInput = ref("");
const tagOptions = ref<string[]>([]);
const titleBad = ref(false);
const dueFocus = ref(false);
const saving = ref(false);
const titleEl = ref<HTMLInputElement>();

// A5：弹窗顶部显示同一组追问；在这里回答会直接写库，并把答案同步到表单
const asked = ref<Memo | null>(null); // 最近一次从库里拿到的条目（问题与已入库的字段值）
const QFIELDS = ["project_id", "person_id", "due_date", "type"] as const;
const QNAME: Record<(typeof QFIELDS)[number], AiQuestion["field"]> = { project_id: "project", person_id: "person", due_date: "due_date", type: "type" };
/** 表单里已改过的字段，其问题先隐藏（保存时 update_memo 会删除） */
const editedFields = computed(() =>
  asked.value ? QFIELDS.filter((k) => (form[k] || null) !== (asked.value![k] || null)).map((k) => QNAME[k]) : [],
);
function onAnswered(m: Memo) {
  for (const k of QFIELDS) if ((form[k] || null) === (asked.value?.[k] || null)) (form as any)[k] = m[k];
  asked.value = m;
  emit("answered");
}

// 第 5 步（13.3）：同步条目的标题、内容、截止以远端为准，只读；项目取自远端时也只读；本地备注只对同步条目显示
const synced = computed(() => !!props.memo && props.memo.source !== "local");
const src = computed(() => (props.memo ? SOURCE_LABEL[props.memo.source] : ""));
const localNote = ref("");

// 新建时从“待处理”出发；编辑时按流转规则给出可选项
const statusOptions = computed(() => (props.memo ? NEXT_STATUS[props.memo.status] : NEXT_STATUS.todo));

const close = () => emit("update:modelValue", false);

function onKey(e: KeyboardEvent) {
  if (e.key !== "Escape" || document.querySelector(".el-message-box")) return;
  if (refine.open) refine.open = false;
  else close();
}

// A2 AI 整理：预览新旧对比，点“替换”只写入内容框，仍需“保存”才入库
const refine = reactive({ open: false, busy: false, old: "", text: "" });
const refineSource = computed(() => form.content.trim() || form.title.trim());

async function openRefine() {
  Object.assign(refine, { open: true, busy: true, old: form.content, text: "" });
  try {
    const r = await aiRefineRequirement(refineSource.value);
    const acc = r.acceptance.length ? r.acceptance.map((a, k) => `${k + 1}. ${a}`).join("\n") : "待补充";
    refine.text = `【背景】\n${r.background}\n\n【目标】\n${r.goal}\n\n【需求描述】\n${r.description}\n\n【验收标准】\n${acc}`;
  } catch (e) {
    refine.open = false;
    ElMessage.error(String(e));
  } finally {
    refine.busy = false;
  }
}
function applyRefine() {
  form.content = refine.text;
  refine.open = false;
  ElMessage.success("已替换内容，记得保存");
}
/** 预览中高亮【小节】标题 */
const refineParts = computed(() => refine.text.split(/(【[^】]+】)/).filter(Boolean).map((t) => ({ t, h: /^【.+】$/.test(t) })));

/** AI 补全过的非空字段加淡紫底 */
const filled = (v: unknown) => !!props.aiFrom && !!v;

watch(
  () => props.modelValue,
  async (open) => {
    if (!open) return window.removeEventListener("keydown", onKey);
    window.addEventListener("keydown", onKey);
    const m = props.memo;
    Object.assign(form, empty(), m ? pick(m) : {});
    asked.value = m;
    localNote.value = m?.local_note ?? "";
    tags.value = form.tags.split(",").map((t) => t.trim()).filter(Boolean);
    tagInput.value = "";
    titleBad.value = false;
    refine.open = false;
    await nextTick();
    if (synced.value) document.getElementById("fSt")?.focus();
    else titleEl.value?.focus();
    try {
      tagOptions.value = await listTags();
    } catch {
      tagOptions.value = [];
    }
  },
);
onBeforeUnmount(() => window.removeEventListener("keydown", onKey));

function pick(m: Memo): MemoInput {
  const { title, content, type, status, priority, project_id, person_id, source_channel, due_date, tags } = m;
  return { title, content, type, status, priority, project_id, person_id, source_channel, due_date, tags };
}

function addTag(e: KeyboardEvent) {
  if (e.isComposing || e.keyCode === 229) return;
  const v = tagInput.value.trim().replace(/,/g, "");
  if (v && !tags.value.includes(v)) tags.value.push(v);
  tagInput.value = "";
}

function onTagBackspace() {
  if (!tagInput.value) tags.value.pop();
}

async function save() {
  if (!form.title.trim()) {
    titleBad.value = true;
    titleEl.value?.focus();
    return;
  }
  const data: MemoInput = { ...form, tags: tags.value.join(","), due_date: form.due_date || null };
  if (data.type === "task") {
    data.person_id = null;
    data.source_channel = "";
  }
  if (synced.value) data.local_note = localNote.value;
  // 第 5 步：同步的禅道任务在这里改为已完成，先问本次消耗工时；取消则不保存
  let fin: Finish | undefined;
  const finishing = !!props.memo && props.memo.status !== "done" && data.status === "done";
  if (finishing && isZentaoTask(props.memo!)) {
    const f = await askHours(props.memo!);
    if (f == null) return;
    fin = f;
  }
  saving.value = true;
  try {
    const m = props.memo ? await updateMemo(props.memo.id, data, fin?.hours, fin?.comment) : await createMemo(data);
    if (!(finishing && synced.value)) ElMessage.success(props.memo ? "已保存" : "已新建");
    close();
    emit("saved", m.id);
    if (finishing && synced.value) {
      await afterDone(m);
      emit("saved", m.id);
    }
  } catch (e) {
    ElMessage.error(String(e));
  } finally {
    saving.value = false;
  }
}

async function remove() {
  const m = props.memo;
  if (!m) return;
  try {
    await ElMessageBox.confirm(`确定删除“${m.title}”？删除后无法恢复。`, "删除备忘", {
      type: "warning",
      confirmButtonText: "删除",
      cancelButtonText: "取消",
      confirmButtonClass: "el-button--danger",
    });
  } catch {
    return;
  }
  try {
    await deleteMemo(m.id);
    ElMessage.success("已删除");
    close();
    emit("deleted");
  } catch (e) {
    ElMessage.error(String(e));
  }
}

// §16：非禅道条目可推送到禅道（未保存的修改不会带过去，故先关闭本弹窗再打开推送弹窗）
const pushable = computed(() => canPush(props.memo, zentao.ready));
function push() {
  const m = props.memo!;
  close();
  askPush(m);
}

const meta = computed(() => {
  const m = props.memo;
  if (!m) return "仅标题必填";
  const t = (s: string) => s.slice(0, 16).replace("T", " ");
  return `创建于 ${t(m.created_at)}${m.completed_at ? ` · 完成于 ${t(m.completed_at)}` : ""}`;
});
</script>

<template>
  <Transition name="mask">
    <div v-if="modelValue" class="mask" role="dialog" aria-modal="true" aria-labelledby="dlgTitle" @mousedown.self="close">
      <div class="dlg">
        <header>
          <h2 id="dlgTitle">{{ memo ? "编辑备忘" : "新建备忘" }}</h2>
          <span v-if="aiFrom" class="ai-note" :title="aiFrom">已从「{{ aiFrom }}」自动补全，可直接修改</span>
          <button class="x" aria-label="关闭" @click="close">✕</button>
        </header>
        <div class="bd">
          <AiQuestions v-if="asked" :memo="asked" inline :hide="editedFields" @answered="onAnswered" />
          <div v-if="memo && synced" class="synced">
            <button class="src" :class="srcBadge(memo)!.cls" :title="srcBadge(memo)!.tip" @click="openExternal(memo.external_url)">{{ src }}</button>
            <span>
              标题、内容、截止时间{{ memo.project_remote ? "、项目" : "" }}以{{ src }}为准，下次同步会覆盖；状态、优先级、标签和本地备注可以改。
              <span v-if="memo.sync_error" class="sync-err"><SyncWarn :memo="memo" /> {{ memo.sync_error }}</span>
            </span>
          </div>
          <div class="form">
            <label for="fTitle">标题<i>*</i></label>
            <input
              id="fTitle"
              ref="titleEl"
              v-model="form.title"
              class="field full"
              :class="{ bad: titleBad, filled: filled(form.title) }"
              maxlength="200"
              :readonly="synced"
              :title="synced ? `以${src}为准，只读` : undefined"
              @input="titleBad = false"
            />
            <p v-if="titleBad" class="err">请填写标题</p>

            <label>类型</label>
            <div class="radios full">
              <label><input v-model="form.type" type="radio" value="task" />工作事项</label>
              <label><input v-model="form.type" type="radio" value="requirement" />需求</label>
            </div>

            <label for="fSt">状态</label>
            <select id="fSt" v-model="form.status" class="field">
              <option v-for="s in statusOptions" :key="s" :value="s">{{ STATUS_LABEL[s] }}</option>
            </select>
            <label for="fPri">优先级</label>
            <select id="fPri" v-model="form.priority" class="field" :class="{ filled: filled(form.priority) }">
              <option v-for="(l, v) in PRIORITY_LABEL" :key="v" :value="v">{{ l }}</option>
            </select>

            <label for="fProj">项目</label>
            <input v-if="synced && memo?.project_remote" id="fProj" class="field" :value="memo.project_name ?? ''" readonly :title="`以${src}为准，只读`" />
            <div v-else :class="{ filled: filled(form.project_id) }">
              <DictSelect id="fProj" v-model="form.project_id" kind="project" placeholder="可不填，可搜索" />
            </div>
            <span class="span2" />

            <template v-if="form.type === 'requirement'">
              <label for="fWho">提出人</label>
              <div :class="{ filled: filled(form.person_id) }">
                <DictSelect id="fWho" v-model="form.person_id" kind="person" placeholder="可搜索名称或别名" />
              </div>
              <label for="fCh">渠道</label>
              <input id="fCh" v-model="form.source_channel" class="field" :class="{ filled: filled(form.source_channel) }" list="channels" />
              <datalist id="channels"><option v-for="c in CHANNELS" :key="c" :value="c" /></datalist>
            </template>

            <label for="fDue">截止时间</label>
            <input
              id="fDue"
              v-model="form.due_date"
              class="field"
              :class="{ filled: filled(form.due_date) }"
              :type="!synced && (form.due_date || dueFocus) ? 'date' : 'text'"
              :placeholder="synced ? '无' : '可不填'"
              :readonly="synced"
              :title="synced ? `以${src}为准，只读` : undefined"
              @focus="dueFocus = true"
              @blur="dueFocus = false"
            />
            <span class="due-act">
              <button v-if="form.due_date && !synced" type="button" class="link" @click="form.due_date = null">清除</button>
            </span>

            <label>标签</label>
            <div class="tagbox full">
              <span v-for="(t, k) in tags" :key="t" class="tg">
                {{ t }}<button type="button" :aria-label="'移除 ' + t" @click="tags.splice(k, 1)">×</button>
              </span>
              <input
                v-model="tagInput"
                list="tagOptions"
                placeholder="回车添加"
                aria-label="添加标签"
                @keydown.enter.prevent="addTag"
                @keydown.backspace="onTagBackspace"
              />
              <datalist id="tagOptions"><option v-for="t in tagOptions" :key="t" :value="t" /></datalist>
            </div>

            <!-- §15：工作目录与 Claude 会话相互独立（都即时生效，不经过“保存”）；新建时保存后才能设置 -->
            <template v-if="memo">
              <label>工作目录</label>
              <WorkDirField class="full" :memo="memo" />
              <label>Claude</label>
              <ClaudeLink v-if="claude.status?.claude_path" class="full" :memo="memo" />
              <p v-else class="full cl-hint">{{ claude.status ? "未检测到 Claude Code（%USERPROFILE%\\.local\\bin\\claude.exe 或 PATH），安装后可关联会话" : "正在检测 Claude Code…" }}</p>
            </template>

            <div class="content-label">
              <label for="fBody">内容</label>
              <button
                class="refine"
                type="button"
                :disabled="synced || !ai.configured || !refineSource || refine.busy"
                :title="synced ? '同步条目的内容只读，补充请写在本地备注' : ai.configured ? '整理成 背景 / 目标 / 需求描述 / 验收标准' : 'AI 未配置'"
                @click="openRefine"
              >
                ✨ AI 整理
              </button>
              <button v-if="!ai.configured" type="button" class="link" @click="emit('settings')">去设置</button>
            </div>
            <textarea id="fBody" v-model="form.content" class="field full" :class="{ filled: filled(form.content) }" :readonly="synced" :title="synced ? `以${src}为准，只读` : undefined" />

            <template v-if="synced">
              <label for="fLocal">本地备注</label>
              <textarea id="fLocal" v-model="localNote" class="field full note" placeholder="自己的补充写这里，同步不会覆盖" />
            </template>
          </div>
        </div>
        <footer>
          <span class="left">{{ meta }}</span>
          <button v-if="memo" class="btn danger" @click="remove">删除</button>
          <button v-if="pushable" class="btn" title="在禅道中建任务，这条备忘随之转为禅道任务" @click="push">同步到禅道…</button>
          <button class="btn" @click="close">取消</button>
          <button class="btn primary" :disabled="saving" @click="save">保存</button>
        </footer>
      </div>

      <Transition name="mask">
        <div v-if="refine.open" class="mask top" role="dialog" aria-modal="true" aria-labelledby="rTitle" @mousedown.self="refine.open = false">
          <div class="dlg wide">
            <header>
              <h2 id="rTitle">AI 整理预览</h2>
              <span class="ai-note">替换后仍需点“保存”才会入库</span>
              <button class="x" aria-label="关闭" @click="refine.open = false">✕</button>
            </header>
            <div class="bd">
              <div class="cmp">
                <div><h4>原内容</h4><pre>{{ refine.old || "（空）" }}</pre></div>
                <div class="new">
                  <h4>整理后</h4>
                  <pre><span v-if="refine.busy" class="ai-pending">✨ AI 整理中…</span><template v-else><template v-for="(p, k) in refineParts" :key="k"><b v-if="p.h">{{ p.t }}</b><template v-else>{{ p.t }}</template></template></template></pre>
                </div>
              </div>
            </div>
            <footer>
              <button class="btn" @click="refine.open = false">取消</button>
              <button class="btn primary" :disabled="refine.busy || !refine.text" @click="applyRefine">替换</button>
            </footer>
          </div>
        </div>
      </Transition>
    </div>
  </Transition>
</template>

<style scoped>
.mask { position: fixed; inset: 0; z-index: 1000; background: var(--scrim); backdrop-filter: blur(6px); display: grid; place-items: center; }
.dlg { width: 600px; max-width: calc(100vw - 32px); max-height: calc(100vh - 48px); display: flex; flex-direction: column; border-radius: var(--r-lg);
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

.form { display: grid; grid-template-columns: 72px 1fr 60px 1fr; gap: 12px 14px; align-items: center; }
.form > label { font-size: 13px; color: var(--ink-2); }
.form label i { color: var(--red); font-style: normal; margin-left: 2px; }
.form .full { grid-column: 2 / -1; }
.form .span2 { grid-column: 3 / -1; }
.err { grid-column: 2 / -1; margin-top: -8px; font-size: 12px; color: var(--red); }
.radios { display: flex; gap: 18px; font-size: 13.5px; }
.radios label { display: flex; gap: 6px; align-items: center; cursor: pointer; }
.radios input { accent-color: var(--accent); }
.due-act { grid-column: 3 / -1; }
.link { font-size: 12px; color: var(--accent); }
.link:hover { text-decoration: underline; }
.tagbox { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; min-height: 34px; border: 1px solid rgba(var(--c-ink), 0.14); border-radius: var(--r-sm); background: var(--field); padding: 3px 6px; }
.tagbox:focus-within { border-color: var(--accent); box-shadow: 0 0 0 3px rgba(var(--c-accent), 0.14); }
.tg { font-size: 12px; background: var(--accent-soft); color: var(--accent); padding: 2px 2px 2px 9px; border-radius: 6px; display: flex; align-items: center; gap: 2px; }
.tg button { color: inherit; width: 18px; height: 18px; border-radius: 4px; }
.tg button:hover { background: rgba(var(--c-accent), 0.15); }
.tagbox input { border: 0; outline: none; background: none; flex: 1; min-width: 100px; font-size: 12.5px; }
.content-label { align-self: start; padding-top: 4px; display: flex; flex-direction: column; gap: 6px; align-items: flex-start; font-size: 13px; color: var(--ink-2); }
.refine { font-size: 12px; color: var(--accent); border: 1px solid rgba(var(--c-accent), 0.3); border-radius: var(--r-pill); padding: 2px 8px; white-space: nowrap; background: var(--field); }
.refine:hover:not(:disabled) { background: var(--accent-soft); }
.refine:disabled { opacity: 0.45; }
.content-label .link { font-size: 12px; }
.ai-note { font-size: 12px; color: var(--accent); background: var(--accent-soft); padding: 2px 10px; border-radius: var(--r-pill);
  max-width: 340px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.field.filled { background: linear-gradient(0deg, rgba(var(--c-lilac), 0.07), rgba(var(--c-lilac), 0.07)), var(--field); }
.mask.top { z-index: 1010; }
/* 第 5 步：同步条目提示条与只读字段 */
.synced { display: flex; align-items: flex-start; gap: 8px; margin: 0 0 12px; padding: 8px 12px; border-radius: var(--r-sm); background: rgba(var(--c-ink), 0.04); font-size: 12.5px; color: var(--ink-2); }
.synced .src { margin-top: 1px; }
.sync-err { display: block; margin-top: 2px; color: var(--amber); overflow-wrap: anywhere; }
.field[readonly] { background: rgba(var(--c-ink), 0.035); color: var(--ink-2); cursor: default; border-style: dashed; }
.field[readonly]:hover { border-color: rgba(var(--c-ink), 0.14); }
.field[readonly]:focus { border-color: rgba(var(--c-ink), 0.2); box-shadow: none; }
textarea.note { height: 64px; }
.cl-hint { font-size: 12.5px; color: var(--ink-3); }
.dlg.wide { width: 760px; }
.cmp { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }
.cmp h4 { font-size: 12.5px; font-weight: 600; color: var(--ink-2); margin-bottom: 6px; }
.cmp pre { font: 13px/1.7 var(--font); white-space: pre-wrap; padding: 12px 14px; border-radius: var(--r-md); background: rgba(var(--c-ink), 0.04); height: 340px; overflow: auto; }
.cmp .new pre { background: linear-gradient(0deg, rgba(var(--c-lilac), 0.09), rgba(var(--c-lilac), 0.09)), var(--field); border: 1px solid rgba(var(--c-accent), 0.2); }
.cmp pre b { color: var(--accent); font-weight: 600; }
</style>
