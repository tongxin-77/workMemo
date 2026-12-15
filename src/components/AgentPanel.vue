<script setup lang="ts">
import { nextTick, reactive, ref, watch } from "vue";
import { ElMessage } from "element-plus";
import WindowCaps from "./WindowCaps.vue";
import { agentConfirm, agentReset, agentSend, ai, type AgentCard, type AgentMsg, type AgentView } from "../api";

// 3.6 Agent 对话面板（设计文档 10.1a）：右侧停靠、无遮罩；会话在 Rust 内存中，面板只显示最近一次返回的视图
const props = defineProps<{ modelValue: boolean }>();
const emit = defineEmits<{ "update:modelValue": [boolean]; settings: [] }>();

const messages = ref<AgentMsg[]>([]);
const text = ref("");
const busy = ref(false);
const input = ref<HTMLTextAreaElement>();
const scroller = ref<HTMLElement>();

const EXAMPLES = ["明天要做什么", "把张三的需求都标成进行中", "本周到期的还有哪些没做完"];
const OP_LABEL: Record<string, string> = { create: "新增", update: "修改", status: "改状态", delete: "删除", dict: "清单" };
const STATE_LABEL: Record<AgentCard["state"], string> = { pending: "待确认操作", done: "已执行", cancelled: "已取消", failed: "未执行" };

const close = () => emit("update:modelValue", false);

function scrollDown() {
  nextTick(() => scroller.value?.scrollTo({ top: scroller.value.scrollHeight }));
}

function apply(v: AgentView) {
  messages.value = v.messages;
  scrollDown();
}

watch(
  () => props.modelValue,
  (open) => open && nextTick(() => input.value?.focus()),
);

async function send(t = text.value) {
  const msg = t.trim();
  if (!msg || busy.value) return;
  busy.value = true;
  const before = messages.value;
  // 先显示自己的消息；待确认卡片在 Rust 端会被视为取消
  messages.value = [
    ...before.map((m) => (m.card?.state === "pending" ? { ...m, card: { ...m.card, state: "cancelled" as const } } : m)),
    { role: "user", text: msg },
  ];
  text.value = "";
  scrollDown();
  try {
    apply(await agentSend(msg));
  } catch (e) {
    messages.value = before;
    text.value = msg;
    ElMessage.error(String(e));
  } finally {
    busy.value = false;
    nextTick(() => input.value?.focus());
  }
}

// 第 5 步：卡片中“同步的禅道任务 → 已完成”的行填本次消耗工时（默认 0），memo_id → 小时
const hours = reactive<Record<string, number>>({});
const hoursOf = (id?: number) => hours[String(id)] ?? 0;

async function decide(card: AgentCard, approve: boolean) {
  if (busy.value) return;
  const need = card.items.filter((it) => it.needs_hours && it.memo_id != null);
  const h: Record<string, number> = {};
  for (const it of need) {
    const v = Number(hoursOf(it.memo_id));
    if (approve && (!Number.isFinite(v) || v < 0 || v > 1000)) return ElMessage.warning("工时需为 0~1000 的数字");
    h[String(it.memo_id)] = v;
  }
  busy.value = true;
  card.state = approve ? "done" : "cancelled"; // 乐观显示，以返回的视图为准
  try {
    apply(await agentConfirm(card.action_id, approve, need.length ? h : undefined));
  } catch (e) {
    card.state = "pending";
    ElMessage.error(String(e));
  } finally {
    busy.value = false;
  }
}

async function clear() {
  try {
    await agentReset();
    messages.value = [];
    text.value = "";
    input.value?.focus();
  } catch (e) {
    ElMessage.error(String(e));
  }
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === "Escape") {
    e.stopPropagation();
    return close();
  }
  if (e.key === "Enter" && !e.shiftKey && !e.isComposing && e.keyCode !== 229 && e.target === input.value) {
    e.preventDefault();
    send();
  }
}
</script>

<template>
  <aside v-show="modelValue" class="agent" aria-label="助手" @keydown="onKeydown">
    <WindowCaps />
    <header data-tauri-drag-region>
      <h2 data-tauri-drag-region>助手</h2>
      <button v-if="ai.configured && messages.length" class="btn ghost sm" :disabled="busy" @click="clear">清空</button>
      <button class="x" aria-label="关闭助手（Esc）" title="关闭（Esc）" @click="close">✕</button>
    </header>

    <div v-if="!ai.configured" class="noai">
      <p>AI 未配置，助手不可用。</p>
      <button class="btn primary" @click="emit('settings')">去设置</button>
    </div>

    <template v-else>
      <div ref="scroller" class="log" aria-live="polite">
        <div v-if="!messages.length" class="empty">
          <p>用一句话查询或整理备忘。改动会先列成确认卡，你点“确认执行”后才写入。</p>
          <button v-for="e in EXAMPLES" :key="e" class="eg" :disabled="busy" @click="send(e)">{{ e }}</button>
        </div>

        <template v-for="(m, i) in messages" :key="i">
          <p v-if="m.role === 'user'" class="me">{{ m.text }}</p>
          <p v-else-if="m.role === 'assistant'" class="bot">{{ m.text }}</p>
          <p v-else-if="m.role === 'notice'" class="notice">{{ m.text }}</p>

          <section v-else-if="m.card" class="card" :class="m.card.state">
            <h3>
              {{ STATE_LABEL[m.card.state] }}<span>{{ m.card.items.length }} 项</span>
            </h3>
            <ul>
              <li v-for="(it, k) in m.card.items" :key="k" :class="{ del: it.op === 'delete' }">
                <div class="head">
                  <span class="op" :class="it.op">{{ OP_LABEL[it.op] ?? it.op }}</span>
                  <span class="tt">{{ it.title }}</span>
                </div>
                <div v-for="c in it.changes" :key="c.field" class="chg">
                  <span class="f">{{ c.field }}</span>
                  <template v-if="it.op === 'create'">
                    <b>{{ c.after }}</b>
                  </template>
                  <template v-else>
                    <s v-if="c.before">{{ c.before }}</s><i v-else>空</i>
                    <span class="arr" aria-label="改为">→</span>
                    <b v-if="c.after">{{ c.after }}</b><i v-else>空</i>
                  </template>
                  <em v-if="c.is_new" class="new" title="清单中没有，确认后新建">新建</em>
                </div>
                <label v-if="it.needs_hours" class="hrs">
                  <span class="src zt">禅道</span>本次消耗工时
                  <input
                    class="field"
                    type="number"
                    min="0"
                    max="1000"
                    step="0.5"
                    :value="hoursOf(it.memo_id)"
                    :disabled="m.card.state !== 'pending' || busy"
                    aria-label="本次消耗工时（小时）"
                    @input="hours[String(it.memo_id)] = Number(($event.target as HTMLInputElement).value)"
                  />
                  小时
                </label>
              </li>
            </ul>
            <p v-if="m.card.error" class="err">{{ m.card.error }}</p>
            <footer v-if="m.card.state === 'pending'">
              <button class="btn sm" :disabled="busy" @click="decide(m.card, false)">取消</button>
              <button class="btn primary sm" :class="{ danger: m.card.items.some((x) => x.op === 'delete') }" :disabled="busy" @click="decide(m.card, true)">
                确认执行
              </button>
            </footer>
          </section>
        </template>

        <p v-if="busy" class="bot thinking">思考中<span>…</span></p>
      </div>

      <form class="compose" @submit.prevent="send()">
        <textarea
          ref="input"
          v-model="text"
          rows="2"
          maxlength="2000"
          placeholder="输入，Enter 发送，Shift+Enter 换行"
          aria-label="给助手的消息"
        />
        <button class="send" :disabled="busy || !text.trim()" aria-label="发送">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M4 12l16-8-6 16-2.5-6.5z" /><path d="M11.5 13.5L20 4" /></svg>
        </button>
      </form>
    </template>
  </aside>
</template>

<style scoped>
/* 与主面板同一块玻璃：右侧停靠，窗口按钮随之移到这里的右上角 */
.agent { position: relative; z-index: 1; margin: 12px 12px 12px 0; min-height: 0; display: flex; flex-direction: column; border-radius: var(--r-lg);
  background: var(--glass); backdrop-filter: blur(30px) saturate(140%); border: 1px solid rgba(var(--c-edge), 0.7); }
header { display: flex; align-items: center; gap: 6px; min-height: 36px; padding: 16px 132px 12px 20px; border-bottom: 1px solid var(--line); }
h2 { font: 600 16px var(--font-d); margin-right: auto; }
.x { width: 28px; height: 28px; border-radius: 8px; color: var(--ink-3); flex: none; }
.x:hover { background: rgba(var(--c-ink), 0.06); color: var(--ink); }

.noai { flex: 1; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 12px; color: var(--ink-2); font-size: 13.5px; padding: 24px; }

.log { flex: 1; min-height: 0; overflow: auto; padding: 16px 16px 8px 20px; display: flex; flex-direction: column; gap: 10px; }
.log > * { flex-shrink: 0; }
.empty { margin: auto 0; display: flex; flex-direction: column; align-items: flex-start; gap: 8px; }
.empty p { font-size: 13px; color: var(--ink-3); margin-bottom: 4px; max-width: 30em; }
.eg { font-size: 13px; color: var(--accent); padding: 5px 12px; border-radius: var(--r-pill); background: rgba(var(--c-hi), 0.7); border: 1px solid rgba(var(--c-accent), 0.22); }
.eg:hover:not(:disabled) { background: var(--accent-soft); }

.me, .bot { white-space: pre-wrap; overflow-wrap: anywhere; font-size: 13.5px; line-height: 1.6; max-width: 92%; }
.me { align-self: flex-end; padding: 7px 12px; border-radius: 14px 14px 4px 14px; background: var(--accent); color: var(--on-accent); }
.bot { align-self: flex-start; color: var(--ink); padding: 2px 0; }
.notice { align-self: center; font-size: 12px; color: var(--amber); background: var(--amber-bg); padding: 2px 10px; border-radius: var(--r-pill); }
.thinking { color: var(--ink-3); }
.thinking span { display: inline-block; animation: blink 1.2s steps(4, end) infinite; overflow: hidden; vertical-align: bottom; width: 1em; }
@keyframes blink { from { width: 0; } to { width: 1em; } }

/* 确认卡：前值划掉、后值加粗；删除行标红 */
.card { border-radius: var(--r-md); background: rgba(var(--c-hi), 0.85); border: 1px solid rgba(var(--c-accent), 0.28); box-shadow: inset 3px 0 0 var(--accent), 0 8px 24px -12px rgba(var(--c-shadow), 0.3); overflow: hidden; }
.card h3 { display: flex; align-items: baseline; gap: 8px; font: 600 13.5px var(--font-d); padding: 10px 14px 6px 16px; color: var(--accent); }
.card h3 span { font: 400 12px var(--font); color: var(--ink-3); }
.card ul { list-style: none; padding: 0 14px 4px 16px; max-height: 320px; overflow: auto; }
.card li { padding: 7px 0; border-top: 1px solid var(--line); font-size: 13px; }
.head { display: flex; align-items: center; gap: 8px; min-width: 0; }
.op { flex: none; font-size: 11.5px; line-height: 18px; padding: 0 6px; border-radius: 5px; background: var(--accent-soft); color: var(--accent); font-weight: 600; }
.op.create { background: var(--green-bg); color: var(--green); }
.op.dict { background: rgba(var(--c-lilac), 0.16); color: var(--req); }
.tt { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 600; color: var(--ink); }
.chg { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px 6px; padding: 3px 0 0 2px; font-size: 12.5px; color: var(--ink-2); }
.chg .f { color: var(--ink-3); min-width: 3em; }
.chg s { color: var(--ink-3); text-decoration-color: rgba(var(--c-ink), 0.4); }
.chg b { color: var(--ink); font-weight: 600; }
.chg i { font-style: normal; color: var(--ink-3); }
.arr { color: var(--accent); }
.new { font-style: normal; font-size: 11px; line-height: 16px; padding: 0 5px; border-radius: 4px; background: var(--amber-bg); color: var(--amber); font-weight: 600; }
li.del .op { background: var(--red-bg); color: var(--red); }
li.del .tt { color: var(--red); text-decoration: line-through; text-decoration-color: rgba(184, 54, 79, 0.45); }
.hrs { display: flex; align-items: center; gap: 6px; margin-top: 6px; font-size: 12.5px; color: var(--ink-2); }
.hrs .field { width: 64px; height: 26px; padding: 0 6px; text-align: center; font-size: 12.5px; font-variant-numeric: tabular-nums; }
.err { margin: 0 14px 8px 16px; font-size: 12.5px; color: var(--red); }
.card footer { display: flex; justify-content: flex-end; gap: 8px; padding: 8px 14px 12px; border-top: 1px solid var(--line); }
.btn.primary.danger { background: var(--red); color: var(--on-accent); }
.btn.primary.danger:hover:not(:disabled) { background: var(--red); filter: brightness(0.92); }
/* 已执行 / 已取消 / 未执行：只读，弱化 */
.card:not(.pending) { box-shadow: inset 3px 0 0 rgba(var(--c-ink), 0.18); border-color: var(--line-2); }
.card.done { box-shadow: inset 3px 0 0 var(--green); }
.card.done h3 { color: var(--green); }
.card.cancelled h3, .card.failed h3 { color: var(--ink-3); }
.card.failed { box-shadow: inset 3px 0 0 var(--red); }
.card.cancelled ul { opacity: 0.6; }

@media (max-width: 1099px) {
  .agent { position: absolute; top: 0; right: 0; bottom: 0; width: 380px; z-index: 5; background: rgba(var(--c-sheet), 0.95); box-shadow: -20px 0 60px rgba(var(--c-shadow), 0.25); }
}
.compose { display: flex; align-items: flex-end; gap: 8px; margin: 8px 12px 12px; padding: 6px 6px 6px 12px; border-radius: var(--r-md); background: var(--field); border: 1px solid rgba(var(--c-ink), 0.14); }
.compose:focus-within { border-color: var(--accent); box-shadow: 0 0 0 3px rgba(var(--c-accent), 0.14); }
.compose textarea { flex: 1; min-width: 0; border: 0; outline: none; resize: none; background: none; font-size: 13.5px; line-height: 1.55; padding: 4px 0; max-height: 120px; }
.compose textarea::placeholder { color: var(--ink-3); }
.send { width: 32px; height: 32px; flex: none; border-radius: 9px; display: grid; place-items: center; background: var(--accent); color: var(--on-accent); }
.send:disabled { opacity: 0.4; }
.send svg { width: 16px; height: 16px; }
</style>
