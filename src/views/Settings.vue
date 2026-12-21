<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  aiTestConnection,
  feishuTestConnection,
  getSettings,
  loadDict,
  mcpRegister,
  mcpStatus,
  mcpUnregister,
  modelDownload,
  modelImport,
  modelStatus,
  onModelProgress,
  saveSettings,
  VENDORS,
  zentaoListProjects,
  zentaoTestConnection,
  ZT_PROJECT_STATUS,
  type FeishuTable,
  type McpStatus,
  type ModelProgress,
  type ModelStatus,
  type Settings,
  type ZentaoProject,
  type ZentaoProjectInfo,
} from "../api";
import DictSection from "../components/DictSection.vue";
import { THEME_LABEL, type ThemeMode } from "../utils/theme";
import { theme } from "../theme";
import { checkNow, upd } from "../updater";
import { claude, loadClaude } from "../utils/claudeState";
import { OPENER_LABEL, statusLines } from "../utils/claude";

const props = defineProps<{ modelValue: boolean }>();
const emit = defineEmits<{ "update:modelValue": [boolean]; "dict-changed": [] }>();

const emptyTable = (): FeishuTable => ({
  url: "",
  assignee_field: "负责人",
  status_field: "状态",
  done_value: "已完成",
  title_field: "",
  content_field: "",
  due_field: "",
  project_field: "",
});

/** 可编辑的设置；密钥类字段（key / fsSecret / ztPwd）只写不读，空 = 不修改 */
const blank = () => ({
  vendor: "deepseek",
  base_url: "",
  model: "",
  key: "",
  fs_enabled: false,
  fs_app_id: "",
  fsSecret: "",
  fs_open_id: "",
  fs_tables: [] as FeishuTable[],
  zt_enabled: false,
  zt_url: "",
  zt_account: "",
  ztPwd: "",
  zt_projects: [] as ZentaoProject[],
  /** 完成 N 天后自动归档，0 = 关闭 */
  archive_days: 0,
});
const form = reactive(blank());
/** 已保存密钥的掩码，空 = 未保存过 */
const masked = reactive({ key: "", fs: "", zt: "" });
const clear = reactive({ key: false, fs: false, zt: false });
const saved = ref("");
const saving = ref(false);
const newTest = () => ({ cls: "", text: "", busy: false });
const tests = reactive({ ai: newTest(), fs: newTest(), zt: newTest(), ztp: newTest() });

/** “从禅道获取项目”的结果；null = 本次打开还没获取 */
const ztList = ref<ZentaoProjectInfo[] | null>(null);
const ztClosed = ref(false);
const ztQuery = ref("");
/** 获取到的项目 + 已选但不在列表中的（未获取 / 已关闭被隐藏 / 已删除），按搜索词过滤 */
const ztRows = computed(() => {
  const list: (ZentaoProject & { status?: string })[] = [...(ztList.value ?? [])];
  for (const p of form.zt_projects) if (!list.some((x) => x.id === p.id)) list.push(p);
  const q = ztQuery.value.trim().toLowerCase();
  return q ? list.filter((p) => p.name.toLowerCase().includes(q)) : list;
});
const ztChecked = (id: number) => form.zt_projects.some((p) => p.id === id);
function ztToggle(p: ZentaoProject) {
  const i = form.zt_projects.findIndex((x) => x.id === p.id);
  if (i >= 0) form.zt_projects.splice(i, 1);
  else form.zt_projects.push({ id: p.id, name: p.name });
}

const close = () => emit("update:modelValue", false);

/** §17 MCP：是否已注册到 Claude Code（`claude mcp get` 会顺带做健康检查，较慢，打开抽屉时后台检测） */
const mcp = reactive({ status: null as McpStatus | null, busy: false, msg: "", bad: false });
async function loadMcp() {
  mcp.status = null;
  try {
    mcp.status = await mcpStatus();
  } catch (e) {
    Object.assign(mcp, { msg: String(e), bad: true });
  }
}
async function mcpChange(register: boolean) {
  if (!register) {
    try {
      await ElMessageBox.confirm("取消后 Claude Code 将不能再读写 workMemo 的数据。", "取消注册 workMemo？", { confirmButtonText: "取消注册", cancelButtonText: "保留", type: "warning" });
    } catch {
      return;
    }
  }
  Object.assign(mcp, { busy: true, msg: register ? "正在注册…" : "正在取消注册…", bad: false });
  try {
    mcp.status = await (register ? mcpRegister() : mcpUnregister());
    mcp.msg = register ? "已注册，在 Claude Code 中新开会话即可使用" : "已取消注册";
  } catch (e) {
    Object.assign(mcp, { msg: String(e), bad: true });
  } finally {
    mcp.busy = false;
  }
}
async function copyMcpConfig() {
  if (!mcp.status) return;
  try {
    await writeText(mcp.status.config_json);
    Object.assign(mcp, { msg: "已复制配置，粘贴到其他客户端的 MCP 设置中", bad: false });
  } catch (e) {
    Object.assign(mcp, { msg: String(e), bad: true });
  }
}
/** 状态一行：已注册 / 已注册但指向别的程序 / 未注册 / 未检测到 Claude Code */
const mcpLine = computed(() => {
  const s = mcp.status;
  if (!s) return { text: "检测中…", cls: "ing" };
  if (!s.claude_path) return { text: "未检测到 Claude Code", cls: "bad" };
  if (s.error) return { text: `检测失败：${s.error}`, cls: "bad" };
  if (!s.registered) return { text: "未注册", cls: "" };
  if (!s.matches) return { text: "已注册，但指向另一个程序", cls: "warn" };
  return { text: s.health ? `已注册（${s.health}）` : "已注册", cls: "ok" };
});

/** 会议转写模型：下载 / 手动导入（即时生效，不经过“保存”） */
// 会议页已上线（第 19 节），显示该区块
const SHOW_MEETING_MODELS = true;
const mdl = reactive({ status: null as ModelStatus | null, busy: false, msg: "", bad: false, progress: null as ModelProgress | null });
async function loadModels() {
  try {
    mdl.status = await modelStatus();
  } catch (e) {
    Object.assign(mdl, { msg: String(e), bad: true });
  }
}
const unlistenModel = onModelProgress((p) => (mdl.progress = p));
onBeforeUnmount(() => unlistenModel.then((f) => f()));
async function downloadModels() {
  Object.assign(mdl, { busy: true, msg: "", bad: false, progress: null });
  try {
    mdl.status = await modelDownload();
    mdl.msg = "模型已全部就绪";
  } catch (e) {
    Object.assign(mdl, { msg: String(e), bad: true });
    await loadModels();
  } finally {
    Object.assign(mdl, { busy: false, progress: null });
  }
}
async function importModels() {
  let dir: string | string[] | null;
  try {
    dir = await openDialog({ directory: true, multiple: false, title: "选择模型所在目录" });
  } catch (e) {
    return Object.assign(mdl, { msg: `打开目录选择失败：${e}`, bad: true });
  }
  if (typeof dir !== "string" || !dir) return;
  Object.assign(mdl, { busy: true, msg: "正在导入…", bad: false });
  try {
    const names = await modelImport(dir);
    mdl.msg = names.length ? `已导入：${names.join("、")}` : "模型已全部就绪";
  } catch (e) {
    Object.assign(mdl, { msg: String(e), bad: true });
  } finally {
    mdl.busy = false;
    await loadModels();
  }
}
const mb = (n: number) => (n / 1048576).toFixed(1);
/** 下载中的一行：正在下载 xx 12.3/166.0 MB */
const mdlProgress = computed(() => {
  const p = mdl.progress;
  if (!p) return null;
  const name = mdl.status?.models.find((m) => m.id === p.id)?.name ?? p.id;
  return {
    text: `正在下载${name} ${mb(p.received)}${p.total ? `/${mb(p.total)}` : ""} MB`,
    pct: p.total ? Math.min(100, Math.floor((p.received * 100) / p.total)) : 0,
  };
});

/** 与已保存值比较的快照（不含 vendor） */
const snapshot = () => {
  const { vendor: _v, ...rest } = form;
  return JSON.stringify({ ...rest, base_url: rest.base_url.trim(), model: rest.model.trim() });
};
const dirty = computed(() => snapshot() !== saved.value || clear.key || clear.fs || clear.zt);

function vendorOf(url: string) {
  return Object.keys(VENDORS).find((k) => VENDORS[k].base_url === url) ?? "custom";
}
function onVendor() {
  const v = VENDORS[form.vendor];
  if (v) {
    form.base_url = v.base_url;
    form.model = v.model;
  }
}

function fill(s: Settings) {
  Object.assign(form, {
    base_url: s.ai_base_url,
    model: s.ai_model,
    key: "",
    fs_enabled: s.feishu_enabled,
    fs_app_id: s.feishu_app_id,
    fsSecret: "",
    fs_open_id: s.feishu_open_id,
    fs_tables: s.feishu_tables.map((t) => ({ ...emptyTable(), ...t, url: t.url || `${t.app_token}/${t.table_id}` })),
    zt_enabled: s.zentao_enabled,
    zt_url: s.zentao_url,
    zt_account: s.zentao_account,
    ztPwd: "",
    zt_projects: s.zentao_projects.map((p) => ({ ...p })),
    archive_days: s.auto_archive_days,
  });
  Object.assign(masked, { key: s.ai_api_key, fs: s.feishu_app_secret, zt: s.zentao_password });
  Object.assign(clear, { key: false, fs: false, zt: false });
  saved.value = snapshot();
}

// 捕获阶段处理 Esc 并阻止传播，只关抽屉、不连带关闭下面的编辑弹窗
function onKey(e: KeyboardEvent) {
  if (e.key !== "Escape" || upd.open) return; // 更新对话框在上层时由它处理
  e.stopPropagation();
  close();
}

watch(
  () => props.modelValue,
  async (open) => {
    if (!open) return window.removeEventListener("keydown", onKey, true);
    window.addEventListener("keydown", onKey, true);
    Object.assign(tests, { ai: newTest(), fs: newTest(), zt: newTest(), ztp: newTest() });
    ztList.value = null;
    ztQuery.value = "";
    loadDict().catch((e) => ElMessage.error(String(e)));
    Object.assign(mcp, { msg: "", bad: false });
    loadMcp();
    loadModels();
    try {
      const s = await getSettings();
      fill(s);
      form.vendor = s.ai_base_url ? vendorOf(s.ai_base_url) : "deepseek";
      if (!s.ai_base_url) onVendor(); // 首次打开预填 DeepSeek
    } catch (e) {
      ElMessage.error(String(e));
    }
  },
);
onBeforeUnmount(() => window.removeEventListener("keydown", onKey, true));

async function persist() {
  const s = await saveSettings({
    ai_base_url: form.base_url,
    ai_model: form.model,
    ai_api_key: form.key.trim(),
    ai_api_key_clear: clear.key,
    feishu_enabled: form.fs_enabled,
    feishu_app_id: form.fs_app_id,
    feishu_app_secret: form.fsSecret.trim(),
    feishu_app_secret_clear: clear.fs,
    feishu_open_id: form.fs_open_id,
    feishu_tables: form.fs_tables,
    zentao_enabled: form.zt_enabled,
    zentao_url: form.zt_url,
    zentao_account: form.zt_account,
    zentao_password: form.ztPwd,
    zentao_password_clear: clear.zt,
    zentao_projects: form.zt_projects,
    auto_archive_days: Math.max(0, Math.floor(Number(form.archive_days) || 0)),
  });
  const vendor = form.vendor;
  fill(s);
  form.vendor = vendor;
}

async function save() {
  saving.value = true;
  try {
    await persist();
    ElMessage.success("设置已保存");
    close();
  } catch (e) {
    ElMessage.error(String(e));
  } finally {
    saving.value = false;
  }
}

// “测试连接”使用已保存的配置（文档第 9 节）；有未保存的修改时先保存再测
async function runTest(which: "ai" | "fs" | "zt") {
  const t = tests[which];
  Object.assign(t, { cls: "ing", text: "连接中…", busy: true });
  try {
    if (dirty.value) await persist();
    const fn = { ai: aiTestConnection, fs: feishuTestConnection, zt: zentaoTestConnection }[which];
    t.text = "✓ " + (await fn());
    t.cls = "ok";
  } catch (e) {
    t.text = String(e);
    t.cls = "bad";
  } finally {
    t.busy = false;
  }
}

// 用已保存的服务器/账号/密码取项目列表；有未保存的修改时先保存
async function fetchProjects() {
  const t = tests.ztp;
  Object.assign(t, { cls: "ing", text: "获取中…", busy: true });
  try {
    if (dirty.value) await persist();
    const list = await zentaoListProjects(ztClosed.value);
    ztList.value = list;
    // 已选项目在禅道上改了名：按 id 更新，保存后生效
    for (const p of form.zt_projects) p.name = list.find((x) => x.id === p.id)?.name ?? p.name;
    Object.assign(t, { cls: "", text: `共 ${list.length} 个${ztClosed.value ? "" : "未关闭的"}项目` });
  } catch (e) {
    Object.assign(t, { cls: "bad", text: String(e) });
  } finally {
    t.busy = false;
  }
}
function onClosedToggle() {
  if (ztList.value) fetchProjects();
}

const MAP: [keyof FeishuTable, string, string][] = [
  ["assignee_field", "负责人字段", "必填，人员字段"],
  ["status_field", "状态字段", "必填"],
  ["done_value", "完成值", "必填，与选项完全一致"],
  ["title_field", "标题字段", "必填"],
  ["content_field", "内容字段", "可空"],
  ["due_field", "截止字段", "可空"],
  ["project_field", "项目字段", "可空"],
];
</script>

<template>
  <Transition name="drawer">
    <div v-if="modelValue" class="drawer" role="dialog" aria-modal="true" aria-labelledby="setTitle" @mousedown.self="close">
      <div class="sheet">
        <header>
          <h2 id="setTitle">设置</h2>
          <button class="x" aria-label="关闭" @click="close">✕</button>
        </header>
        <div class="bd">
          <!-- 外观即时生效，不经过“保存” -->
          <section class="sec">
            <div class="sec-h">
              <h3>外观</h3>
              <div class="seg look" role="group" aria-label="外观">
                <button v-for="(l, m) in THEME_LABEL" :key="m" :aria-pressed="theme === m" @click="theme = m as ThemeMode">{{ l }}</button>
              </div>
            </div>
          </section>
          <section class="sec">
            <div class="sec-h"><h3>AI 模型</h3><span class="help">OpenAI 兼容接口</span></div>
            <div class="kv">
              <label class="lbl" for="vendor">预置厂商</label>
              <select id="vendor" v-model="form.vendor" class="field" @change="onVendor">
                <option v-for="(v, k) in VENDORS" :key="k" :value="k">{{ v.label }}</option>
                <option value="custom">自定义</option>
              </select>
              <label class="lbl" for="baseUrl">Base URL</label>
              <input id="baseUrl" v-model="form.base_url" class="field" spellcheck="false" placeholder="https://…" />
              <label class="lbl" for="model">Model</label>
              <input id="model" v-model="form.model" class="field" spellcheck="false" />
              <label class="lbl" for="apiKey">API Key</label>
              <div class="key">
                <input
                  id="apiKey"
                  v-model="form.key"
                  class="field"
                  type="password"
                  autocomplete="off"
                  spellcheck="false"
                  :disabled="clear.key"
                  :placeholder="clear.key ? '保存后删除已存的 Key' : masked.key ? `${masked.key}（不修改请留空）` : 'sk-…'"
                />
                <button v-if="masked.key" type="button" class="link" @click="clear.key = !clear.key; form.key = ''">
                  {{ clear.key ? "撤销" : "清除" }}
                </button>
              </div>
            </div>
            <p class="tip">⚠ API Key 明文保存在本机数据库中，仅适合个人电脑使用。</p>
            <div class="test">
              <span :class="tests.ai.cls">{{ tests.ai.text }}</span>
              <button class="btn sm" :disabled="tests.ai.busy" @click="runTest('ai')">测试连接</button>
            </div>
          </section>
          <section class="sec">
            <div class="sec-h"><h3>归档</h3><span class="help">已归档的条目在左侧「归档」中查看</span></div>
            <div class="kv">
              <label class="lbl" for="archiveDays">自动归档</label>
              <div class="key">
                <span>完成</span>
                <input id="archiveDays" v-model.number="form.archive_days" class="field days" type="number" min="0" max="3650" step="1" />
                <span>天后自动归档（0 = 关闭）</span>
              </div>
            </div>
          </section>
          <!-- 3.5 清单：即时生效，不经过“保存” -->
          <DictSection kind="project" @changed="emit('dict-changed')" />
          <DictSection kind="person" @changed="emit('dict-changed')" />

          <!-- 第 5 步：同步（共用底部“保存”）；只在点列表页“同步”时拉取，确认后才写入 -->
          <section class="sec">
            <div class="sec-h">
              <h3>飞书多维表格</h3>
              <button class="switch on-right" role="switch" :aria-checked="form.fs_enabled" @click="form.fs_enabled = !form.fs_enabled"><span class="t" />启用</button>
            </div>
            <template v-if="form.fs_enabled">
              <div class="kv">
                <label class="lbl" for="fsId">App ID</label>
                <input id="fsId" v-model="form.fs_app_id" class="field" spellcheck="false" placeholder="cli_…" />
                <label class="lbl" for="fsSecret">App Secret</label>
                <div class="key">
                  <input
                    id="fsSecret"
                    v-model="form.fsSecret"
                    class="field"
                    type="password"
                    autocomplete="off"
                    spellcheck="false"
                    :disabled="clear.fs"
                    :placeholder="clear.fs ? '保存后删除已存的 App Secret' : masked.fs ? `${masked.fs}（不修改请留空）` : '应用凭证中的 App Secret'"
                  />
                  <button v-if="masked.fs" type="button" class="link" @click="clear.fs = !clear.fs; form.fsSecret = ''">{{ clear.fs ? "撤销" : "清除" }}</button>
                </div>
                <label class="lbl" for="fsOpen">我的 open_id</label>
                <input id="fsOpen" v-model="form.fs_open_id" class="field" spellcheck="false" placeholder="ou_…（该应用下我的 open_id）" />
                <span class="lbl top">表格</span>
                <div>
                  <div v-for="(t, i) in form.fs_tables" :key="i" class="tbl">
                    <input v-model="t.url" class="field" spellcheck="false" placeholder="粘贴 feishu.cn/base/ 开头的表格链接，或 app_token/table_id" :aria-label="`第 ${i + 1} 张表的链接`" />
                    <div class="map">
                      <label v-for="[k, l, ph] in MAP" :key="k">{{ l }}<input v-model="t[k]" class="field" :placeholder="ph" /></label>
                    </div>
                    <div class="tbl-f"><button type="button" class="link danger" @click="form.fs_tables.splice(i, 1)">删除此表</button></div>
                  </div>
                  <button type="button" class="btn sm add" @click="form.fs_tables.push(emptyTable())">+ 添加表格</button>
                </div>
              </div>
              <div class="test">
                <span :class="tests.fs.cls">{{ tests.fs.text }}</span>
                <button class="btn sm" :disabled="tests.fs.busy" @click="runTest('fs')">测试飞书连接</button>
              </div>
            </template>
            <p v-else class="help">启用后同步负责人是我的多维表格记录，本地完成时把状态改为“完成值”。</p>
          </section>

          <section class="sec">
            <div class="sec-h">
              <h3>禅道</h3>
              <button class="switch on-right" role="switch" :aria-checked="form.zt_enabled" @click="form.zt_enabled = !form.zt_enabled"><span class="t" />启用</button>
            </div>
            <template v-if="form.zt_enabled">
              <div class="kv">
                <label class="lbl" for="ztUrl">服务器</label>
                <input id="ztUrl" v-model="form.zt_url" class="field" spellcheck="false" placeholder="http://zentao.example.com" />
                <label class="lbl" for="ztAcc">账号</label>
                <input id="ztAcc" v-model="form.zt_account" class="field" spellcheck="false" autocomplete="off" />
                <label class="lbl" for="ztPwd">密码</label>
                <div class="key">
                  <input
                    id="ztPwd"
                    v-model="form.ztPwd"
                    class="field"
                    type="password"
                    autocomplete="new-password"
                    :disabled="clear.zt"
                    :placeholder="clear.zt ? '保存后删除已存的密码' : masked.zt ? `${masked.zt}（不修改请留空）` : '禅道登录密码'"
                  />
                  <button v-if="masked.zt" type="button" class="link" @click="clear.zt = !clear.zt; form.ztPwd = ''">{{ clear.zt ? "撤销" : "清除" }}</button>
                </div>
                <span class="lbl top">项目</span>
                <div class="ztp">
                  <div class="ztp-bar">
                    <button type="button" class="btn sm" :disabled="tests.ztp.busy" @click="fetchProjects">从禅道获取项目</button>
                    <label class="chk"><input v-model="ztClosed" type="checkbox" @change="onClosedToggle" />含已关闭</label>
                    <span class="help cnt">已选 {{ form.zt_projects.length }} 个</span>
                  </div>
                  <p v-if="tests.ztp.text" class="ztp-msg" :class="tests.ztp.cls">{{ tests.ztp.text }}</p>
                  <template v-if="ztList?.length || form.zt_projects.length">
                    <input v-model="ztQuery" class="field search" type="search" placeholder="搜索项目名…" aria-label="搜索禅道项目" />
                    <ul class="ztp-list" aria-label="禅道项目">
                      <li v-for="p in ztRows" :key="p.id">
                        <label>
                          <input type="checkbox" :checked="ztChecked(p.id)" @change="ztToggle(p)" />
                          <span class="name" :title="p.name">{{ p.name }}</span>
                          <span v-if="p.status" class="badge" :class="p.status">{{ ZT_PROJECT_STATUS[p.status] ?? p.status }}</span>
                          <span v-else-if="ztList" class="badge">不在列表中</span>
                        </label>
                      </li>
                      <li v-if="!ztRows.length" class="none">没有匹配的项目</li>
                    </ul>
                  </template>
                  <p v-if="!form.zt_projects.length" class="ztp-warn">请先选择禅道项目：未选择时同步不拉取禅道任务和 Bug</p>
                  <p class="help">只同步所选项目中指派给我的任务和 Bug；保存后所选项目加入项目清单，取消勾选不会移除清单，已同步的条目保持原样。</p>
                </div>
              </div>
              <div class="test">
                <span :class="tests.zt.cls">{{ tests.zt.text }}</span>
                <button class="btn sm" :disabled="tests.zt.busy" @click="runTest('zt')">测试禅道连接</button>
              </div>
            </template>
            <p v-else class="help">启用后同步所选项目中指派给我、未关闭的任务和 Bug，本地完成时回写禅道。</p>
            <p class="tip">⚠ 飞书 App Secret、禅道密码同样明文保存在本机数据库中。</p>
          </section>

          <!-- §15 Claude 会话联动：只读检测状态 -->
          <section class="sec">
            <div class="sec-h">
              <h3>Claude 会话</h3>
              <span class="help">任务里关联、打开 Claude Code 会话</span>
              <button class="btn sm on-right" @click="claude.status = null; loadClaude()">重新检测</button>
            </div>
            <dl class="det">
              <dt>Claude Code</dt>
              <dd :class="claude.status ? (claude.status.claude_path ? 'ok' : 'bad') : 'ing'" :title="claude.status?.claude_path ?? ''">{{ statusLines(claude.status).claude }}</dd>
              <dt>Tether</dt>
              <dd :class="{ ok: claude.status?.tether_supported, ing: !claude.status }" :title="claude.status?.tether_path ?? ''">{{ statusLines(claude.status).tether }}</dd>
              <template v-if="claude.status?.opener">
                <dt>打开方式</dt>
                <dd>{{ OPENER_LABEL[claude.status.opener] }}</dd>
              </template>
            </dl>
            <p v-if="claude.status && !claude.status.claude_path" class="help">安装 Claude Code 后点“重新检测”；未安装时任务里不显示 Claude 入口。</p>
          </section>

          <!-- §17 MCP：注册到 Claude Code（即时生效，不经过“保存”） -->
          <section class="sec">
            <div class="sec-h">
              <h3>MCP</h3>
              <span class="help">让 Claude Code 等大模型客户端读写备忘</span>
              <button class="btn sm on-right" :disabled="mcp.busy || !mcp.status" @click="loadMcp">重新检测</button>
            </div>
            <dl class="det">
              <dt>Claude Code</dt>
              <dd :class="mcpLine.cls">{{ mcpLine.text }}</dd>
              <template v-if="mcp.status?.registered">
                <dt>注册的程序</dt>
                <dd class="path" :title="`${mcp.status.command} ${mcp.status.args}`">{{ mcp.status.command }} {{ mcp.status.args }}</dd>
              </template>
              <template v-if="mcp.status && !mcp.status.matches">
                <dt>当前程序</dt>
                <dd class="path" :title="mcp.status.exe">{{ mcp.status.exe }} --mcp</dd>
              </template>
            </dl>
            <p v-if="mcp.status?.debug" class="tip">开发版：注册会指向 target\debug\workmemo.exe，装正式版后请在正式版里重新注册。</p>
            <div class="mcp-acts">
              <span class="mcp-msg" :class="{ bad: mcp.bad }" role="status">{{ mcp.msg }}</span>
              <button class="btn sm" :disabled="!mcp.status" @click="copyMcpConfig">复制配置</button>
              <button v-if="mcp.status?.registered" class="btn sm" :disabled="mcp.busy" @click="mcpChange(false)">取消注册</button>
              <button
                v-if="mcp.status?.claude_path && !(mcp.status.registered && mcp.status.matches)"
                class="btn sm primary"
                :disabled="mcp.busy"
                @click="mcpChange(true)"
              >
                {{ mcp.status.registered ? "改为当前程序" : "注册到 Claude Code" }}
              </button>
            </div>
            <p class="help mcp-help">
              注册后在 Claude Code 里直接说“列出我今天到期的事项”“把 #12 标成进行中”。删除、同步写入、推送禅道、会回写飞书/禅道的完成都要你在对话里再确认一次。“复制配置”给其他支持 MCP 的客户端使用。
            </p>
          </section>

          <!-- 会议转写模型：即时生效，不经过“保存” -->
          <section v-if="SHOW_MEETING_MODELS" class="sec">
            <div class="sec-h">
              <h3>会议转写模型</h3>
              <span class="help">本地语音转写与区分说话人，音频不出本机</span>
            </div>
            <dl class="det">
              <dt>模型目录</dt>
              <dd class="path" :title="mdl.status?.dir ?? ''">{{ mdl.status?.dir ?? "…" }}</dd>
              <template v-for="m in mdl.status?.models ?? []" :key="m.id">
                <dt>{{ m.name }}</dt>
                <dd :class="m.ready ? 'ok' : ''">{{ m.ready ? "已就绪" : mdl.progress?.id === m.id ? "下载中…" : "未下载" }}</dd>
              </template>
            </dl>
            <div v-if="mdlProgress" class="mdl-prog">
              <span class="help">{{ mdlProgress.text }}</span>
              <el-progress :percentage="mdlProgress.pct" :indeterminate="!mdl.progress?.total" :show-text="false" />
            </div>
            <div class="mcp-acts">
              <span class="mcp-msg" :class="{ bad: mdl.bad }" role="status">{{ mdl.msg }}</span>
              <button class="btn sm" :disabled="mdl.busy" @click="importModels">手动导入目录</button>
              <button class="btn sm primary" :disabled="mdl.busy || !mdl.status || mdl.status.models.every((m) => m.ready)" @click="downloadModels">
                {{ mdl.busy && mdl.progress ? "下载中…" : "下载全部" }}
              </button>
            </div>
            <p class="help mcp-help">
              下载约 200MB（解压后占用约 280MB），从 GitHub 下载，需要能访问 GitHub，或开着系统代理。下载不了时，可在别处下好（官方压缩包解压后的原样结构即可），用“手动导入目录”选中所在目录。
            </p>
          </section>

          <!-- 关于与更新：即时生效，不经过“保存” -->
          <section class="sec">
            <div class="sec-h"><h3>关于</h3><span class="help">workMemo 备忘录</span></div>
            <div class="about">
              <div class="ab-v">
                <b>当前版本 {{ upd.version || "…" }}</b>
                <span v-if="upd.status" class="st" :class="upd.cls" role="status">{{ upd.status }}</span>
              </div>
              <button class="btn sm" :disabled="upd.dev || upd.checking" @click="checkNow(true)">{{ upd.checking ? "检查中…" : "检查更新" }}</button>
            </div>
            <button class="switch ab-auto" role="switch" :aria-checked="upd.auto" :disabled="upd.dev" @click="upd.auto = !upd.auto"><span class="t" />启动时自动检查更新</button>
          </section>
        </div>
        <footer>
          <span v-if="dirty" class="help left">有未保存的修改；测试连接会先保存</span>
          <button class="btn" @click="close">取消</button>
          <button class="btn primary" :disabled="saving" @click="save">保存</button>
        </footer>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.drawer { position: fixed; inset: 0; z-index: 1020; background: var(--scrim-soft); }
.sheet { position: absolute; top: 0; right: 0; bottom: 0; width: 620px; max-width: 100vw; display: flex; flex-direction: column; background: rgba(var(--c-sheet), 0.94);
  backdrop-filter: blur(40px); border-left: 1px solid rgba(var(--c-edge), 0.9); box-shadow: -20px 0 60px rgba(var(--c-shadow), 0.2); }
.drawer-enter-active, .drawer-leave-active { transition: opacity 0.2s; }
.drawer-enter-active .sheet, .drawer-leave-active .sheet { transition: transform 0.24s var(--ease); }
.drawer-enter-from, .drawer-leave-to { opacity: 0; }
.drawer-enter-from .sheet, .drawer-leave-to .sheet { transform: translateX(24px); }
header { display: flex; align-items: center; padding: 18px 24px 10px; border-bottom: 1px solid var(--line); }
h2 { font: 600 18px var(--font-d); }
.x { margin-left: auto; width: 30px; height: 30px; border-radius: 8px; color: var(--ink-3); flex: none; }
.x:hover { background: rgba(var(--c-ink), 0.06); color: var(--ink); }
.bd { flex: 1; overflow: auto; padding: 8px 24px 16px; }
footer { display: flex; align-items: center; justify-content: flex-end; gap: 8px; padding: 12px 24px; border-top: 1px solid var(--line); }
footer .left { margin-right: auto; }
.sec { padding: 16px 0; }
.sec + .sec { border-top: 1px solid var(--line); }
.sec-h { display: flex; align-items: center; gap: 8px; margin-bottom: 12px; }
.sec-h h3 { font: 600 14.5px var(--font-d); }
.look, .on-right { margin-left: auto; }
.help { font-size: 12px; color: var(--ink-3); }
.kv { display: grid; grid-template-columns: 96px 1fr; gap: 10px 12px; align-items: center; }
.lbl { font-size: 13px; color: var(--ink-2); }
.lbl.top { align-self: start; padding-top: 8px; }
.key { display: flex; align-items: center; gap: 10px; }
.key .days { width: 80px; flex: none; }
.field:disabled { background: rgba(var(--c-ink), 0.035); }
.link { font-size: 12.5px; color: var(--accent); white-space: nowrap; }
.link:hover { text-decoration: underline; }
.link.danger { color: var(--red); }
.tip { display: flex; gap: 6px; margin-top: 10px; padding: 8px 12px; border-radius: var(--r-sm); background: var(--amber-bg); color: var(--amber); font-size: 12.5px; }
.test { display: flex; align-items: center; justify-content: flex-end; gap: 10px; margin-top: 12px; font-size: 12.5px; }
.test span { min-width: 0; overflow-wrap: anywhere; }
.test .ok { color: var(--green); }
.test .ing { color: var(--ink-3); }
.test .bad { color: var(--red); }
.btn.sm { height: 28px; padding: 0 10px; font-size: 12.5px; flex: none; }
.switch:hover { background: rgba(var(--c-hi), 0.5); }
.switch .t, .switch .t::after { transition: background 0.2s, transform 0.2s var(--ease); }
.switch[aria-checked="true"] .t { background: var(--accent); }
.switch[aria-checked="true"] .t::after { transform: translateX(14px); }
/* 飞书表格：每张表一块，链接在上、字段映射三列 */
.tbl { padding: 12px; border-radius: var(--r-md); background: rgba(var(--c-hi), 0.7); border: 1px solid var(--line); margin-bottom: 8px; }
.tbl .map { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 8px 10px; margin-top: 10px; }
.tbl .map label { display: flex; flex-direction: column; gap: 3px; font-size: 12px; color: var(--ink-3); }
.tbl .map .field { height: 30px; font-size: 13px; }
.tbl .map .field::placeholder { color: rgba(var(--c-ink), 0.32); font-size: 12px; }
.tbl-f { text-align: right; margin-top: 8px; }
.add { margin-top: 2px; }
/* 禅道项目：获取 + 搜索 + 勾选列表 */
.ztp { display: flex; flex-direction: column; gap: 8px; min-width: 0; }
.ztp-bar { display: flex; align-items: center; gap: 12px; }
.ztp-bar .cnt { margin-left: auto; }
.chk { display: inline-flex; align-items: center; gap: 6px; font-size: 12.5px; color: var(--ink-2); cursor: pointer; }
.chk input, .ztp-list input { accent-color: var(--accent); }
.ztp-msg { font-size: 12.5px; color: var(--ink-3); overflow-wrap: anywhere; }
.ztp-msg.bad { color: var(--red); }
.ztp .search { height: 30px; font-size: 13px; }
.ztp-list { list-style: none; padding: 4px; max-height: 232px; overflow: auto; border: 1px solid var(--line); border-radius: var(--r-md); background: rgba(var(--c-hi), 0.7); }
.ztp-list label { display: flex; align-items: center; gap: 8px; min-height: 32px; padding: 0 8px; border-radius: var(--r-sm); font-size: 13px; cursor: pointer; }
.ztp-list label:hover { background: rgba(var(--c-ink), 0.045); }
.ztp-list .name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.ztp-list .none { padding: 8px; font-size: 12.5px; color: var(--ink-3); }
.badge { font-size: 11px; line-height: 18px; padding: 0 6px; border-radius: 5px; color: var(--ink-3); background: rgba(var(--c-ink), 0.06); white-space: nowrap; flex: none; }
.badge.doing { color: var(--green); background: var(--green-bg); }
.badge.suspended { color: var(--amber); background: var(--amber-bg); }
/* 关于与更新 */
.about { display: flex; align-items: center; gap: 12px; }
.ab-v { display: flex; flex-direction: column; gap: 2px; min-width: 0; margin-right: auto; }
.ab-v b { font-size: 13.5px; font-weight: 600; font-variant-numeric: tabular-nums; }
.ab-v .st { font-size: 12.5px; color: var(--ink-3); overflow-wrap: anywhere; }
.ab-v .st.ok { color: var(--green); }
.ab-v .st.new { color: var(--accent); }
.ab-v .st.bad { color: var(--red); }
.ab-auto { margin: 8px 0 0 -6px; }
/* §15 Claude 检测状态 */
.det { display: grid; grid-template-columns: 96px 1fr; gap: 8px 12px; font-size: 13px; }
.det dt { color: var(--ink-2); }
.det dd { min-width: 0; overflow-wrap: anywhere; }
.det dd.ok { color: var(--green); }
.det dd.bad { color: var(--red); }
.det dd.ing { color: var(--ink-3); }
/* §17 MCP */
.det dd.warn { color: var(--amber); }
.det dd.path { font-size: 12.5px; color: var(--ink-2); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.mcp-acts { display: flex; align-items: center; justify-content: flex-end; gap: 8px; margin-top: 12px; }
.mcp-msg { margin-right: auto; min-width: 0; font-size: 12.5px; color: var(--ink-2); overflow-wrap: anywhere; }
.mcp-msg.bad { color: var(--red); }
.mcp-help { margin-top: 10px; line-height: 1.6; }
.mdl-prog { display: flex; flex-direction: column; gap: 6px; margin-top: 12px; }
.ztp-warn { padding: 6px 10px; border-radius: var(--r-sm); background: var(--amber-bg); color: var(--amber); font-size: 12.5px; }
</style>
