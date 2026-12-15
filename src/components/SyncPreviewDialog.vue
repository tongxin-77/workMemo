<script setup lang="ts">
import { computed, nextTick, reactive, ref, watch } from "vue";
import { TYPE_LABEL, type PlanItem, type SyncPreview } from "../api";
import { groupPlan, srcBadge } from "../utils/sync";
import { md } from "../utils/due";

// 第 5 步（13.1）：同步预览。拉取到的变化按 新增 / 更新 / 完成 / 来源已移除 分组，默认全选；确认后只写入勾选的条目
const props = defineProps<{ preview: SyncPreview | null; busy: boolean }>();
const emit = defineEmits<{ confirm: [ids: number[]]; cancel: [] }>();

const picked = reactive(new Set<number>());
const okBtn = ref<HTMLButtonElement>();
const groups = computed(() => groupPlan(props.preview?.items ?? []));

watch(
  () => props.preview,
  (pv) => {
    picked.clear();
    pv?.items.forEach((i) => picked.add(i.id));
    if (pv) nextTick(() => okBtn.value?.focus());
  },
);

const onCount = (items: PlanItem[]) => items.filter((i) => picked.has(i.id)).length;
function toggle(id: number) {
  if (!picked.delete(id)) picked.add(id);
}
function toggleGroup(items: PlanItem[]) {
  const all = onCount(items) === items.length;
  items.forEach((i) => (all ? picked.delete(i.id) : picked.add(i.id)));
}

const wbText = computed(() => {
  const pv = props.preview;
  if (!pv || !(pv.writeback_ok + pv.writeback_failed)) return "";
  return `已先重试待回写：成功 ${pv.writeback_ok} 条${pv.writeback_failed ? `，仍失败 ${pv.writeback_failed} 条` : ""}`;
});

const cancel = () => !props.busy && emit("cancel");
const confirm = () => picked.size && emit("confirm", [...picked]);
function onKey(e: KeyboardEvent) {
  if (e.key === "Escape") {
    e.stopPropagation();
    cancel();
  }
}
const badge = (it: PlanItem) => srcBadge(it);
/** 截止日期与新增条目一样显示为 月-日 */
const shown = (field: string, v: string) => (field === "截止" && /^\d{4}-\d{2}-\d{2}$/.test(v) ? md(v) : v);
</script>

<template>
  <Transition name="mask">
    <div v-if="preview" class="mask" role="dialog" aria-modal="true" aria-labelledby="spTitle" @mousedown.self="cancel" @keydown.capture="onKey">
      <div class="dlg">
        <header>
          <div>
            <h2 id="spTitle">确认同步</h2>
            <p class="sum">
              飞书、禅道有 <b>{{ preview.items.length }}</b> 项变化，已勾选 <b>{{ picked.size }}</b> 项。确认前本地不会改动。
            </p>
          </div>
          <button type="button" class="x" aria-label="关闭" :disabled="busy" @click="cancel">✕</button>
        </header>

        <div class="bd">
          <section v-for="g in groups" :key="g.kind" class="grp" :class="g.kind">
            <label class="gh">
              <input
                type="checkbox"
                :checked="onCount(g.items) === g.items.length"
                :indeterminate="onCount(g.items) > 0 && onCount(g.items) < g.items.length"
                :aria-label="`全选${g.label}`"
                @change="toggleGroup(g.items)"
              />
              <span class="gname">{{ g.label }}</span>
              <span class="gcount">{{ onCount(g.items) }} / {{ g.items.length }}</span>
            </label>
            <ul>
              <li v-for="it in g.items" :key="it.id" :class="{ off: !picked.has(it.id) }">
                <label class="head">
                  <input type="checkbox" :checked="picked.has(it.id)" @change="toggle(it.id)" />
                  <span v-if="badge(it)" class="src" :class="badge(it)!.cls" :title="badge(it)!.tip">{{ badge(it)!.text }}</span>
                  <span class="tt" :title="it.title">{{ it.title }}</span>
                </label>
                <div v-if="it.kind === 'create'" class="fields">
                  <span title="由 AI 判定，确认后可在编辑弹窗中修改"><i>类型</i><b>{{ it.type ? TYPE_LABEL[it.type] : "工作事项" }}</b></span>
                  <span>
                    <i>项目</i><b>{{ it.project ?? "无" }}</b>
                    <em v-if="it.project_new" class="new" title="清单中没有，确认后新建">新建</em>
                  </span>
                  <span><i>截止</i><b>{{ it.due ? md(it.due) : "无" }}</b></span>
                </div>
                <div v-for="c in it.changes" :key="c.field" class="chg">
                  <span class="f">{{ c.field }}</span>
                  <s :title="c.before">{{ shown(c.field, c.before) || "空" }}</s>
                  <span class="arr" aria-label="改为">→</span>
                  <b :title="c.after">{{ shown(c.field, c.after) || "空" }}</b>
                  <em v-if="c.field === '项目' && it.project_new" class="new" title="清单中没有，确认后新建">新建</em>
                </div>
                <p v-if="it.kind === 'remove'" class="note">远端已改派他人或删除；条目保留，标 ⚠ 来源已移除</p>
              </li>
            </ul>
          </section>
        </div>

        <footer>
          <div class="info">
            <p v-if="wbText">{{ wbText }}</p>
            <p v-for="e in preview.errors" :key="e" class="warn">{{ e }}</p>
          </div>
          <button type="button" class="btn" :disabled="busy" @click="cancel">取消</button>
          <button ref="okBtn" type="button" class="btn primary" :disabled="!picked.size || busy" @click="confirm">
            {{ busy ? "写入中…" : `确认同步 ${picked.size} 项` }}
          </button>
        </footer>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.mask { position: fixed; inset: 0; z-index: 1030; background: var(--scrim); backdrop-filter: blur(6px); display: grid; place-items: center; }
.dlg { width: 620px; max-width: calc(100vw - 32px); max-height: calc(100vh - 48px); display: flex; flex-direction: column; border-radius: var(--r-lg);
  background: rgba(var(--c-hi), 0.94); backdrop-filter: blur(40px); box-shadow: 0 30px 70px rgba(var(--c-shadow), 0.28); border: 1px solid rgba(var(--c-edge), 0.9); }
.mask-enter-active, .mask-leave-active { transition: opacity 0.18s; }
.mask-enter-from, .mask-leave-to { opacity: 0; }
@media (prefers-reduced-motion: reduce) { .mask-enter-active, .mask-leave-active { transition: none; } }

header { display: flex; align-items: flex-start; gap: 12px; padding: 18px 24px 12px; }
h2 { font: 600 17px var(--font-d); }
.sum { margin-top: 4px; font-size: 12.5px; color: var(--ink-3); }
.sum b { color: var(--ink); font-variant-numeric: tabular-nums; }
.x { margin-left: auto; flex: none; width: 30px; height: 30px; border-radius: 8px; color: var(--ink-3); }
.x:hover:not(:disabled) { background: rgba(var(--c-ink), 0.06); color: var(--ink); }

.bd { flex: 1; min-height: 0; overflow: auto; padding: 0 24px 4px; }

/* 分组：左侧色条表示变化的性质——新增 accent、更新 lilac、完成 green、移除 amber */
.grp { --g: var(--accent); margin-bottom: 12px; border-radius: var(--r-md); background: rgba(var(--c-hi), 0.7); border: 1px solid var(--line);
  box-shadow: inset 3px 0 0 var(--g); overflow: hidden; }
.grp.update { --g: var(--req); }
.grp.complete { --g: var(--green); }
.grp.remove { --g: var(--amber); }
.grp input[type="checkbox"] { accent-color: var(--g); width: 15px; height: 15px; flex: none; cursor: pointer; }
.gh { display: flex; align-items: center; gap: 8px; padding: 9px 14px 7px 16px; cursor: pointer; }
.gname { font: 600 13.5px var(--font-d); color: var(--g); }
.gcount { margin-left: auto; font-size: 12px; color: var(--ink-3); font-variant-numeric: tabular-nums; }
ul { list-style: none; padding: 0 14px 2px 16px; }
li { padding: 7px 0 8px; border-top: 1px solid var(--line); font-size: 13px; transition: opacity 0.15s; }
li.off { opacity: 0.5; }
.head { display: flex; align-items: center; gap: 8px; min-width: 0; cursor: pointer; }
.tt { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 600; color: var(--ink); }
li.off .tt { font-weight: 500; }

/* 详情与标题对齐（缩进 = 勾选框 + 间距） */
.fields, .chg, .note { margin-left: 23px; }
.fields { display: flex; flex-wrap: wrap; gap: 4px 16px; padding-top: 4px; font-size: 12.5px; }
.fields span { display: inline-flex; align-items: baseline; gap: 6px; }
.fields i, .chg .f { font-style: normal; color: var(--ink-3); }
.fields b, .chg b { color: var(--ink); font-weight: 600; }
.chg { display: flex; align-items: baseline; gap: 6px; padding-top: 3px; font-size: 12.5px; color: var(--ink-2); min-width: 0; }
.chg .f { flex: none; min-width: 4.5em; }
.chg s, .chg b { min-width: 0; max-width: 42%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.chg s { color: var(--ink-3); text-decoration-color: rgba(var(--c-ink), 0.4); }
.arr { flex: none; color: var(--accent); }
.new { flex: none; font-style: normal; font-size: 11px; line-height: 16px; padding: 0 5px; border-radius: 4px; background: var(--amber-bg); color: var(--amber); font-weight: 600; }
.note { padding-top: 3px; font-size: 12px; color: var(--ink-3); }

footer { display: flex; align-items: center; gap: 8px; padding: 12px 24px 18px; border-top: 1px solid var(--line); }
.info { flex: 1; min-width: 0; font-size: 12px; color: var(--ink-3); }
.info p { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.info .warn { color: var(--amber); }
</style>
