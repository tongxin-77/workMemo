<script setup lang="ts">
import { computed, nextTick, ref } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { deleteDictItem, dict, loadDict, saveDictItem, type DictItem, type DictKind } from "../api";

/** 设置抽屉里的“项目”“人员”清单（设计文档 10.4）：改动直接调 command，即时生效，不走底部“保存” */
const props = defineProps<{ kind: DictKind }>();
const emit = defineEmits<{ changed: [] }>();

const what = computed(() => (props.kind === "project" ? "项目" : "人员"));
const open = ref(true);
const showOff = ref(false);
const newName = ref("");
const editing = ref<number | null>(null);
const draft = ref("");
const renameEl = ref<HTMLInputElement[]>();

const items = computed(() => dict[props.kind]);
const rows = computed(() => items.value.filter((d) => d.active || showOff.value));
const offCount = computed(() => items.value.filter((d) => !d.active).length);

async function run(fn: () => Promise<unknown>, ok?: string) {
  try {
    await fn();
    if (ok) ElMessage.success(ok);
    emit("changed");
    return true;
  } catch (e) {
    ElMessage.error(String(e));
    await loadDict().catch(() => {});
    return false;
  }
}

async function add() {
  const name = newName.value.trim();
  if (!name) return;
  const wasOff = items.value.some((d) => d.name === name && !d.active);
  if (await run(() => saveDictItem(props.kind, { name, active: true }), wasOff ? `已重新启用『${name}』` : undefined)) newName.value = "";
}

async function startRename(d: DictItem) {
  editing.value = d.id;
  draft.value = d.name;
  await nextTick();
  renameEl.value?.[0]?.select();
}
async function rename(d: DictItem) {
  const name = draft.value.trim();
  if (!name || name === d.name) return (editing.value = null);
  if (await run(() => saveDictItem(props.kind, { id: d.id, name, active: d.active }))) editing.value = null;
}
const toggle = (d: DictItem) => run(() => saveDictItem(props.kind, { id: d.id, name: d.name, active: !d.active }));
function saveAliases(d: DictItem, e: Event) {
  const aliases = (e.target as HTMLInputElement).value;
  if (aliases.trim() === d.aliases) return;
  run(() => saveDictItem(props.kind, { id: d.id, name: d.name, aliases, active: d.active }));
}
async function remove(d: DictItem) {
  try {
    await ElMessageBox.confirm(`确定删除${what.value}『${d.name}』？`, `删除${what.value}`, {
      type: "warning",
      confirmButtonText: "删除",
      cancelButtonText: "取消",
      confirmButtonClass: "el-button--danger",
    });
  } catch {
    return;
  }
  run(async () => {
    await deleteDictItem(props.kind, d.id);
    await loadDict();
  });
}
</script>

<template>
  <section class="sec dict">
    <div class="sec-h">
      <button class="fold" :aria-expanded="open" @click="open = !open">
        <svg viewBox="0 0 12 12" aria-hidden="true"><path d="M4 2.5L7.5 6 4 9.5" /></svg>
        <h3>{{ what }}</h3>
      </button>
      <span class="help">{{ items.length - offCount }} 个启用{{ offCount ? `，${offCount} 个已停用` : "" }}</span>
      <label v-if="open" class="off-toggle"><input v-model="showOff" type="checkbox" />显示已停用</label>
    </div>
    <div v-show="open">
      <form class="add" @submit.prevent="add">
        <input v-model="newName" class="field" maxlength="50" :placeholder="`新${what}名…`" :aria-label="`新${what}名`" />
        <button class="btn sm" :disabled="!newName.trim()">添加</button>
      </form>
      <ul v-if="rows.length" class="dl">
        <li v-for="d in rows" :key="d.id" :class="{ off: !d.active }">
          <div class="nm">
            <template v-if="editing === d.id">
              <input
                ref="renameEl"
                v-model="draft"
                class="field sm"
                maxlength="50"
                :aria-label="`${d.name} 的新名称`"
                @keydown.enter.prevent="rename(d)"
              />
            </template>
            <template v-else>
              <span class="name" :title="d.name">{{ d.name }}</span>
              <span v-if="!d.active" class="badge">已停用</span>
            </template>
          </div>
          <input
            v-if="kind === 'person'"
            class="alias"
            :value="d.aliases.replace(/,/g, '、')"
            placeholder="+ 别名"
            :aria-label="`${d.name} 的别名`"
            @change="saveAliases(d, $event)"
            @keydown.enter="($event.target as HTMLInputElement).blur()"
          />
          <span class="cnt">{{ d.memo_count }} 条</span>
          <span class="acts">
            <template v-if="editing === d.id">
              <button class="link" @click="rename(d)">保存</button>
              <button class="link muted" @click="editing = null">取消</button>
            </template>
            <template v-else>
              <button class="link" @click="startRename(d)">改名</button>
              <button class="link" @click="toggle(d)">{{ d.active ? "停用" : "启用" }}</button>
              <span :title="d.memo_count ? `已被 ${d.memo_count} 条备忘使用，只能停用` : ''">
                <button class="link danger" :disabled="d.memo_count > 0" @click="remove(d)">删除</button>
              </span>
            </template>
          </span>
        </li>
      </ul>
      <p v-else class="empty">
        {{ items.length ? `没有启用的${what}，勾选“显示已停用”查看` : kind === "project" ? "还没有项目。添加后可在新建备忘时选择，AI 也只会从这里挑选。" : "还没有人员。添加时可填别名（如 老张），AI 录入时会认出来。" }}
      </p>
    </div>
  </section>
</template>

<style scoped>
.sec { padding: 16px 0; }
.dict { border-top: 1px solid var(--line); }
.sec-h { display: flex; align-items: center; gap: 8px; margin-bottom: 12px; }
.sec-h h3 { font: 600 14.5px var(--font-d); }
.help { font-size: 12px; color: var(--ink-3); }
.fold { display: inline-flex; align-items: center; gap: 6px; padding: 2px 4px 2px 0; border-radius: 6px; color: var(--ink); }
.fold svg { width: 12px; height: 12px; fill: none; stroke: var(--ink-3); stroke-width: 1.6; transition: transform 0.18s var(--ease); }
.fold[aria-expanded="true"] svg { transform: rotate(90deg); }
.off-toggle { margin-left: auto; display: inline-flex; align-items: center; gap: 6px; font-size: 12.5px; color: var(--ink-2); cursor: pointer; }
.off-toggle input { accent-color: var(--accent); }
.add { display: flex; gap: 8px; margin-bottom: 8px; }
.add .field { height: 30px; font-size: 13px; }
.add .btn { height: 30px; }
.dl { list-style: none; padding: 0; display: flex; flex-direction: column; }
.dl li { display: grid; grid-template-columns: minmax(0, 1fr) auto auto; align-items: center; column-gap: 12px; min-height: 38px; padding: 3px 4px 3px 10px; border-radius: var(--r-sm); }
.dict.sec .dl li:has(.alias) { grid-template-columns: minmax(0, 0.9fr) minmax(0, 1.3fr) auto auto; }
.dl li:hover { background: rgba(var(--c-ink), 0.035); }
.nm { display: flex; align-items: center; gap: 8px; min-width: 0; }
.name { font-size: 13.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.off .name { color: var(--ink-3); }
.badge { font-size: 11px; line-height: 18px; padding: 0 6px; border-radius: 5px; color: var(--ink-3); background: rgba(var(--c-ink), 0.06); white-space: nowrap; flex: none; }
.field.sm { height: 28px; font-size: 13px; padding: 0 8px; }
.alias { height: 28px; min-width: 0; border: 1px solid transparent; border-radius: 6px; background: none; padding: 0 8px; font-size: 12.5px; color: var(--ink-2); outline: none; }
.alias::placeholder { color: var(--ink-3); opacity: 0.7; }
.alias:hover { border-color: var(--line-2); }
.alias:focus { border-color: var(--accent); background: var(--field); box-shadow: 0 0 0 3px rgba(var(--c-accent), 0.14); }
.cnt { font-size: 12px; color: var(--ink-3); font-variant-numeric: tabular-nums; white-space: nowrap; min-width: 36px; text-align: right; }
.acts { display: flex; gap: 10px; white-space: nowrap; }
.link { font-size: 12.5px; color: var(--accent); }
.link:hover:not(:disabled) { text-decoration: underline; }
.link.muted { color: var(--ink-3); }
.link.danger { color: var(--red); }
.link:disabled { color: var(--ink-3); opacity: 0.45; pointer-events: none; } /* 让外层 span 的提示可见 */
.empty { font-size: 12.5px; color: var(--ink-3); padding: 6px 2px; }
</style>
