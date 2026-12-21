<script setup lang="ts">
import { computed, onBeforeUnmount, watch } from "vue";
import { PRIORITY_LABEL, SOURCE_LABEL, STATUS_LABEL, TYPE_LABEL, zentao, type Memo, type MemoStatus } from "../api";
import { dueBadge, tagList } from "../utils/due";
import { memoIds, srcBadge } from "../utils/sync";
import { openExternal } from "../utils/hours";
import { memoActions } from "../utils/actions";
import { askNewSession, claude, openClaude, openFolder } from "../utils/claudeState";
import { askPush } from "../utils/pushState";
import IdChip from "./IdChip.vue";
import MdView from "./MdView.vue";
import SyncWarn from "./SyncWarn.vue";

// 查看详情（右侧抽屉，只读）：点行 / 卡片打开；编辑走原编辑弹窗（叠在抽屉上，保存后这里随列表刷新）
const props = defineProps<{ memo: Memo | null }>();
const emit = defineEmits<{ close: []; edit: [Memo]; status: [Memo, MemoStatus]; delete: [Memo]; retry: [Memo]; archive: [Memo, boolean] }>();

const STATUSES: MemoStatus[] = ["todo", "doing", "done", "shelved"];
const acts = computed(() => props.memo && memoActions(props.memo, { zentaoReady: zentao.ready, hasClaude: !!claude.status?.claude_path }));
const t = (s: string | null) => (s ? s.slice(0, 16).replace("T", " ") : "");

// Esc 关闭；上面还有弹窗、确认框或菜单时让给它们
function onKey(e: KeyboardEvent) {
  if (e.key !== "Escape") return;
  if (document.querySelector('[aria-modal="true"]:not(.dt), .el-message-box, .cc-menu')) return;
  emit("close");
}
watch(
  () => !!props.memo,
  (open) => (open ? window.addEventListener("keydown", onKey) : window.removeEventListener("keydown", onKey)),
);
onBeforeUnmount(() => window.removeEventListener("keydown", onKey));
</script>

<template>
  <Transition name="drawer">
    <div v-if="memo && acts" class="dt" role="dialog" aria-modal="true" aria-labelledby="dtTitle" @mousedown.self="emit('close')">
      <article class="sheet">
        <header>
          <button v-if="srcBadge(memo)" class="src" :class="srcBadge(memo)!.cls" :title="srcBadge(memo)!.tip" @click="openExternal(memo.external_url)">{{ SOURCE_LABEL[memo.source] }}</button>
          <span class="ids">
            <IdChip v-for="d in memoIds(memo)" :key="d.label" :label="d.label" :text="d.text" :tip="`点击复制${d.label} ${d.text}`" />
          </span>
          <button class="x" aria-label="关闭" title="关闭（Esc）" @click="emit('close')">✕</button>
        </header>

        <div class="bd">
          <h2 id="dtTitle" :class="{ done: memo.status === 'done' }">
            <span class="pri" :class="memo.priority" />{{ memo.title }}<SyncWarn :memo="memo" @retry="emit('retry', memo)" />
          </h2>

          <div class="seg" role="radiogroup" aria-label="状态">
            <button
              v-for="s in STATUSES"
              :key="s"
              type="button"
              role="radio"
              :class="'s-' + s"
              :aria-checked="memo.status === s"
              @click="memo.status !== s && emit('status', memo, s)"
            >
              {{ STATUS_LABEL[s] }}
            </button>
          </div>

          <dl class="kv">
            <dt>类型</dt>
            <dd><span class="chip" :class="{ req: memo.type === 'requirement' }">{{ TYPE_LABEL[memo.type] }}</span></dd>
            <dt>优先级</dt>
            <dd>{{ PRIORITY_LABEL[memo.priority] }}</dd>
            <dt>截止</dt>
            <dd><span class="due" :class="dueBadge(memo).cls" :title="dueBadge(memo).tip">{{ memo.due_date ?? "无" }}</span></dd>
            <dt>项目</dt>
            <dd>
              <span v-if="memo.project_name" class="proj" :class="{ off: !memo.project_active }">{{ memo.project_name }}</span>
              <span v-else class="none">无</span>
            </dd>
            <template v-if="memo.type === 'requirement'">
              <dt>提出人</dt>
              <dd>{{ memo.person_name ?? "—" }}<span v-if="memo.source_channel" class="sub"> · {{ memo.source_channel }}</span></dd>
            </template>
            <dt>标签</dt>
            <dd>
              <span v-for="g in tagList(memo)" :key="g" class="tag">#{{ g }}</span>
              <span v-if="!tagList(memo).length" class="none">无</span>
            </dd>
            <template v-if="memo.work_dir">
              <dt>工作目录</dt>
              <dd class="mono" :title="memo.work_dir">{{ memo.work_dir }}</dd>
            </template>
            <template v-if="memo.claude_session_id">
              <dt>Claude</dt>
              <dd class="mono" :title="memo.claude_session_id">{{ memo.claude_session_id }}</dd>
            </template>
          </dl>

          <section>
            <h3>内容</h3>
            <MdView :src="memo.content" empty="没有内容" />
          </section>
          <section class="note">
            <h3>备注<span v-if="memo.source !== 'local'" class="sub">仅本地，同步不覆盖</span></h3>
            <MdView :src="memo.local_note" :att-dir="String(memo.id)" empty="没有备注，点“编辑”添加" />
          </section>

          <p class="times">
            创建 {{ t(memo.created_at) }}<template v-if="memo.updated_at !== memo.created_at"> · 更新 {{ t(memo.updated_at) }}</template><template v-if="memo.completed_at"> · 完成 {{ t(memo.completed_at) }}</template><template v-if="memo.archived_at"> · 归档 {{ t(memo.archived_at) }}</template>
          </p>
        </div>

        <footer>
          <button class="btn danger" @click="emit('delete', memo)">删除</button>
          <span class="sp" />
          <button v-if="memo.archived_at" class="btn ghost" @click="emit('archive', memo, false)">取消归档</button>
          <button v-else-if="memo.status === 'done' || memo.status === 'shelved'" class="btn ghost" @click="emit('archive', memo, true)">归档</button>
          <button v-if="acts.folder" class="btn ghost" @click="openFolder(memo)">打开文件夹</button>
          <button v-if="acts.claude === 'open'" class="btn ghost" @click="openClaude(memo)">打开会话</button>
          <button v-else-if="acts.claude === 'new'" class="btn ghost" @click="askNewSession(memo)">新开会话</button>
          <button v-if="acts.push" class="btn ghost" @click="askPush(memo)">同步到禅道…</button>
          <button class="btn primary" @click="emit('edit', memo)">编辑</button>
        </footer>
      </article>
    </div>
  </Transition>
</template>

<style scoped>
.dt { position: fixed; inset: 0; z-index: 990; background: var(--scrim-soft); }
.sheet { position: absolute; top: 0; right: 0; bottom: 0; width: 560px; max-width: 100vw; display: flex; flex-direction: column; background: rgba(var(--c-sheet), 0.95);
  backdrop-filter: blur(40px); border-left: 1px solid rgba(var(--c-edge), 0.9); box-shadow: -20px 0 60px rgba(var(--c-shadow), 0.2); }
.drawer-enter-active, .drawer-leave-active { transition: opacity 0.2s; }
.drawer-enter-active .sheet, .drawer-leave-active .sheet { transition: transform 0.24s var(--ease); }
.drawer-enter-from, .drawer-leave-to { opacity: 0; }
.drawer-enter-from .sheet, .drawer-leave-to .sheet { transform: translateX(24px); }

header { display: flex; align-items: center; gap: 8px; padding: 16px 20px 0 28px; min-height: 46px; }
.ids { display: flex; flex-wrap: wrap; gap: 6px; min-width: 0; }
.x { margin-left: auto; width: 30px; height: 30px; border-radius: 8px; color: var(--ink-3); flex: none; }
.x:hover { background: rgba(var(--c-ink), 0.06); color: var(--ink); }

.bd { flex: 1; overflow: auto; padding: 10px 28px 20px; scrollbar-width: thin; scrollbar-color: rgba(var(--c-accent), 0.25) transparent; }
h2 { position: relative; font: 600 20px/1.4 var(--font-d); color: var(--ink); overflow-wrap: anywhere; padding-left: 14px; }
h2 .pri { position: absolute; left: 0; top: 6px; height: 18px; }
h2.done { color: var(--ink-3); text-decoration: line-through; text-decoration-color: rgba(var(--c-ink), 0.3); }
h2 :deep(.warn) { margin-left: 8px; font-size: 15px; vertical-align: 2px; }

/* 状态：四段直接切换，即当前所处的阶段 */
.seg { display: grid; grid-template-columns: repeat(4, 1fr); gap: 3px; margin: 16px 0 18px; padding: 3px; border-radius: var(--r-pill); background: rgba(var(--c-ink), 0.05); }
.seg button { height: 28px; border-radius: var(--r-pill); font-size: 12.5px; color: var(--ink-2); transition: background 0.15s, color 0.15s; }
.seg button:hover { color: var(--ink); background: rgba(var(--c-hi), 0.7); }
.seg button[aria-checked="true"] { background: var(--seg-on); color: var(--accent); font-weight: 600; box-shadow: 0 1px 3px rgba(var(--c-shadow), 0.18); cursor: default; }
.seg .s-done[aria-checked="true"] { color: var(--green); }
.seg .s-shelved[aria-checked="true"] { color: var(--ink-3); }
.seg button:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }

.kv { display: grid; grid-template-columns: 64px 1fr; gap: 9px 12px; align-items: center; font-size: 13px; padding-bottom: 18px; border-bottom: 1px solid var(--line); }
.kv dt { color: var(--ink-3); font-size: 12.5px; }
.kv dd { color: var(--ink); min-width: 0; display: flex; flex-wrap: wrap; gap: 4px 10px; align-items: center; }
.kv .none { color: var(--ink-3); }
.kv .sub { color: var(--ink-3); }
.kv .tag { color: var(--ink-2); }
.kv .mono { display: block; font: 12px/1.5 "Cascadia Mono", Consolas, monospace; color: var(--ink-2); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }

section { padding-top: 18px; }
h3 { display: flex; align-items: baseline; gap: 8px; font: 600 13px var(--font-d); color: var(--ink-2); margin-bottom: 8px; }
h3 .sub { font-weight: 400; font-size: 11.5px; color: var(--ink-3); }
.note { margin-top: 18px; padding: 14px 16px; border-radius: var(--r-md); background: rgba(var(--c-lilac), 0.08); border: 1px solid rgba(var(--c-lilac), 0.18); }
.times { margin-top: 18px; font-size: 12px; color: var(--ink-3); font-variant-numeric: tabular-nums; }

footer { display: flex; align-items: center; gap: 6px; padding: 12px 20px 18px; border-top: 1px solid var(--line); }
footer .sp { flex: 1; }
</style>
