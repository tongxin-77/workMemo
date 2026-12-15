<script setup lang="ts">
import { computed, ref } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { answerAiQuestion, loadDict, TYPE_LABEL, type AiQuestion, type Memo, type MemoType } from "../api";
import { md, weekday } from "../utils/due";

/**
 * A5 待确认问题（设计文档 10.1）：行 / 卡片上是“? 待确认 N”按钮 + 气泡；inline 时直接列出（编辑弹窗顶部）。
 * hide：编辑弹窗里用户已改过的字段，其问题先隐藏（保存时 update_memo 会删除）
 */
const props = defineProps<{ memo: Memo; inline?: boolean; hide?: string[] }>();
const emit = defineEmits<{ answered: [Memo] }>();

const busy = ref(false);
const open = ref(false);
const list = computed(() => props.memo.ai_questions.filter((q) => !props.hide?.includes(q.field)));

function label(q: AiQuestion, v: string) {
  if (q.field === "due_date") return `${md(v)} ${weekday(v)}`;
  if (q.field === "type") return TYPE_LABEL[v as MemoType] ?? v;
  return v;
}

async function answer(q: AiQuestion, value: string | null) {
  if (busy.value) return;
  busy.value = true;
  try {
    const m = await answerAiQuestion(props.memo.id, q.field, value);
    if (value && (q.field === "project" || q.field === "person")) await loadDict();
    if (!m.ai_questions.length) open.value = false;
    emit("answered", m);
  } catch (e) {
    ElMessage.error(String(e));
  } finally {
    busy.value = false;
  }
}

async function createNew(q: AiQuestion) {
  const what = q.field === "project" ? "项目" : "人员";
  let name: string;
  try {
    ({ value: name } = await ElMessageBox.prompt(`加入${what}清单并填入这条备忘`, `新建${what}`, {
      inputValue: q.mention,
      inputPlaceholder: `${what}名称`,
      confirmButtonText: "加入并填入",
      cancelButtonText: "取消",
      inputValidator: (v) => !!v?.trim() || "请填写名称",
    }));
  } catch {
    return;
  }
  await answer(q, name.trim());
}
</script>

<template>
  <div v-if="inline && list.length" class="aiq-list inline">
    <div class="aiq-head"><i class="qmark" aria-hidden="true">?</i>AI 有 {{ list.length }} 个问题待确认，点选即填入</div>
    <div v-for="q in list" :key="q.field" class="aiq-item">
      <p>{{ q.question }}</p>
      <div class="aiq-opts">
        <button v-for="o in q.options" :key="o" type="button" class="aiq-opt" :disabled="busy" @click="answer(q, o)">{{ label(q, o) }}</button>
        <button v-if="q.allow_new" type="button" class="aiq-opt new" :disabled="busy" @click="createNew(q)">新建…</button>
        <button type="button" class="aiq-skip" :disabled="busy" @click="answer(q, null)">忽略</button>
      </div>
    </div>
  </div>
  <el-popover
    v-else-if="!inline && list.length"
    v-model:visible="open"
    trigger="click"
    placement="bottom-start"
    :width="340"
    :show-arrow="false"
    :offset="6"
    popper-class="aiq-pop"
  >
    <template #reference>
      <button
        type="button"
        class="ask"
        :aria-label="`${list.length} 个问题待确认`"
        @click.stop
        @keydown.enter.stop
        @mousedown.stop
      >
        <i class="qmark" aria-hidden="true">?</i>待确认 {{ list.length }}
      </button>
    </template>
    <div class="aiq-list" @click.stop>
      <div class="aiq-head">待确认</div>
      <div v-for="q in list" :key="q.field" class="aiq-item">
        <p>{{ q.question }}</p>
        <div class="aiq-opts">
          <button v-for="o in q.options" :key="o" type="button" class="aiq-opt" :disabled="busy" @click="answer(q, o)">{{ label(q, o) }}</button>
          <button v-if="q.allow_new" type="button" class="aiq-opt new" :disabled="busy" @click="createNew(q)">新建…</button>
          <button type="button" class="aiq-skip" :disabled="busy" @click="answer(q, null)">忽略</button>
        </div>
      </div>
    </div>
  </el-popover>
</template>

<style>
/* 气泡传送到 body，样式不加 scoped */
.ask { display: inline-flex; align-items: center; gap: 5px; height: 20px; padding: 0 8px 0 3px; border-radius: var(--r-pill); font-size: 12px; font-weight: 600;
  color: var(--amber); background: var(--amber-bg); white-space: nowrap; flex: none; transition: box-shadow 0.15s; }
.ask:hover { box-shadow: inset 0 0 0 1px currentColor; }
.qmark { width: 14px; height: 14px; border-radius: 50%; display: inline-grid; place-items: center; font: 700 10px/1 var(--font); font-style: normal;
  color: #fff; background: var(--amber-dot); flex: none; }
html.dark .qmark { color: #000; }

.el-popover.el-popper.aiq-pop { padding: 0; border-radius: var(--r-md); border: 1px solid rgba(var(--c-edge), 0.9); background: rgba(var(--c-hi), 0.96);
  backdrop-filter: blur(30px); box-shadow: 0 18px 44px -12px rgba(var(--c-shadow), 0.4); color: var(--ink); }
.aiq-list { padding: 12px 14px 4px; }
.aiq-head { display: flex; align-items: center; gap: 6px; font: 600 13px var(--font-d); color: var(--ink-2); margin-bottom: 4px; }
.aiq-item { padding: 8px 0 10px; }
.aiq-item + .aiq-item { border-top: 1px solid var(--line); }
.aiq-item p { font-size: 13.5px; color: var(--ink); margin-bottom: 8px; line-height: 1.45; }
.aiq-opts { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }
.aiq-opt { height: 26px; padding: 0 11px; border-radius: var(--r-pill); font-size: 12.5px; color: var(--accent); background: var(--accent-soft);
  border: 1px solid rgba(var(--c-accent), 0.22); transition: background 0.15s, color 0.15s; font-variant-numeric: tabular-nums; }
.aiq-opt:hover:not(:disabled) { background: var(--accent); color: var(--on-accent); }
.aiq-opt.new { background: none; border-style: dashed; }
.aiq-opt.new:hover:not(:disabled) { background: var(--accent-soft); color: var(--accent); }
.aiq-skip { margin-left: auto; font-size: 12px; color: var(--ink-3); padding: 0 4px; height: 26px; }
.aiq-skip:hover:not(:disabled) { color: var(--ink); text-decoration: underline; }
.aiq-list button:disabled { opacity: 0.5; }
/* 编辑弹窗顶部 */
.aiq-list.inline { margin: 0 0 14px; padding: 10px 14px 2px; border-radius: var(--r-md); background: var(--amber-bg); border: 1px solid rgba(var(--c-ink), 0.06); }
.aiq-list.inline .aiq-head { color: var(--amber); }
.aiq-list.inline .aiq-item + .aiq-item { border-top-color: rgba(var(--c-ink), 0.08); }
</style>
