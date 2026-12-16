import { reactive } from "vue";
import { ElMessage, ElMessageBox } from "element-plus";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  claudeListSessions,
  claudeNewSession,
  claudeOpenSession,
  claudeStatus,
  listWorkDirs,
  openWorkDir,
  setWorkDir,
  SESSION_GONE,
  workDirInfo,
  type ClaudeStatus,
  type Memo,
} from "../api";
import { initialPrompt, mergeDirs, normDir, recentDirs } from "./claude";

/** §15：Claude 检测状态（启动时检测一次）；changed 每次关联变化 +1，列表据此刷新 */
export const claude = reactive({ status: null as ClaudeStatus | null, changed: 0 });

export async function loadClaude() {
  try {
    claude.status = await claudeStatus();
  } catch {
    claude.status = { claude_path: null, claude_version: null, tether_path: null, tether_version: null, tether_supported: false, opener: null };
  }
}

/** “新开会话”弹窗（全局一个，ClaudeNewDialog.vue 渲染） */
export const newAsk = reactive({
  open: false,
  memo: null as Memo | null,
  dir: "",
  dirs: [] as string[],
  prompt: "",
  busy: false,
});

export async function askNewSession(m: Memo) {
  Object.assign(newAsk, { open: true, memo: m, dir: m.work_dir ?? "", dirs: [], prompt: initialPrompt(m.title, m.content), busy: false });
  try {
    newAsk.dirs = await dirOptions();
  } catch {
    newAsk.dirs = [];
  }
}

// ---- 工作目录（与 Claude 会话相互独立；AI 预填工时按它查 git 提交） ----

/** 工作目录候选：其他任务用过的目录 + 最近的 Claude 会话目录，去重 */
export async function dirOptions() {
  const [used, sessions] = await Promise.all([listWorkDirs().catch(() => []), claudeListSessions().then((s) => recentDirs(s)).catch(() => [])]);
  return mergeDirs([used, sessions]);
}

const infoCache = new Map<string, Promise<{ exists: boolean; git: boolean }>>();
/** 目录是否存在、是否在 Git 仓库里（按目录缓存，本次运行内只查一次） */
export function dirInfo(dir: string) {
  const k = normDir(dir);
  let p = infoCache.get(k);
  if (!p) {
    p = workDirInfo(dir).catch(() => ({ exists: true, git: false }));
    infoCache.set(k, p);
  }
  return p;
}

/** 系统目录选择框；取消返回 null */
export async function browseDir(defaultPath?: string | null) {
  try {
    const p = await openDialog({ directory: true, multiple: false, defaultPath: defaultPath || undefined, title: "选择工作目录" });
    return typeof p === "string" && p ? p : null;
  } catch (e) {
    ElMessage.error(`打开目录选择失败：${e}`);
    return null;
  }
}

/** 设置 / 清除（null）任务的工作目录，即时生效；失败提示并返回 null */
export async function changeWorkDir(m: Memo, dir: string | null) {
  try {
    const r = await setWorkDir(m.id, dir);
    claude.changed++;
    return r;
  } catch (e) {
    ElMessage.error(String(e));
    return null;
  }
}

/** 在资源管理器中打开任务的工作目录 */
export async function openFolder(m: Memo) {
  try {
    await openWorkDir(m.id);
  } catch (e) {
    ElMessage.error(String(e));
  }
}

export async function startNewSession() {
  const m = newAsk.memo;
  if (!m || !newAsk.dir.trim()) return;
  newAsk.busy = true;
  try {
    await claudeNewSession(m.id, newAsk.dir.trim(), newAsk.prompt);
    newAsk.open = false;
    claude.changed++;
    ElMessage.success("已新开 Claude 会话，并关联到该任务");
  } catch (e) {
    ElMessage.error(String(e));
  } finally {
    newAsk.busy = false;
  }
}

/** 打开任务的 Claude 会话：已关联 → --resume；会话已不存在 → 提示并可新开；未关联 → 新开会话 */
export async function openClaude(m: Memo) {
  if (!m.claude_session_id) return askNewSession(m);
  try {
    await claudeOpenSession(m.id);
  } catch (e) {
    if (String(e) !== SESSION_GONE) return void ElMessage.error(String(e));
    try {
      await ElMessageBox.confirm(`${SESSION_GONE}。要为这个任务新开一个会话吗？`, "Claude 会话", {
        confirmButtonText: "新开会话",
        cancelButtonText: "取消",
        type: "warning",
      });
    } catch {
      return;
    }
    askNewSession(m);
  }
}
