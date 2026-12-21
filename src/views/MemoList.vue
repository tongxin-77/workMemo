<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import MemoDialog from "../components/MemoDialog.vue";
import MemoDetail from "../components/MemoDetail.vue";
import MemoCtxMenu from "../components/MemoCtxMenu.vue";
import TimelineView from "../components/TimelineView.vue";
import BoardView from "../components/BoardView.vue";
import SummaryDialog from "../components/SummaryDialog.vue";
import WindowCaps from "../components/WindowCaps.vue";
import AgentPanel from "../components/AgentPanel.vue";
import HoursDialog from "../components/HoursDialog.vue";
import PushDialog from "../components/PushDialog.vue";
import { pushAsk } from "../utils/pushState";
import ClaudeNewDialog from "../components/ClaudeNewDialog.vue";
import { claude, loadClaude } from "../utils/claudeState";
import SyncPreviewDialog from "../components/SyncPreviewDialog.vue";
import UpdateDialog from "../components/UpdateDialog.vue";
import MeetingView from "../components/MeetingView.vue";
import { meetingLive, rec } from "../utils/meetingState";
import { initUpdater } from "../updater";
import { afterDone, askHours } from "../utils/hours";
import { lastSyncText, previewMessage, syncMessage } from "../utils/sync";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import Settings from "./Settings.vue";
import {
  ai,
  aiEnrichMemo,
  aiParseQuery,
  archiveFinished,
  archiveMemo,
  dict,
  loadDict,
  getMemo,
  getSettings,
  isZentaoTask,
  syncApply,
  syncPreview,
  syncState,
  type SyncPreview,
  STATUS_LABEL,
  TYPE_LABEL,
  type QueryFilter,
  type SummaryKind,
  createMemo,
  deleteMemo,
  listMemos,
  listTags,
  reorderMemo,
  setMemoStatus,
  type Memo,
  type MemoStatus,
  type MemoType,
} from "../api";
import { isOpen, md, today, weekday } from "../utils/due";
import { buildQuery, onlyDone, scopeFits, scopePreset, type Scope } from "../utils/scope";
import { nextMode, THEME_LABEL } from "../utils/theme";
import { theme } from "../theme";

type View = "timeline" | "board";

const VIEW_KEY = "workmemo.view";
const view = ref<View>(localStorage.getItem(VIEW_KEY) === "board" ? "board" : "timeline");
watch(view, (v) => localStorage.setItem(VIEW_KEY, v));

const scope = ref<Scope>("all");
/** project：""=全部、"0"=无项目、其余为项目 id */
const filters = reactive({ type: "" as "" | MemoType, status: "", project: "", tag: "", keyword: "" });

const list = ref<Memo[]>([]); // 当前筛选结果
const all = ref<Memo[]>([]); // 全部条目，用于计数和今日汇总
const tags = ref<string[]>([]);
const dialogVisible = ref(false);
const editing = ref<Memo | null>(null);
const flashId = ref<number | null>(null);
const quickText = ref("");
const quickInput = ref<HTMLInputElement>();
const pending = ref<number[]>([]); // AI 补全中的条目
const aiFrom = ref<string | null>(null); // 从“已识别”提示打开编辑弹窗时的原句
const settingsOpen = ref(false);
const agentOpen = ref(false); // 3.6 助手面板
const summary = reactive({ open: false, kind: "daily" as SummaryKind, auto: false });

// A4 AI 查询：开关打开后筛选行换成一句话输入，解析结果以条件 chips 回显
const aiOn = ref(false);
const aiQuestion = ref("");
const aiFilter = ref<QueryFilter | null>(null);
const aiBusy = ref(false);
const aiqInput = ref<HTMLInputElement>();

/** 当前筛选条件：筛选行（或 AI 查询条件）与左侧导航取交集 */
function currentFilter(): QueryFilter {
  return aiOn.value
    ? { ...aiFilter.value }
    : {
        type: filters.type || null,
        status: filters.status === "open" ? ["todo", "doing"] : filters.status ? [filters.status as MemoStatus] : null,
        project_id: filters.project ? Number(filters.project) : null,
        tag: filters.tag || null,
        keyword: filters.keyword.trim() || null,
      };
}

/** 左侧导航是预设：点击时把筛选行的类型/状态改成对应值 */
function selectScope(s: Scope) {
  scope.value = s;
  Object.assign(filters, scopePreset(s));
}

async function load() {
  const q = buildQuery(scope.value, currentFilter(), today());
  try {
    const [filtered, everything, tagList] = await Promise.all([
      q ? listMemos(q) : Promise.resolve({ list: [], total: 0 }),
      listMemos({ page_size: 0 }),
      listTags(),
    ]);
    list.value = filtered.list;
    all.value = everything.list;
    tags.value = tagList;
    if (filters.tag && !tagList.includes(filters.tag)) filters.tag = "";
  } catch (e) {
    ElMessage.error(String(e));
  }
}

let kwTimer: number | undefined;
// 筛选行的状态改得与导航矛盾时，导航回到“全部”（先于下面的 load 执行，只查一次库）
watch(() => filters.status, (st) => {
  if (!scopeFits(scope.value, st)) scope.value = "all";
});
watch([scope, () => filters.type, () => filters.status, () => filters.project, () => filters.tag], load);

/** 筛选行“项目”：启用项目 + 当前选中的（可能已停用） */
const projectOptions = computed(() => dict.project.filter((p) => p.active || String(p.id) === filters.project));
const nameOf = (kind: "project" | "person", id?: number | null) => dict[kind].find((d) => d.id === id)?.name ?? `#${id}`;
/** 左侧导航“待确认 N” */
const questionCount = computed(() => all.value.filter((m) => m.ai_questions.length).length);
// 计数归零时导航项隐藏，正停在该项则回到“全部”
watch(questionCount, (n) => {
  if (!n && scope.value === "questions") selectScope("all");
});
watch(
  () => filters.keyword,
  () => {
    clearTimeout(kwTimer);
    kwTimer = window.setTimeout(load, 250);
  },
);

const now = new Date();
const todayStr = today();
const headDate = `${now.getMonth() + 1}月${now.getDate()}日 ${weekday(todayStr)}`;

const stats = computed(() => {
  const open = all.value.filter(isOpen);
  return {
    open: open.length,
    over: open.filter((m) => m.due_date && m.due_date < todayStr).length,
    today: open.filter((m) => m.due_date === todayStr).length,
    doing: open.filter((m) => m.status === "doing").length,
    doneToday: all.value.filter((m) => m.status === "done" && m.completed_at?.startsWith(todayStr)).length,
  };
});

function flash(id: number) {
  flashId.value = id;
  window.setTimeout(() => flashId.value === id && (flashId.value = null), 1600);
}

// 底部提示（06-final 的 toast）；带回调时可点击
const toast = reactive({ show: false, text: "", cb: null as null | (() => void) });
let toastTimer: number | undefined;
function showToast(text: string, cb: (() => void) | null = null, ms = 2600) {
  Object.assign(toast, { show: true, text, cb });
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => (toast.show = false), ms);
}
function onToast() {
  if (!toast.cb) return;
  toast.show = false;
  toast.cb();
}

// A1：后台补全；失败只给一条轻提示，条目保持原样
async function enrich(id: number, original: string) {
  try {
    const m = await aiEnrichMemo(id);
    pending.value = pending.value.filter((x) => x !== id);
    flash(m.id);
    await load();
    const n = m.ai_questions.length;
    showToast(n ? `✨ 已识别，有 ${n} 个问题待确认` : "✨ 已识别 · 点此修改", () => openEdit(m, original), n ? 8000 : 5000);
  } catch (err) {
    console.warn("ai_enrich_memo", err);
    pending.value = pending.value.filter((x) => x !== id);
    await load();
    showToast("AI 未能识别，已按原句保存");
  }
}

// 快速录入：回车即保存，只填标题，其余字段用默认值；AI 已配置时随后后台补全
async function quickAdd(e: KeyboardEvent) {
  if (e.isComposing || e.keyCode === 229) return;
  const title = quickText.value.trim();
  if (!title) return;
  try {
    const m = await createMemo({
      title,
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
    quickText.value = "";
    if (ai.configured) {
      pending.value = [...pending.value, m.id];
      await load();
      enrich(m.id, title);
      return;
    }
    ElMessage.success("已保存");
    flash(m.id);
    await load();
  } catch (err) {
    ElMessage.error(String(err));
  }
}

function openCreate() {
  editing.value = null;
  aiFrom.value = null;
  dialogVisible.value = true;
}

async function openEdit(m: Memo, original: string | null = null) {
  if (original) {
    try {
      m = await getMemo(m.id); // 取最新内容
    } catch (e) {
      return ElMessage.error(String(e));
    }
  }
  editing.value = m;
  aiFrom.value = original;
  dialogVisible.value = true;
}

// 查看详情（点行 / 卡片）：按 id 取最新数据，列表刷新后随之更新；条目已删除则关闭
const detailId = ref<number | null>(null);
// 已归档的条目不在 all 中（归档视图里打开详情），再到当前列表里找
const detailMemo = computed(() =>
  detailId.value == null ? null : (all.value.find((m) => m.id === detailId.value) ?? list.value.find((m) => m.id === detailId.value) ?? null),
);
const openDetail = (m: Memo) => (detailId.value = m.id);

// 右键 / ⋯ / 菜单键打开的操作菜单（全局一个）
const ctx = reactive({ memo: null as Memo | null, x: 0, y: 0 });
const openMenu = (m: Memo, x: number, y: number) => Object.assign(ctx, { memo: m, x, y });

async function removeMemo(m: Memo) {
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
    await load();
  } catch (e) {
    ElMessage.error(String(e));
  }
}

// 从编辑弹窗点“去设置”时不关弹窗（保留未保存的修改），抽屉叠在上面
function openSettings() {
  summary.open = false;
  settingsOpen.value = true;
}

function openSummary(auto: boolean) {
  summary.auto = auto;
  summary.open = true;
}

function toggleAi() {
  aiOn.value = !aiOn.value;
  aiFilter.value = null;
  if (aiOn.value) nextTick(() => aiqInput.value?.focus());
  load();
}

async function runAiQuery() {
  const q = aiQuestion.value.trim();
  if (!q || aiBusy.value) return;
  aiBusy.value = true;
  try {
    aiFilter.value = await aiParseQuery(q);
    await load();
  } catch (e) {
    ElMessage.error(String(e));
  } finally {
    aiBusy.value = false;
  }
}

const range = (from?: string | null, to?: string | null) =>
  from && to ? (from === to ? md(from) : `${md(from)} 至 ${md(to)}`) : from ? `${md(from)} 起` : `${md(to!)} 前`;

/** AI 解析结果回显为可删除的条件 */
const chips = computed(() => {
  const f = aiFilter.value;
  if (!f) return [];
  const out: { keys: (keyof QueryFilter)[]; label: string }[] = [];
  if (f.type) out.push({ keys: ["type"], label: `类型：${TYPE_LABEL[f.type]}` });
  if (f.project_id) out.push({ keys: ["project_id"], label: `项目：${nameOf("project", f.project_id)}` });
  if (f.person_id) out.push({ keys: ["person_id"], label: `提出人：${nameOf("person", f.person_id)}` });
  if (f.source) out.push({ keys: ["source"], label: `来源：${f.source}` });
  if (f.tag) out.push({ keys: ["tag"], label: `标签：${f.tag}` });
  if (f.created_from || f.created_to)
    out.push({ keys: ["created_from", "created_to"], label: `创建于 ${range(f.created_from, f.created_to)}` });
  if (f.due_from || f.due_to) out.push({ keys: ["due_from", "due_to"], label: `截止 ${range(f.due_from, f.due_to)}` });
  if (f.status?.length) {
    const open = f.status.length === 2 && f.status.includes("todo") && f.status.includes("doing");
    out.push({ keys: ["status"], label: `状态：${open ? "未完成" : f.status.map((s) => STATUS_LABEL[s]).join(" / ")}` });
  }
  if (f.keyword) out.push({ keys: ["keyword"], label: `关键字：${f.keyword}` });
  return out;
});

function removeChip(keys: (keyof QueryFilter)[]) {
  const f = { ...aiFilter.value };
  for (const k of keys) delete f[k];
  aiFilter.value = f;
  load();
}

/** 返回是否已改成功（看板跨列拖动据此决定是否再写入落点顺序） */
async function changeStatus(m: Memo, status: MemoStatus): Promise<boolean> {
  if (m.status === status) return false;
  // 第 5 步：同步的禅道任务完成前先问本次消耗工时；取消则不改状态（看板卡片回到原列）
  let fin: { hours: number; comment: string } | undefined;
  if (status === "done" && isZentaoTask(m)) {
    const f = await askHours(m);
    if (f == null) {
      load();
      return false;
    }
    fin = f;
  }
  try {
    const r = await setMemoStatus(m.id, status, fin?.hours, fin?.comment);
    flash(m.id);
    await load();
    if (status === "done" && r.source !== "local") {
      await afterDone(r);
      await load();
    }
    return true;
  } catch (e) {
    ElMessage.error(String(e));
    load();
    return false;
  }
}

/** 不能拖动排序的原因（空 = 可以）：关键字搜索、AI 查询条件、归档视图 */
const dragOff = computed(() =>
  scope.value === "archive"
    ? "归档视图不能拖动排序"
    : aiOn.value && aiFilter.value
      ? "AI 查询结果不能拖动排序，清除条件后再拖"
      : filters.keyword.trim()
        ? "搜索结果不能拖动排序，清空搜索后再拖"
        : "",
);

async function reorder(m: Memo, before: number | null, after: number | null, group: number[]) {
  try {
    await reorderMemo(m.id, before, after, group);
  } catch (e) {
    ElMessage.error(String(e));
  }
  await load();
}

/** 看板跨列：先改状态（含工时 / 回写确认流程），成功后放在落点；不能排序时只改状态 */
async function moveTo(m: Memo, status: MemoStatus, before: number | null, after: number | null, group: number[]) {
  if ((await changeStatus(m, status)) && !dragOff.value) await reorder(m, before, after, group);
}

async function setArchived(m: Memo, archived: boolean) {
  try {
    await archiveMemo(m.id, archived);
    ElMessage.success(archived ? "已归档，可在左侧「归档」中查看" : "已取消归档");
    await load();
  } catch (e) {
    ElMessage.error(String(e));
  }
}

/** 未归档的已完成 / 已搁置条目数（底栏“归档已完成”） */
const finishedCount = computed(() => all.value.filter((m) => m.status === "done" || m.status === "shelved").length);
async function archiveAll() {
  try {
    await ElMessageBox.confirm(`把 ${finishedCount.value} 条已完成、已搁置的条目移入归档？可在左侧「归档」中查看或取消归档。`, "归档已完成", {
      confirmButtonText: "归档",
      cancelButtonText: "取消",
    });
  } catch {
    return;
  }
  try {
    const n = await archiveFinished();
    ElMessage.success(`已归档 ${n} 条`);
    await load();
  } catch (e) {
    ElMessage.error(String(e));
  }
}

/** 点 ⚠（禅道拒绝了工时）：补填后重试回写 */
async function retryWriteback(m: Memo) {
  try {
    await afterDone(m);
  } catch (e) {
    ElMessage.error(String(e));
  }
  load();
}

// 第 5 步：只有手动同步。先预览（期间已重试待回写，⚠ 可能变化，故刷新列表）；无变化提示“已是最新”，有变化弹窗确认
const preview = ref<SyncPreview | null>(null);
const notify = (msg: string, warn: boolean) => (warn ? ElMessage.warning : ElMessage.success)({ message: msg, duration: warn ? 6000 : 3000 });
async function runSync() {
  if (syncState.busy) return;
  try {
    const pv = await syncPreview();
    load();
    if (pv.items.length) preview.value = pv;
    else notify(previewMessage(pv), pv.errors.length > 0);
  } catch (e) {
    ElMessage.error(String(e));
  }
}
async function applySync(ids: number[]) {
  const pv = preview.value;
  if (!pv) return;
  try {
    const r = await syncApply(pv.preview_id, ids);
    preview.value = null;
    notify(syncMessage(r), r.errors.length + r.skipped > 0);
    await load();
    loadDict().catch((e) => console.warn("list_dict", e));
  } catch (e) {
    preview.value = null;
    ElMessage.error(String(e));
  }
}
/** 取消：什么都不写；若已重试过回写或有问题，仍告知 */
function cancelSync() {
  const pv = preview.value;
  preview.value = null;
  if (pv && (pv.writeback_ok || pv.errors.length)) ElMessage.info({ message: previewMessage(pv, true), duration: 4000 });
}
const syncedAt = computed(() => lastSyncText(syncState.last, todayStr));

function onSaved(id?: number) {
  if (id) flash(id);
  load();
}

function onKey(e: KeyboardEvent) {
  if (e.ctrlKey && e.key.toLowerCase() === "j") {
    e.preventDefault();
    agentOpen.value = !agentOpen.value;
    return;
  }
  if (e.ctrlKey && e.key.toLowerCase() === "k") {
    e.preventDefault();
    quickInput.value?.focus();
    quickInput.value?.select();
  }
}

// 清单改名/停用等即时生效：刷新清单与列表
function onDictChanged() {
  loadDict().catch((e) => console.warn("list_dict", e));
  load();
}

// 助手确认执行后 Rust 发 memos-changed：刷新列表、计数与清单
let unlistenChanged: UnlistenFn | undefined;
listen("memos-changed", onDictChanged)
  .then((f) => (unlistenChanged = f))
  .catch((e) => console.warn("listen memos-changed", e));

onMounted(() => {
  load();
  loadDict().catch((e) => console.warn("list_dict", e));
  getSettings().catch((e) => console.warn("get_settings", e));
  initUpdater().catch((e) => console.warn("updater", e));
  loadClaude();
  window.addEventListener("keydown", onKey);
});
// §15：关联 / 新开 Claude 会话后刷新列表
watch(() => claude.changed, () => load());
// §19：会议待办转为任务后刷新列表与计数
watch(() => meetingLive.memos, () => load());
// §16：条目转为禅道任务后刷新列表与项目清单
watch(
  () => pushAsk.changed,
  () => {
    load();
    loadDict().catch((e) => console.warn("list_dict", e));
  },
);
onBeforeUnmount(() => {
  window.removeEventListener("keydown", onKey);
  unlistenChanged?.();
});

const SCOPES: { key: Scope; label: string; icon: string }[] = [
  { key: "all", label: "全部", icon: '<rect x="4" y="4" width="7" height="7" rx="2"/><rect x="13" y="4" width="7" height="7" rx="2"/><rect x="4" y="13" width="7" height="7" rx="2"/><rect x="13" y="13" width="7" height="7" rx="2"/>' },
  { key: "today", label: "今日到期", icon: '<circle cx="12" cy="12" r="8"/><path d="M12 8v4l3 2"/>' },
  { key: "questions", label: "待确认", icon: '<path d="M5 5h14a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1h-8l-4 3v-3H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z"/><path d="M10 9.2a2 2 0 1 1 2.6 1.9c-.4.2-.6.5-.6.9v.4M12 14.4v.1"/>' },
  { key: "archive", label: "归档", icon: '<rect x="3.5" y="4.5" width="17" height="4" rx="1"/><path d="M5 8.5v10a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-10M10 12.5h4"/>' },
  { key: "meeting", label: "会议", icon: '<rect x="9" y="3.5" width="6" height="11" rx="3"/><path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v2.5"/>' },
];
</script>

<template>
  <div class="app" :class="{ 'with-agent': agentOpen }" data-tauri-drag-region>
    <nav class="rail" aria-label="范围">
      <!-- 品牌区：可拖动、双击最大化/还原（属性只对元素本身生效，子元素也要带） -->
      <div class="brand" data-tauri-drag-region>
        <span class="logo" data-tauri-drag-region><!-- 应用图标 docs/icons/icon-02.svg（双勾 W），裁去外边距与投影 --><svg viewBox="64 64 896 896"><defs><linearGradient id="brand-tile" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#5A6BE0" /><stop offset="1" stop-color="#9C8FE0" /></linearGradient><linearGradient id="brand-sheen" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".24" /><stop offset=".55" stop-color="#fff" stop-opacity="0" /></linearGradient></defs><rect x="64" y="64" width="896" height="896" rx="216" fill="url(#brand-tile)" /><rect x="64" y="64" width="896" height="896" rx="216" fill="url(#brand-sheen)" /><path d="M216 476L344 664L512 432L680 664L816 344" fill="none" stroke="#fff" stroke-width="104" stroke-linecap="round" stroke-linejoin="round" /></svg></span>
        <span data-tauri-drag-region>备忘录</span>
      </div>
      <template v-for="s in SCOPES" :key="s.key">
      <button
        v-if="s.key !== 'questions' || questionCount || scope === 'questions'"
        :aria-current="scope === s.key"
        @click="selectScope(s.key)"
      >
        <span v-if="s.key === 'today' && stats.over + stats.today" class="n">{{ stats.over + stats.today }}</span>
        <span v-if="s.key === 'questions' && questionCount" class="n ask-n">{{ questionCount }}</span>
        <span v-if="s.key === 'meeting' && rec.meeting" class="n rec-n" title="正在录音">录音</span>
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" v-html="s.icon" />
        {{ s.label }}
      </button>
      </template>
      <!-- 第 5 步：同步状态 -->
      <div class="sync-st" :class="{ busy: syncState.busy, never: !syncedAt }" :title="syncState.busy ? '正在同步飞书 / 禅道' : syncedAt ? `上次同步 ${syncedAt}` : '还没有同步过'">
        <i /><span>{{ syncState.busy ? "同步中" : syncedAt ? "已同步" : "未同步" }}<br v-if="syncedAt && !syncState.busy" />{{ syncState.busy ? "" : syncedAt }}</span>
      </div>
      <!-- 外观：系统 → 浅色 → 深色 循环 -->
      <button
        class="theme"
        :title="`外观：${THEME_LABEL[theme]}（点击切换）`"
        :aria-label="`外观：${THEME_LABEL[theme]}，点击切换`"
        @click="theme = nextMode(theme)"
      >
        <svg v-if="theme === 'system'" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6"><rect x="3" y="4" width="18" height="12" rx="2" /><path d="M8 20h8M12 16v4" /><path d="M12 7a3 3 0 0 0 0 6z" fill="currentColor" /></svg>
        <svg v-else-if="theme === 'light'" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6"><circle cx="12" cy="12" r="4" /><path d="M12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2M5.3 5.3l1.4 1.4M17.3 17.3l1.4 1.4M5.3 18.7l1.4-1.4M17.3 6.7l1.4-1.4" /></svg>
        <svg v-else viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6"><path d="M19.5 14.5A8 8 0 0 1 9.5 4.5a8 8 0 1 0 10 10z" /></svg>
      </button>
    </nav>

    <section class="main">
      <!-- 窗口按钮：主面板右上角悬浮胶囊，顶栏右侧为它留出空间 -->
      <WindowCaps v-if="!agentOpen" />
      <!-- 无系统标题栏：顶栏空白处可拖动、双击最大化/还原（只对带该属性的元素本身生效，按钮和输入框不受影响） -->
      <div class="top" data-tauri-drag-region>
        <h2 v-if="scope === 'meeting'" class="view-seg mt-title" data-tauri-drag-region>会议记录</h2>
        <div v-else class="seg view-seg" role="group" aria-label="视图">
          <button :aria-pressed="view === 'timeline'" @click="view = 'timeline'">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M6 4v16" /><circle cx="6" cy="7" r="2" fill="currentColor" /><circle cx="6" cy="17" r="2" fill="currentColor" /><path d="M11 7h9M11 17h7" /></svg>时间线
          </button>
          <button :aria-pressed="view === 'board'" @click="view = 'board'">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><rect x="3" y="4" width="5" height="16" rx="1.5" /><rect x="10" y="4" width="5" height="11" rx="1.5" /><rect x="17" y="4" width="4" height="7" rx="1.5" /></svg>看板
          </button>
        </div>
        <button class="btn ghost" :class="{ spin: syncState.busy }" :disabled="syncState.busy" :title="syncedAt ? `上次同步 ${syncedAt}` : '从飞书、禅道拉取我的事项，确认后再写入'" @click="runSync">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M20 12a8 8 0 1 1-2.3-5.6M20 4v5h-5" /></svg>{{ syncState.busy ? "同步中…" : "同步" }}
        </button>
        <button class="btn ghost" @click="openSummary(false)">生成总结</button>
        <button class="btn ghost" :aria-pressed="agentOpen" title="助手（Ctrl J）" @click="agentOpen = !agentOpen">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M5 5h14a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1h-8l-4 3v-3H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z" /><path d="M8.5 10.5h7M8.5 13.5h4" /></svg>助手
        </button>
        <button class="btn ghost" @click="openSettings">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="12" cy="12" r="3" /><path d="M12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9l2.1 2.1M17 17l2.1 2.1M4.9 19.1L7 17M17 7l2.1-2.1" /></svg>设置
        </button>
        <button class="btn primary" @click="openCreate">+ 新建</button>
      </div>

      <!-- 第 19 节：「会议」导航时主区域换成会议页 -->
      <MeetingView v-if="scope === 'meeting'" />
      <template v-else>
      <div class="quick">
        <div class="quick-in">
          <label for="quickText">{{ ai.configured ? "✨ AI 录入" : "✨ 快速录入" }}</label>
          <input
            id="quickText"
            ref="quickInput"
            v-model="quickText"
            maxlength="200"
            autocomplete="off"
            placeholder="一句话说清楚：谁、要做什么、什么时候"
            @keydown.enter="quickAdd"
          />
          <span class="kbd" title="随时按 Ctrl K 回到这里">Ctrl K</span>
          <span class="qhint">{{ ai.configured ? "回车即保存 · AI 自动补全" : "回车即保存" }}<b aria-hidden="true">↵</b></span>
        </div>
      </div>

      <div class="filters">
        <button
          class="switch"
          role="switch"
          :aria-checked="aiOn"
          :disabled="!ai.configured"
          :title="ai.configured ? '用一句话描述要找的条目' : 'AI 未配置'"
          @click="toggleAi"
        >
          <span class="t" />AI 查询
        </button>
        <button v-if="!ai.configured" class="link" @click="openSettings">去设置</button>
        <span class="sep" />
        <form v-if="aiOn" class="aiq" @submit.prevent="runAiQuery">
          <input
            ref="aiqInput"
            v-model="aiQuestion"
            placeholder="如：上周张三提的还没做的需求"
            aria-label="用一句话描述要找的条目"
          />
          <button class="btn primary" :disabled="aiBusy || !aiQuestion.trim()">{{ aiBusy ? "解析中…" : "查询" }}</button>
        </form>
        <template v-else>
        <select v-model="filters.type" class="sel" :class="{ on: filters.type }" aria-label="类型">
          <option value="">类型：全部</option>
          <option value="task">工作事项</option>
          <option value="requirement">需求</option>
        </select>
        <select v-model="filters.status" class="sel" :class="{ on: filters.status }" aria-label="状态">
          <option value="">状态：全部</option>
          <option value="open">未完成</option>
          <option value="todo">待处理</option>
          <option value="doing">进行中</option>
          <option value="done">已完成</option>
          <option value="shelved">已搁置</option>
        </select>
        <select v-model="filters.project" class="sel" :class="{ on: filters.project }" aria-label="项目">
          <option value="">项目：全部</option>
          <option value="0">无项目</option>
          <option v-for="p in projectOptions" :key="p.id" :value="String(p.id)">{{ p.active ? p.name : `${p.name}（已停用）` }}</option>
        </select>
        <select v-model="filters.tag" class="sel" :class="{ on: filters.tag }" aria-label="标签">
          <option value="">标签：全部</option>
          <option v-for="t in tags" :key="t" :value="t">{{ t }}</option>
        </select>
        <label class="search">
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="11" cy="11" r="7" /><path d="M20 20l-4-4" /></svg>
          <input v-model="filters.keyword" placeholder="搜索标题、内容、提出人或 #ID" aria-label="关键字" />
        </label>
        </template>
      </div>
      <div v-if="aiOn && aiFilter" class="echo">
        AI 解析为
        <span v-for="c in chips" :key="c.label" class="cond">
          {{ c.label }}<button :aria-label="'移除条件 ' + c.label" @click="removeChip(c.keys)">×</button>
        </span>
        <span v-if="aiFilter.unknown?.length" class="unk">未识别：{{ aiFilter.unknown.join("、") }}（不在清单中，已忽略）</span>
        <span>{{ chips.length ? "可删除条件后自动重新筛选" : "未解析出筛选条件，显示全部" }}</span>
      </div>

      <div class="content">
        <!-- 归档视图固定用按月分组的列表（看板也显示它） -->
        <div v-if="view === 'timeline' || scope === 'archive'" class="tl">
          <TimelineView :list="list" :flash-id="flashId" :pending="pending" :all-done="onlyDone(currentFilter())" :archive="scope === 'archive'" :drag-off="dragOff" @detail="openDetail" @menu="openMenu" @status="changeStatus" @answered="load" @retry="retryWriteback" @reorder="reorder" />
          <aside class="side">
            <div class="card-g big">
              <h3>今天 · {{ headDate }}</h3>
              <p class="date">{{ stats.open }} 项未完成</p>
              <div class="stat over"><i />已逾期<b>{{ stats.over }}</b></div>
              <div class="stat today"><i />今天到期<b>{{ stats.today }}</b></div>
              <div class="stat"><i />进行中<b>{{ stats.doing }}</b></div>
              <div class="stat done"><i />今天已完成<b>{{ stats.doneToday }}</b></div>
            </div>
            <div class="card-g">
              <h3>生成总结</h3>
              <p>把已完成和进行中的事项写成一份可直接粘贴的 Markdown。</p>
              <div class="seg" role="group" aria-label="总结类型">
                <button :aria-pressed="summary.kind === 'daily'" @click="summary.kind = 'daily'">日报</button>
                <button :aria-pressed="summary.kind === 'weekly'" @click="summary.kind = 'weekly'">周报</button>
              </div>
              <button class="btn primary" :disabled="!ai.configured" @click="openSummary(true)">
                {{ summary.kind === "daily" ? "生成今天的日报" : "生成本周周报" }}
              </button>
              <p v-if="!ai.configured" class="noai">AI 未配置，<button class="link" @click="openSettings">去设置</button></p>
            </div>
          </aside>
        </div>
        <BoardView v-else :list="list" :flash-id="flashId" :pending="pending" :drag-off="dragOff" @detail="openDetail" @menu="openMenu" @answered="load" @retry="retryWriteback" @reorder="reorder" @move="moveTo" />
      </div>

      <footer class="foot">
        <span v-if="scope === 'archive'">已归档 {{ list.length }} 条</span>
        <span v-else>显示 {{ list.length }} 条 / 共 {{ all.length }} 条</span>
        <!-- 看板没有右侧今天卡片，日期与未完成数放在底栏 -->
        <span v-if="view === 'board' && scope !== 'archive'">{{ headDate }} · {{ stats.open }} 项未完成</span>
        <button v-if="finishedCount && scope !== 'archive'" class="link" title="把已完成、已搁置的条目移入归档" @click="archiveAll">归档已完成（{{ finishedCount }}）</button>
        <span class="right">
          <template v-if="scope === 'archive'">已归档的条目 · 按归档月份分组 · 右键取消归档</template>
          <template v-else-if="dragOff">{{ dragOff }}{{ view === "board" ? "（拖到另一列仍可切换状态）" : "" }}</template>
          <template v-else>{{ view === "timeline" ? "拖动可在组内排序 · 点条目看详情 · 右键更多操作" : "列内拖动排序 · 拖到另一列切换状态 · 右键更多操作" }}</template>
        </span>
      </footer>
      </template>
    </section>

    <AgentPanel v-model="agentOpen" @settings="openSettings" />

    <button class="toast" :class="{ show: toast.show, link: !!toast.cb }" tabindex="-1" @click="onToast">{{ toast.text }}</button>

    <MemoDetail :memo="detailMemo" @close="detailId = null" @edit="openEdit" @status="changeStatus" @delete="removeMemo" @retry="retryWriteback" @archive="setArchived" />
    <MemoCtxMenu :memo="ctx.memo" :x="ctx.x" :y="ctx.y" @close="ctx.memo = null" @detail="openDetail" @edit="openEdit" @status="changeStatus" @delete="removeMemo" @archive="setArchived" />
    <MemoDialog
      v-model="dialogVisible"
      :memo="editing"
      :ai-from="aiFrom"
      @saved="onSaved"
      @deleted="load"
      @answered="load"
      @settings="openSettings"
    />
    <SummaryDialog v-model="summary.open" v-model:kind="summary.kind" :auto="summary.auto" @settings="openSettings" />
    <Settings v-model="settingsOpen" @dict-changed="onDictChanged" />
    <HoursDialog />
    <PushDialog />
    <ClaudeNewDialog />
    <SyncPreviewDialog :preview="preview" :busy="syncState.busy" @confirm="applySync" @cancel="cancelSync" />
    <UpdateDialog />
  </div>
</template>

<style scoped>
.app {
  position: relative;
  height: 100%;
  overflow: hidden;
  display: grid;
  grid-template-columns: 76px 1fr;
  background: linear-gradient(135deg, var(--mist-3) 0%, var(--mist-1) 45%, var(--mist-2) 100%);
}
/* 两团模糊光斑，模拟 Mica 的层次 */
.app::before,
.app::after {
  content: "";
  position: absolute;
  border-radius: 50%;
  filter: blur(70px);
  pointer-events: none;
}
.app::before { width: 520px; height: 420px; left: -120px; bottom: -140px; background: var(--glow-1); }
.app::after { width: 460px; height: 380px; right: -80px; top: -120px; background: var(--glow-2); }

.rail { position: relative; z-index: 1; display: flex; flex-direction: column; align-items: center; gap: 4px; padding: 14px 0 14px; }
.brand { width: 64px; display: flex; flex-direction: column; align-items: center; gap: 5px; padding: 4px 0 12px; margin-bottom: 6px; border-bottom: 1px solid var(--line); }
.brand span:last-child { font: 600 12.5px/1 var(--font-d); letter-spacing: 0.5px; }
.logo { width: 30px; height: 30px; border-radius: 7px; display: grid; place-items: center; box-shadow: 0 4px 12px -4px rgba(var(--c-accent), 0.6); }
.rail .logo svg { width: 30px; height: 30px; pointer-events: none; }
.rail button { width: 60px; padding: 9px 0 7px; border-radius: var(--r-md); display: flex; flex-direction: column; align-items: center; gap: 3px; font-size: 11.5px; color: var(--ink-2); position: relative; transition: background 0.15s; }
.rail svg { width: 20px; height: 20px; }
.rail button:hover { background: rgba(var(--c-hi), 0.45); }
.rail button[aria-current="true"] { background: var(--glass-strong); color: var(--accent); box-shadow: 0 1px 2px rgba(var(--c-shadow), 0.08); }
.rail button[aria-current="true"]::before { content: ""; position: absolute; left: -8px; top: 12px; bottom: 12px; width: 3px; border-radius: 3px; background: var(--accent); }
.rail .theme { width: 36px; height: 36px; padding: 0; display: grid; place-items: center; color: var(--ink-3); }
.rail .theme:hover { color: var(--accent); }
.rail .theme svg { width: 18px; height: 18px; }
.sync-st { margin-top: auto; margin-bottom: 6px; display: flex; flex-direction: column; align-items: center; gap: 5px; font-size: 10.5px; line-height: 1.3; color: var(--ink-3); text-align: center; cursor: help; }
.sync-st i { width: 8px; height: 8px; border-radius: 50%; background: var(--green); box-shadow: 0 0 0 4px var(--green-bg); }
.sync-st.never i { background: rgba(var(--c-ink), 0.25); box-shadow: 0 0 0 4px rgba(var(--c-ink), 0.06); }
.sync-st.busy i { background: var(--accent); box-shadow: 0 0 0 4px var(--accent-soft); animation: pulse 1s ease-in-out infinite; }
@keyframes pulse { 50% { transform: scale(0.6); } }
.rail .n.ask-n { background: var(--amber-bg); color: var(--amber); }
.rail .n.rec-n { right: 4px; }
.mt-title { font: 600 17px var(--font-d); }
.rail .n { position: absolute; top: 4px; right: 8px; min-width: 16px; padding: 0 4px; border-radius: 8px; font-size: 10px; line-height: 16px; background: var(--red-bg); color: var(--red); }

.main { position: relative; z-index: 1; margin: 12px 12px 12px 0; border-radius: var(--r-lg); background: var(--glass); backdrop-filter: blur(30px) saturate(140%);
  border: 1px solid rgba(var(--c-edge), 0.7); display: flex; flex-direction: column; min-height: 0; min-width: 0; padding: 16px 24px 0; }
/* 右侧留出悬浮窗口按钮的位置（胶囊 114px + 右距 14px - 面板内边距 24px + 间隙） */
.top { display: flex; align-items: center; gap: 8px; min-height: 36px; padding-right: 116px; }
.view-seg { margin-right: auto; }
/* 3.6 助手面板打开：第三列 380px，窗口按钮移到面板右上角，主面板变窄 */
.app.with-agent { grid-template-columns: 76px minmax(0, 1fr) 380px; }
.with-agent .top { padding-right: 0; }
.top .btn[aria-pressed="true"] { background: var(--accent-soft); color: var(--accent); }
.main { container-type: inline-size; }
/* 窄时（助手面板打开）收起右侧汇总栏；放在文件末尾以覆盖上面的同级规则 */

/* 快速录入：雾光胶囊 */
.quick { margin: 16px 0 12px; border-radius: var(--r-pill); padding: 1.5px; transition: box-shadow 0.2s var(--ease);
  background: linear-gradient(100deg, rgba(var(--c-accent), 0.55), rgba(var(--c-lilac), 0.55), rgba(120, 170, 235, 0.55)); }
.quick:focus-within { box-shadow: 0 0 0 6px rgba(124, 132, 230, 0.16), 0 10px 30px rgba(var(--c-accent), 0.18); }
.quick-in { display: flex; align-items: center; gap: 12px; border-radius: var(--r-pill); background: rgba(var(--c-hi), 0.9); padding: 5px 6px 5px 18px; }
.quick-in label { font-weight: 600; color: var(--accent); white-space: nowrap; font-size: 13.5px; }
.quick-in input { flex: 1; min-width: 0; border: 0; background: none; font-size: 15px; padding: 8px 0; outline: none; }
.quick-in input::placeholder { color: var(--ink-3); }
.kbd { font-size: 11px; color: var(--ink-3); padding: 1px 7px; border-radius: 6px; background: rgba(var(--c-ink), 0.05); box-shadow: inset 0 -1px 0 rgba(var(--c-ink), 0.14); white-space: nowrap; }
.qhint { display: inline-flex; align-items: center; gap: 8px; height: 36px; padding: 0 5px 0 14px; font-size: 12.5px; color: var(--accent); white-space: nowrap; }
.qhint b { font: 600 13px var(--font); width: 26px; height: 26px; display: grid; place-items: center; border-radius: var(--r-pill); color: var(--on-accent); background: linear-gradient(100deg, var(--accent), var(--accent-3)); }

.filters { display: flex; align-items: center; gap: 8px; padding-bottom: 12px; }
.sep { width: 1px; height: 18px; background: var(--line); margin: 0 4px; }
.sel { height: 32px; border-radius: var(--r-sm); border: 1px solid var(--line-2); background: rgba(var(--c-hi), 0.7); padding: 0 6px; font-size: 13px; color: var(--ink-2); cursor: pointer; }
.sel:hover { background: rgb(var(--c-hi)); }
.sel.on { color: var(--accent); border-color: rgba(var(--c-accent), 0.35); background: var(--field); }
.search { margin-left: auto; display: flex; align-items: center; gap: 6px; height: 32px; width: 240px; padding: 0 10px; border-radius: var(--r-sm); background: rgba(var(--c-hi), 0.7); border: 1px solid var(--line-2); color: var(--ink-3); }
.search:focus-within { background: var(--field); border-color: var(--accent); }
.search input { border: 0; background: none; outline: none; flex: 1; min-width: 0; font-size: 13px; color: var(--ink); }

.content { flex: 1; min-height: 0; border-top: 1px solid var(--line); position: relative; }
.tl { position: absolute; inset: 0; display: grid; grid-template-columns: 1fr 264px; gap: 20px; }
.side { overflow: auto; padding: 14px 0 16px; display: flex; flex-direction: column; gap: 12px; scrollbar-width: none; }
.card-g { padding: 16px 18px; border-radius: var(--r-lg); background: rgba(var(--c-hi), 0.72); border: 1px solid rgba(var(--c-edge), 0.8); }
.card-g h3 { font: 600 14px/1.2 var(--font-d); margin-bottom: 2px; }
.card-g.big h3 { font-size: 18px; margin-bottom: 4px; }
.card-g .date { font-size: 12px; color: var(--ink-3); margin-bottom: 8px; }
.card-g p { font-size: 12.5px; color: var(--ink-2); margin: 4px 0 12px; }
.card-g .seg { margin: 0 0 12px; }
.card-g .seg button { flex: 1; justify-content: center; }
.card-g .btn { width: 100%; }
.stat { display: flex; align-items: center; gap: 10px; padding: 7px 0; border-top: 1px solid var(--line); font-size: 13px; color: var(--ink-2); }
.stat i { width: 8px; height: 8px; border-radius: 50%; background: var(--lilac); }
.stat b { margin-left: auto; font: 600 18px/1 var(--font-d); color: var(--ink); font-variant-numeric: tabular-nums; }
.stat.over i { background: var(--red); }
.stat.over b { color: var(--red); }
.stat.today i { background: var(--accent); }
.stat.done i { background: var(--green); }

.aiq { display: flex; flex: 1; gap: 8px; align-items: center; }
.aiq input { flex: 1; min-width: 0; height: 32px; border-radius: var(--r-sm); border: 1px solid rgba(var(--c-accent), 0.35); background: var(--field); padding: 0 12px; outline: none; }
.aiq input:focus { box-shadow: 0 0 0 3px rgba(var(--c-accent), 0.14); }
.echo { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; margin: -4px 0 12px; font-size: 12px; color: var(--ink-3); }
.unk { color: var(--amber); }
.cond { display: inline-flex; align-items: center; gap: 2px; padding: 0 4px 0 10px; line-height: 24px; border-radius: var(--r-pill); background: var(--accent-soft); color: var(--accent); font-size: 12px; }
.cond button { width: 18px; height: 18px; border-radius: 50%; color: inherit; line-height: 1; }
.cond button:hover { background: rgba(var(--c-accent), 0.15); }
.switch:hover:not(:disabled) { background: rgba(var(--c-hi), 0.5); }
.switch .t, .switch .t::after { transition: background 0.2s, transform 0.2s var(--ease); }
.switch[aria-checked="true"] .t { background: var(--accent); }
.switch[aria-checked="true"] .t::after { transform: translateX(14px); }
.link { font-size: 12.5px; color: var(--accent); white-space: nowrap; }
.link:hover { text-decoration: underline; }
.card-g .noai { margin: 8px 0 0; font-size: 12px; color: var(--ink-3); text-align: center; }

.toast { position: absolute; z-index: 900; left: 50%; bottom: 18px; transform: translate(-50%, 8px); opacity: 0; pointer-events: none; padding: 8px 18px; border-radius: var(--r-pill);
  background: rgba(var(--c-hi), 0.92); backdrop-filter: blur(20px); border: 1px solid rgba(var(--c-accent), 0.25); color: var(--accent); font-size: 13px; font-weight: 600;
  box-shadow: 0 10px 30px rgba(var(--c-accent), 0.22); transition: opacity 0.2s, transform 0.2s var(--ease); cursor: default; }
.toast.show { opacity: 1; transform: translate(-50%, 0); pointer-events: auto; }
.toast.link { cursor: pointer; }
.toast.link:hover { background: rgb(var(--c-hi)); }

.foot { display: flex; align-items: center; gap: 16px; height: 40px; border-top: 1px solid var(--line); font-size: 12.5px; color: var(--ink-3); }
.foot .right { margin-left: auto; }
@container (max-width: 900px) {
  .tl { grid-template-columns: 1fr; }
  .side { display: none; }
  .search { width: auto; min-width: 0; flex: 1 1 0; }
  .switch { white-space: nowrap; }
}
/* 窗口较窄时助手面板改为浮在列表上（仍无遮罩），主面板不再变窄 */
@media (max-width: 1099px) {
  .app.with-agent { grid-template-columns: 76px minmax(0, 1fr); }
}
</style>
