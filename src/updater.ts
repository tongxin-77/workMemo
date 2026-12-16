// 检查更新（照 Tether 的 src/updater.ts）：启动 3 秒后检查 GitHub Releases 的 latest.json，有未跳过的新版本直接弹出更新对话框，
// 失败 / 离线时只写控制台；设置抽屉“关于”可手动检查（显示结果与错误，不受“跳过此版本”影响）。开发版不检查。
import { markRaw, reactive, watch } from "vue";
import { ElMessage } from "element-plus";
import { invoke } from "@tauri-apps/api/core";
import { getVersion } from "@tauri-apps/api/app";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import { AUTO_KEY, autoEnabled, shouldPrompt, SKIP_KEY } from "./utils/update";

const AUTO_DELAY = 3_000;

export const upd = reactive({
  version: "",
  dev: false,
  auto: autoEnabled(localStorage.getItem(AUTO_KEY)),
  /** 设置抽屉“关于”里的状态文字；cls：ing / ok / new / bad */
  status: "",
  cls: "",
  checking: false,
  /** 对话框 */
  open: false,
  update: null as Update | null,
  installing: false,
  done: 0,
  total: 0,
});

watch(
  () => upd.auto,
  (on) => localStorage.setItem(AUTO_KEY, on ? "1" : "0"),
);

const setStatus = (status: string, cls = "") => Object.assign(upd, { status, cls });

/** 主窗口挂载后调用一次 */
export async function initUpdater() {
  upd.version = await getVersion();
  upd.dev = await invoke<boolean>("is_debug");
  if (upd.dev) return setStatus("开发版不检查更新");
  setTimeout(() => upd.auto && checkNow(false), AUTO_DELAY);
}

export async function checkNow(manual: boolean) {
  if (upd.checking || upd.dev) return;
  upd.checking = true;
  if (manual) setStatus("正在检查…", "ing");
  try {
    const update = await check();
    if (!update) {
      if (manual) setStatus("已是最新版本", "ok");
      return;
    }
    setStatus(`发现新版本 ${update.version}`, "new");
    if (shouldPrompt(manual, update.version, localStorage.getItem(SKIP_KEY))) showDialog(update);
  } catch (e) {
    if (manual) setStatus(`检查失败：${e}`, "bad");
    else console.warn("检查更新失败", e);
  } finally {
    upd.checking = false;
  }
}

function showDialog(update: Update) {
  if (upd.open) return;
  // markRaw：Update 继承的 Resource 用私有字段 #rid，被 reactive 代理后调用方法会报 “Cannot read private member”
  Object.assign(upd, { update: markRaw(update), open: true, installing: false, done: 0, total: 0 });
}

/** 稍后：关闭对话框，下次启动再提示；跳过：记下版本，自动检查不再弹出该版本 */
export function closeDialog(skip = false) {
  if (upd.installing) return;
  if (skip && upd.update) localStorage.setItem(SKIP_KEY, upd.update.version);
  upd.open = false;
}

/** 下载并安装：Windows 上安装程序（passive）启动后应用自动退出，安装完重新打开；其他平台安装后 relaunch */
export async function install() {
  const update = upd.update;
  if (!update || upd.installing) return;
  Object.assign(upd, { installing: true, done: 0, total: 0 });
  try {
    await update.downloadAndInstall((ev) => {
      if (ev.event === "Started") upd.total = ev.data.contentLength ?? 0;
      else if (ev.event === "Progress") upd.done += ev.data.chunkLength;
    });
    await relaunch();
  } catch (e) {
    Object.assign(upd, { installing: false, open: false });
    ElMessage.error(`更新失败：${e}`);
  }
}
