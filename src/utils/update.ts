/** 检查更新的纯逻辑（src/updater.ts 使用；与 Tether 的 updater.ts 行为一致） */
export const AUTO_KEY = "workmemo.update.auto"; // "0" = 关闭启动时自动检查
export const SKIP_KEY = "workmemo.update.skip"; // 用户跳过的版本号

/** 启动自动检查默认开启，只有存过 "0" 才关闭 */
export const autoEnabled = (v: string | null) => v !== "0";

/** 发现新版本后是否弹窗：手动检查总是弹；自动检查跳过用户点过“跳过此版本”的那个版本 */
export const shouldPrompt = (manual: boolean, version: string, skipped: string | null) => manual || version !== skipped;

/** 下载进度百分比（0~100 取整）；总大小未知时为 null（显示不定进度） */
export function progressPct(done: number, total: number): number | null {
  if (!total) return null;
  return Math.min(100, Math.floor((done / total) * 100));
}

/** 字节数显示为 MB，保留一位小数 */
export const mb = (n: number) => `${(n / 1048576).toFixed(1)} MB`;
