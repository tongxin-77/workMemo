import type { ClaudeSession, ClaudeStatus } from "../api";

// §15 Claude 会话联动的前端纯函数（可单测）。运行：npm test

/** 相对时间：刚刚 / N 分钟前 / N 小时前 / 昨天 / N 天前 / M-D */
export function relTime(ms: number, now = Date.now()) {
  const min = Math.floor((now - ms) / 60000);
  if (min < 1) return "刚刚";
  if (min < 60) return `${min} 分钟前`;
  const h = Math.floor(min / 60);
  if (h < 24) return `${h} 小时前`;
  const d = Math.floor(h / 24);
  if (d === 1) return "昨天";
  if (d < 30) return `${d} 天前`;
  const t = new Date(ms);
  return `${t.getMonth() + 1}-${t.getDate()}`;
}

/** 比较目录：统一分隔符、去尾部分隔符、不区分大小写 */
export const normDir = (p: string) => p.trim().replace(/\//g, "\\").replace(/\\+$/, "").toLowerCase();

/** cwd 是否为该目录或其子目录 */
export function inDir(cwd: string, dir: string) {
  const c = normDir(cwd);
  const d = normDir(dir);
  return !!d && (c === d || c.startsWith(d + "\\"));
}

/** 目录最后一段，用作简短显示 */
export function baseName(dir: string) {
  const parts = dir.replace(/[\\/]+$/, "").split(/[\\/]/);
  return parts[parts.length - 1] || dir;
}

/** 最近用过的 Claude 目录（会话已按最后活动倒序），去重，至多 limit 个 */
export function recentDirs(sessions: ClaudeSession[], limit = 12) {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const s of sessions) {
    const k = normDir(s.cwd);
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(s.cwd);
    if (out.length >= limit) break;
  }
  return out;
}

/** 两个目录是否相同（统一分隔符、忽略大小写）；任一为空 → false */
export const sameDir = (a: string | null | undefined, b: string | null | undefined) => !!a && !!b && normDir(a) === normDir(b);

/** 工作目录候选：按给出的顺序合并多组目录（如其他任务用过的、Claude 会话的 cwd），去重、去空，至多 limit 个 */
export function mergeDirs(lists: (string | null | undefined)[][], limit = 12) {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const d of lists.flat()) {
    if (!d || !d.trim()) continue;
    const k = normDir(d);
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(d.trim());
    if (out.length >= limit) break;
  }
  return out;
}

/** 新开会话的初始提示：任务标题 + 内容 */
export function initialPrompt(title: string, content: string) {
  return [title.trim(), content.trim()].filter(Boolean).join("\n\n");
}

/** 设置里的检测状态两行 */
export function statusLines(s: ClaudeStatus | null) {
  if (!s) return { claude: "检测中…", tether: "", ok: false };
  const claude = s.claude_path ? `已安装${s.claude_version ? ` v${s.claude_version}` : ""}` : "未检测到";
  const tether = !s.tether_path
    ? "未安装（用 Windows Terminal 等打开）"
    : s.tether_supported
      ? `v${s.tether_version}（支持一键打开）`
      : `${s.tether_version ? `v${s.tether_version}` : "版本未知"}（不支持一键打开，需 ≥0.9.0）`;
  return { claude, tether, ok: !!s.claude_path };
}

export const OPENER_LABEL: Record<string, string> = {
  tether: "Tether",
  wt: "Windows Terminal",
  pwsh: "PowerShell 7",
  powershell: "Windows PowerShell",
  console: "控制台窗口",
};
